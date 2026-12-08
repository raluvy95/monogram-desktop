// SPDX-License-Identifier: GPL-3.0-or-later
//! Account-private GIF library and opt-in direct GIPHY, matching mobile MonogramGiphy.
//! Only provider credentials enter Secret Service; no request URL or key is logged.
use crate::{
    downloads,
    file_share::Attachment,
    gif_providers::{self as providers, Provider},
};
use gtk::{gio, prelude::*};
use openssl::hash::{Hasher, MessageDigest};
use reqwest::{Url, header};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fmt, fs,
    io::{Read, Write},
    net::SocketAddr,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroizing;
const JSON_LIMIT: usize = 4 * 1024 * 1024;
const PREVIEW_LIMIT: u64 = 10 * 1024 * 1024;
const CACHE_SECONDS: i64 = 300;
/// An expired page stays usable as an offline/rate-limit fallback for this long.
const STALE_SECONDS: i64 = 24 * 60 * 60;
const CACHE_PAGES: i64 = 64;
/// Only this many GIFs are kept as recents; the oldest drop out first.
pub const RECENT_LIMIT: usize = 20;
type Result<T> = std::result::Result<T, Error>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Cancelled,
    KeyRequired,
    KeyRejected,
    RateLimited,
    InvalidKey,
    InvalidLink,
    InvalidCategory,
    InvalidQuery,
    NoMoreResults,
    InvalidAsset,
    TooLarge,
    Unavailable,
    Storage,
    KeyringLocked,
    KeyringUnavailable,
    InvalidAccount,
    LibraryFull,
    MissingFile,
    Busy,
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cancelled => "GIF request cancelled.",
            Self::KeyRequired => "Add an API key for a GIF provider to search online.",
            Self::KeyRejected => "The GIF provider rejected the API key. Add a replacement key.",
            Self::RateLimited => "The GIF provider's request limit was reached. Try again later.",
            Self::InvalidKey => "Enter a valid API key (letters, digits, - and _ only).",
            Self::InvalidLink => {
                "Only direct .gif links from GIPHY, Tenor, Gfycat, KLIPY, Gifbox or Discord are accepted."
            }
            Self::InvalidCategory => "Category names use 1 to 32 characters, up to 24 categories.",
            Self::InvalidQuery => "GIF searches can contain up to 50 characters.",
            Self::NoMoreResults => "No more GIFs available.",
            Self::InvalidAsset => "Invalid GIF source or image.",
            Self::TooLarge => "This GIF exceeds the download or automatic preview limit.",
            Self::Unavailable => {
                "Could not load GIFs. Check your connection and saved API key."
            }
            Self::Storage => "The GIF library could not be saved or read.",
            Self::KeyringLocked => "The system keyring is locked. Saved GIFs remain available.",
            Self::KeyringUnavailable => {
                "The system keyring could not save or load the GIF provider API key."
            }
            Self::InvalidAccount => "The account changed. Reopen GIFs on the intended account.",
            Self::LibraryFull => {
                "Saved GIF metadata exceeds 4 MiB. Remove saved GIFs before adding more."
            }
            Self::MissingFile => "This saved GIF file is no longer available.",
            Self::Busy => "The GIF provider API key is still being changed.",
        })
    }
}
impl std::error::Error for Error {}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GifAsset {
    pub url: Option<String>,
    pub path: Option<PathBuf>,
    pub width: u32,
    pub height: u32,
    pub size: u64,
    pub sha256: Option<String>,
}
impl GifAsset {
    /// Verified local descriptor for the existing sandboxed texture/animation loader.
    pub fn attachment(&self) -> Option<Attachment> {
        let hash = decode_hash(self.sha256.as_deref()?)?;
        let address = self.url.clone().unwrap_or_else(|| {
            format!(
                "https://local-gifs.invalid/{}.gif",
                self.sha256.as_deref().unwrap()
            )
        });
        let mut file = Attachment::bare(&address)?;
        file.name = "animation.gif".into();
        file.mime = "image/gif".into();
        file.size = Some(self.size);
        file.width = Some(self.width);
        file.height = Some(self.height);
        file.manual = true;
        file.hashes.insert("sha-256".into(), hash);
        Some(file)
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GifItem {
    pub id: String,
    pub title: String,
    pub original: GifAsset,
    pub preview: GifAsset,
    pub favorite: bool,
    pub recent: bool,
    /// Provider tags, kept for searching and for suggesting favorite categories.
    #[serde(default)]
    pub tags: Vec<String>,
    /// User-chosen favorites category; `None` is the "Uncategorized" placeholder.
    #[serde(default)]
    pub category: Option<String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Page {
    pub items: Vec<GifItem>,
    /// Provider-specific continuation (offset, page number or opaque cursor).
    pub next: Option<String>,
    /// The provider that served this page, for attribution ("Powered by …").
    #[serde(default)]
    pub provider: Option<Provider>,
    /// Served from an expired cache entry because the provider could not be reached.
    #[serde(skip)]
    pub stale: bool,
}
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub favorites: Vec<GifItem>,
    pub recents: Vec<GifItem>,
}
#[derive(Clone, Debug, Default)]
pub struct Progress {
    pub stage: String,
    pub bytes: u64,
    pub total: Option<u64>,
    pub active: bool,
    pub error: Option<String>,
}
#[derive(Clone)]
pub struct Request {
    cancelled: Arc<AtomicBool>,
    changed: Arc<tokio::sync::watch::Sender<bool>>,
    progress: Arc<Mutex<Progress>>,
    decoder: gio::Cancellable,
}
impl Default for Request {
    fn default() -> Self {
        Self::new()
    }
}
impl Request {
    pub fn new() -> Self {
        let (changed, _) = tokio::sync::watch::channel(false);
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            changed: Arc::new(changed),
            progress: Arc::new(Mutex::new(Progress {
                stage: "Preparing GIF".into(),
                active: true,
                ..Default::default()
            })),
            decoder: gio::Cancellable::new(),
        }
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.decoder.cancel();
        self.changed.send_replace(true);
    }
    fn update(&self, stage: &str, bytes: u64, total: Option<u64>) {
        *self.progress.lock().unwrap() = Progress {
            stage: stage.into(),
            bytes,
            total,
            active: true,
            error: None,
        };
    }
    fn finish<T>(&self, result: &Result<T>) {
        let mut p = self.progress.lock().unwrap();
        p.active = false;
        p.error = result.as_ref().err().map(ToString::to_string);
        if result.is_ok() {
            p.stage = "Complete".into();
        }
    }
}
struct Owner {
    account: String,
    path: PathBuf,
    cache: PathBuf,
    gate: Mutex<()>,
    valid: AtomicBool,
    key_saving: AtomicBool,
    epoch: AtomicU64,
    changed: tokio::sync::watch::Sender<u64>,
}
impl Owner {
    fn invalidate(&self) {
        self.valid.store(false, Ordering::Release);
        self.bump();
    }
    fn bump(&self) -> u64 {
        let next = self.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        self.changed.send_replace(next);
        next
    }
}
static OWNERS: LazyLock<Mutex<HashMap<PathBuf, Weak<Owner>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static LIFECYCLE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static KEYS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static SEARCHES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
static DOWNLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
static DECODERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
#[derive(Clone)]
pub struct Library {
    owner: Arc<Owner>,
}
#[derive(Clone)]
struct Context {
    owner: Arc<Owner>,
    request: Request,
    search: Option<u64>,
}
impl Context {
    fn check(&self) -> Result<()> {
        if !self.owner.valid.load(Ordering::Acquire) {
            Err(Error::InvalidAccount)
        } else if self.request.cancelled.load(Ordering::Acquire)
            || self
                .search
                .is_some_and(|epoch| epoch != self.owner.epoch.load(Ordering::Acquire))
        {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
    async fn cancellation(&self) {
        let mut owner = self.owner.changed.subscribe();
        let mut job = self.request.changed.subscribe();
        while self.check().is_ok() {
            tokio::select! {_=owner.changed()=>{},_=job.changed()=>{}}
        }
    }
}
fn executor() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("monogram-gifs")
            .enable_all()
            .build()
            .expect("GIF executor")
    })
}
async fn worker<T: Send + 'static>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    executor()
        .spawn_blocking(work)
        .await
        .map_err(|_| Error::Storage)?
}
struct Abort {
    abort: tokio::task::AbortHandle,
    request: Request,
    finished: bool,
}
impl Drop for Abort {
    fn drop(&mut self) {
        if !self.finished {
            self.request.cancel();
            self.abort.abort();
        }
    }
}
impl Library {
    /// Opening a local library never reads a provider key or contacts GIPHY.
    pub async fn open(account: &str) -> Result<Self> {
        if crate::protocol::bare(account).ok().as_deref() != Some(account) {
            return Err(Error::InvalidAccount);
        }
        let _lifecycle = LIFECYCLE.lock().await;
        let account = account.to_owned();
        worker(move || {
            let (path, cache) = roots(&account)?;
            let mut owners = OWNERS.lock().unwrap();
            if let Some(owner) = owners
                .get(&path)
                .and_then(Weak::upgrade)
                .filter(|owner| owner.valid.load(Ordering::Acquire))
            {
                return Ok(Self { owner });
            }
            private_dir(&path)?;
            private_dir(&path.join("originals"))?;
            private_dir(&path.join("previews"))?;
            private_dir(&cache)?;
            let (changed, _) = tokio::sync::watch::channel(0);
            let owner = Arc::new(Owner {
                account,
                path: path.clone(),
                cache,
                gate: Mutex::new(()),
                valid: AtomicBool::new(true),
                key_saving: AtomicBool::new(false),
                epoch: AtomicU64::new(0),
                changed,
            });
            init_schema(&open_db(&owner)?)?;
            owners.insert(path, Arc::downgrade(&owner));
            Ok(Self { owner })
        })
        .await
    }
    pub fn account(&self) -> &str {
        &self.owner.account
    }
    #[cfg(test)]
    pub(crate) async fn fixture_cached_page(
        &self,
        key: &str,
        query: &str,
        cursor: Option<String>,
        page: Page,
    ) {
        let owner = self.owner.clone();
        let id = hash(
            format!(
                "giphy\n{key}\n{query}\n{}",
                cursor.as_deref().unwrap_or("")
            )
            .as_bytes(),
        );
        worker(move || {
            let _gate = owner.gate.lock().unwrap();
            open_db(&owner)?
                .execute(
                    "INSERT OR REPLACE INTO pages VALUES(?,?,?)",
                    params![
                        id,
                        serde_json::to_string(&page).unwrap(),
                        seconds() + CACHE_SECONDS
                    ],
                )
                .map_err(|_| Error::Storage)?;
            Ok(())
        })
        .await
        .unwrap();
    }
    /// Account lifecycle only; close individual views with Request::cancel instead.
    pub fn cancel(&self) {
        self.owner.invalidate();
    }
    /// Providers that have a saved key, in `Provider::ALL` order.
    pub async fn configured_providers(&self) -> Result<Vec<Provider>> {
        let owner = self.owner.clone();
        executor()
            .spawn(async move {
                let mut found = Vec::new();
                for provider in Provider::ALL {
                    check_owner(&owner)?;
                    let key = crate::credentials::load_service(&owner.account, provider.service())
                        .await
                        .map_err(key_error)?;
                    if key.is_some() {
                        found.push(provider);
                    }
                }
                check_owner(&owner)?;
                Ok(found)
            })
            .await
            .map_err(|_| Error::KeyringUnavailable)?
    }
    pub async fn configured(&self) -> Result<bool> {
        Ok(!self.configured_providers().await?.is_empty())
    }
    /// The provider used for search: the saved choice when it has a key, else the first with one.
    pub async fn active_provider(&self) -> Result<Option<Provider>> {
        let configured = self.configured_providers().await?;
        let owner = self.owner.clone();
        let chosen = worker(move || {
            let _gate = owner.gate.lock().unwrap();
            meta_get(&open_db(&owner)?, "provider")
        })
        .await?
        .and_then(|value| Provider::from_service(&value));
        Ok(chosen
            .filter(|provider| configured.contains(provider))
            .or_else(|| configured.first().copied()))
    }
    pub async fn set_active_provider(&self, provider: Provider) -> Result<()> {
        let owner = self.owner.clone();
        worker(move || {
            let _gate = owner.gate.lock().unwrap();
            let db = open_db(&owner)?;
            meta_set(&db, "provider", provider.service())?;
            db.execute("DELETE FROM pages", [])
                .map_err(|_| Error::Storage)?;
            Ok(())
        })
        .await?;
        self.owner.bump();
        Ok(())
    }
    pub async fn save_key(&self, provider: Provider, value: Zeroizing<String>) -> Result<()> {
        let key = Zeroizing::new(value.trim().to_owned());
        if !key.is_empty() && !providers::valid_key(&key) {
            return Err(Error::InvalidKey);
        }
        check_owner(&self.owner)?;
        self.owner.key_saving.store(true, Ordering::Release);
        let epoch = self.owner.bump();
        let owner = self.owner.clone();
        let service = provider.service();
        let removing = key.is_empty();
        executor()
            .spawn(async move {
                let _keys = KEYS.lock().await;
                let result = async {
                    check_owner(&owner)?;
                    if owner.epoch.load(Ordering::Acquire) != epoch {
                        return Err(Error::Cancelled);
                    }
                    if key.is_empty() {
                        crate::credentials::remove_service(&owner.account, service)
                            .await
                            .map_err(key_error)?;
                    } else {
                        crate::credentials::save_service(&owner.account, service, key)
                            .await
                            .map_err(key_error)?;
                    }
                    if !owner.valid.load(Ordering::Acquire) {
                        let _ = crate::credentials::remove_service(&owner.account, service).await;
                        return Err(Error::InvalidAccount);
                    }
                    let owner = owner.clone();
                    worker(move || {
                        let _gate = owner.gate.lock().unwrap();
                        check_owner(&owner)?;
                        let db = open_db(&owner)?;
                        db.execute("DELETE FROM pages", [])
                            .map_err(|_| Error::Storage)?;
                        // A newly saved key becomes the search provider.
                        if !removing {
                            let _ = meta_set(&db, "provider", service);
                        }
                        Ok(())
                    })
                    .await
                }
                .await;
                if owner.epoch.load(Ordering::Acquire) == epoch {
                    owner.key_saving.store(false, Ordering::Release);
                }
                result
            })
            .await
            .map_err(|_| Error::KeyringUnavailable)?
    }
    pub async fn remove_key(&self, provider: Provider) -> Result<()> {
        self.save_key(provider, Zeroizing::new(String::new())).await
    }
    async fn operation<
        T: Send + 'static,
        F: std::future::Future<Output = Result<T>> + Send + 'static,
    >(
        &self,
        request: Request,
        search: bool,
        stage: &str,
        work: impl FnOnce(Context) -> F + Send + 'static,
    ) -> Result<T> {
        request.update(stage, 0, None);
        let context = Context {
            owner: self.owner.clone(),
            request: request.clone(),
            search: search.then(|| self.owner.epoch.load(Ordering::Acquire)),
        };
        let cancel = context.clone();
        let task=executor().spawn(async move{context.check()?;tokio::select!{biased;_=cancel.cancellation()=>{cancel.request.cancel();Err(Error::Cancelled)},result=work(context)=>result}});
        let mut guard = Abort {
            abort: task.abort_handle(),
            request: request.clone(),
            finished: false,
        };
        let result = task.await.unwrap_or(Err(Error::Unavailable));
        guard.finished = true;
        request.finish(&result);
        result
    }
    pub async fn snapshot(&self) -> Result<Snapshot> {
        let owner = self.owner.clone();
        worker(move || {
            let _gate = owner.gate.lock().unwrap();
            check_owner(&owner)?;
            read_snapshot(&owner)
        })
        .await
    }
    pub async fn search(
        &self,
        query: String,
        cursor: Option<String>,
        request: Request,
    ) -> Result<Page> {
        self.operation(request, true, "Searching GIFs", move |context| async move {
            search(context, query, cursor).await
        })
        .await
    }
    pub async fn preview(&self, item: GifItem, request: Request) -> Result<GifAsset> {
        self.operation(
            request,
            false,
            "Loading GIF preview",
            move |context| async move { preview(context, item).await },
        )
        .await
    }
    pub async fn original(&self, item: GifItem, request: Request) -> Result<GifAsset> {
        self.operation(
            request,
            false,
            "Downloading GIF",
            move |context| async move { asset(context, item.original, false).await },
        )
        .await
    }
    pub async fn remember(&self, item: GifItem, request: Request) -> Result<GifItem> {
        self.change(item, None, false, request).await
    }
    pub async fn set_favorite(
        &self,
        item: GifItem,
        favorite: bool,
        request: Request,
    ) -> Result<GifItem> {
        self.change(item, Some(favorite), false, request).await
    }
    async fn change(
        &self,
        item: GifItem,
        favorite: Option<bool>,
        remove_recent: bool,
        request: Request,
    ) -> Result<GifItem> {
        self.operation(request, false, "Saving GIF", move |context| async move {
            change_library(context, item, favorite, remove_recent).await
        })
        .await
    }
    /// Add a pasted direct `.gif` link from an allowlisted host as a favorite.
    pub async fn add_link(&self, address: &str, request: Request) -> Result<GifItem> {
        let url = providers::sanitize_link(address).ok_or(Error::InvalidLink)?;
        let item = GifItem {
            id: format!("link-{}", hash(url.as_str().as_bytes())),
            title: url
                .path_segments()
                .and_then(|mut segments| segments.next_back().map(str::to_owned))
                .map(|name| name.trim_end_matches(".gif").chars().take(64).collect())
                .unwrap_or_default(),
            original: GifAsset {
                url: Some(url.to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut item = item;
        item.preview = item.original.clone();
        self.change(item, Some(true), false, request).await
    }
    /// The favorite whose stored bytes equal this file, if any (used by the star on chat GIFs).
    pub async fn favorite_for_file(&self, path: PathBuf) -> Result<Option<GifItem>> {
        let owner = self.owner.clone();
        worker(move || {
            let sha = file_sha(&path)?;
            let _gate = owner.gate.lock().unwrap();
            check_owner(&owner)?;
            Ok(read_snapshot(&owner)?
                .favorites
                .into_iter()
                .find(|item| item.original.sha256.as_deref() == Some(sha.as_str())))
        })
        .await
    }
    /// Put a favorite into a category, or back into the placeholder with `None`.
    pub async fn set_category(&self, item: &GifItem, category: Option<String>) -> Result<GifItem> {
        let id = library_id(item)?;
        let owner = self.owner.clone();
        worker(move || {
            let _gate = owner.gate.lock().unwrap();
            check_owner(&owner)?;
            set_category(&owner, &id, category)
        })
        .await
    }
    pub async fn import_local(
        &self,
        path: PathBuf,
        title: String,
        request: Request,
    ) -> Result<GifItem> {
        self.operation(request, false, "Importing GIF", move |context| async move {
            import_local(context, path, title).await
        })
        .await
    }
}

fn key_error(error: crate::credentials::Error) -> Error {
    match error {
        crate::credentials::Error::Locked => Error::KeyringLocked,
        _ => Error::KeyringUnavailable,
    }
}
fn check_owner(owner: &Owner) -> Result<()> {
    owner
        .valid
        .load(Ordering::Acquire)
        .then_some(())
        .ok_or(Error::InvalidAccount)
}
pub fn valid_key(value: &str) -> bool {
    providers::valid_key(value)
}
pub fn valid_asset_url(address: &str) -> bool {
    asset_url(address).is_ok()
}
fn asset_url(address: &str) -> Result<Url> {
    providers::asset_url(address).ok_or(Error::InvalidAsset)
}
fn file_sha(path: &Path) -> Result<String> {
    if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) {
        return Err(Error::MissingFile);
    }
    let mut input = fs::File::open(path).map_err(|_| Error::MissingFile)?;
    if input.metadata().map_err(|_| Error::Storage)?.len() > crate::file_share::MAX {
        return Err(Error::TooLarge);
    }
    let mut sha = Hasher::new(MessageDigest::sha256()).map_err(|_| Error::Storage)?;
    let mut buffer = [0; 65536];
    let mut count = 0u64;
    loop {
        let n = input.read(&mut buffer).map_err(|_| Error::Storage)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        if count > crate::file_share::MAX {
            return Err(Error::TooLarge);
        }
        sha.update(&buffer[..n]).map_err(|_| Error::Storage)?;
    }
    Ok(hex(&sha.finish().map_err(|_| Error::Storage)?))
}
fn hash(bytes: &[u8]) -> String {
    hex(&openssl::sha::sha256(bytes))
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn decode_hash(value: &str) -> Option<Vec<u8>> {
    if value.len() != 64 || !value.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&value[i..i + 2], 16).ok())
        .collect()
}
fn roots(account: &str) -> Result<(PathBuf, PathBuf)> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|path| PathBuf::from(path).join(".local/share")))
        .ok_or(Error::Storage)?;
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|path| PathBuf::from(path).join(".cache")))
        .ok_or(Error::Storage)?;
    let id = hash(account.as_bytes());
    Ok((
        data.join("monogram-desktop/gifs").join(&id),
        cache.join("monogram-desktop/gifs").join(id),
    ))
}
fn private_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|_| Error::Storage)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|_| Error::Storage)
}
fn open_db(owner: &Owner) -> Result<Connection> {
    check_owner(owner)?;
    let path = owner.path.join("gifs.sqlite3");
    // Runs on the GIF executor, never the UI thread: a busy database gets 5 attempts with a
    // back-off, and then a longer busy wait for every statement on the connection.
    let mut attempt = 0u64;
    let db = loop {
        let opened = Connection::open(&path).and_then(|db| {
            db.busy_timeout(Duration::from_millis(1000))?;
            // Taking the lock once proves the file is usable before the caller's statements run.
            db.execute_batch("PRAGMA user_version")?;
            Ok(db)
        });
        match opened {
            Ok(db) => break db,
            Err(e) if attempt < 4 && crate::storage::Store::transient(&e) => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(100 * attempt));
                check_owner(owner)?;
            }
            Err(_) => return Err(Error::Storage),
        }
    };
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|_| Error::Storage)?;
    Ok(db)
}
fn init_schema(db: &Connection) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS library(id TEXT PRIMARY KEY,body TEXT NOT NULL,favorite INTEGER NOT NULL,recent INTEGER NOT NULL,position INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS files(id TEXT PRIMARY KEY,body TEXT NOT NULL,used INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS pages(id TEXT PRIMARY KEY,body TEXT NOT NULL,expires INTEGER NOT NULL);CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY,value TEXT NOT NULL);").map_err(|_| Error::Storage)
}
fn seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .min(i64::MAX as u64) as i64
}
fn meta_get(db: &Connection, key: &str) -> Result<Option<String>> {
    db.query_row("SELECT value FROM meta WHERE key=?", [key], |row| row.get(0))
        .optional()
        .map_err(|_| Error::Storage)
}
fn meta_set(db: &Connection, key: &str, value: &str) -> Result<()> {
    db.execute(
        "INSERT INTO meta VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value],
    )
    .map_err(|_| Error::Storage)?;
    Ok(())
}
/// Random per-install identifier some providers want for personalization; it is not derived
/// from the account address.
fn customer_id(owner: &Owner) -> Result<String> {
    let db = open_db(owner)?;
    if let Some(id) = meta_get(&db, "customer")?.filter(|id| id.len() == 32) {
        return Ok(id);
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    meta_set(&db, "customer", &id)?;
    Ok(id)
}
fn library_id(item: &GifItem) -> Result<String> {
    if let Some(url) = &item.original.url {
        Ok(format!("url:{}", asset_url(url)?))
    } else if let Some(sha) = item
        .original
        .sha256
        .as_ref()
        .filter(|sha| decode_hash(sha).is_some())
    {
        Ok(format!("local:{sha}"))
    } else {
        Err(Error::InvalidAsset)
    }
}
pub(crate) fn gif_dimensions(header: &[u8]) -> Result<(u32, u32)> {
    if header.len() < 13 || !(header.starts_with(b"GIF87a") || header.starts_with(b"GIF89a")) {
        return Err(Error::InvalidAsset);
    }
    let w = u16::from_le_bytes([header[6], header[7]]) as u32;
    let h = u16::from_le_bytes([header[8], header[9]]) as u32;
    if w == 0 || h == 0 || w > 16384 || h > 16384 || u64::from(w) * u64::from(h) > 64_000_000 {
        return Err(Error::TooLarge);
    }
    Ok((w, h))
}
fn owned_path(owner: &Owner, path: &Path) -> bool {
    if !fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()) {
        return false;
    }
    let Ok(path) = path.canonicalize() else {
        return false;
    };
    [&owner.path, &owner.cache]
        .into_iter()
        .any(|root| root.canonicalize().is_ok_and(|root| path.starts_with(root)))
}
fn local_asset(owner: &Owner, source: &GifAsset, limit: u64) -> Option<GifAsset> {
    let path = source.path.as_ref()?;
    if !owned_path(owner, path) {
        return None;
    }
    let mut input = fs::File::open(path).ok()?;
    let size = input.metadata().ok()?.len();
    if size == 0
        || size > limit
        || source.size != size
        || decode_hash(source.sha256.as_deref()?).is_none()
    {
        return None;
    }
    let mut header = [0; 13];
    input.read_exact(&mut header).ok()?;
    let (width, height) = gif_dimensions(&header).ok()?;
    Some(GifAsset {
        width,
        height,
        ..source.clone()
    })
}
fn read_snapshot(owner: &Owner) -> Result<Snapshot> {
    let db = open_db(owner)?;
    let mut query = db
        .prepare("SELECT body FROM library ORDER BY position DESC,id")
        .map_err(|_| Error::Storage)?;
    let rows = query
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|_| Error::Storage)?;
    let mut snapshot = Snapshot::default();
    for body in rows.flatten() {
        let Ok(mut item) = serde_json::from_str::<GifItem>(&body) else {
            continue;
        };
        if library_id(&item).is_err() {
            continue;
        }
        item.original.path =
            local_asset(owner, &item.original, crate::file_share::MAX).and_then(|asset| asset.path);
        item.preview.path =
            local_asset(owner, &item.preview, PREVIEW_LIMIT).and_then(|asset| asset.path);
        if item.preview.path.is_none() && item.original.size <= PREVIEW_LIMIT {
            item.preview = item.original.clone();
        }
        if item.favorite {
            snapshot.favorites.push(item.clone());
        }
        if item.recent {
            snapshot.recents.push(item);
        }
    }
    Ok(snapshot)
}
async fn provider_client(url: &Url, connect: u64, read: u64) -> Result<reqwest::Client> {
    let host = url.host_str().ok_or(Error::InvalidAsset)?;
    let addresses = tokio::net::lookup_host((host, 443))
        .await
        .map_err(|_| Error::Unavailable)?
        .collect::<Vec<_>>();
    if addresses.is_empty()
        || addresses
            .iter()
            .any(|address| !crate::link_previews::public_address(address.ip()))
    {
        return Err(Error::InvalidAsset);
    }
    downloads::client_builder()
        .no_proxy()
        .tls_backend_native()
        .resolve(host, SocketAddr::new(addresses[0].ip(), 443))
        .connect_timeout(Duration::from_secs(connect))
        .read_timeout(Duration::from_secs(read))
        .build()
        .map_err(|_| Error::Unavailable)
}
async fn search(context: Context, query: String, cursor: Option<String>) -> Result<Page> {
    if query.chars().count() > 50 {
        return Err(Error::InvalidQuery);
    }
    if context.owner.key_saving.load(Ordering::Acquire) {
        return Err(Error::Busy);
    }
    let library = Library {
        owner: context.owner.clone(),
    };
    let provider = library
        .active_provider()
        .await?
        .ok_or(Error::KeyRequired)?;
    let trending = query.is_empty();
    if let Some(cursor) = &cursor
        && !providers::valid_cursor(provider, trending, cursor)
    {
        return Err(Error::NoMoreResults);
    }
    let key = crate::credentials::load_service(&context.owner.account, provider.service())
        .await
        .map_err(key_error)?
        .ok_or(Error::KeyRequired)?;
    if !providers::valid_key(&key) {
        return Err(Error::InvalidKey);
    }
    context.check()?;
    let material = Zeroizing::new(format!(
        "{}\n{}\n{query}\n{}",
        provider.service(),
        key.as_str(),
        cursor.as_deref().unwrap_or("")
    ));
    let cache_id = hash(material.as_bytes());
    let owner = context.owner.clone();
    let lookup = cache_id.clone();
    let customer = {
        let owner = context.owner.clone();
        worker(move || {
            let _gate = owner.gate.lock().unwrap();
            customer_id(&owner)
        })
        .await?
    };
    let cached = worker(move || {
        let _gate = owner.gate.lock().unwrap();
        cache_lookup(&open_db(&owner)?, &lookup, seconds())
    })
    .await
    .unwrap_or(None);
    let mut stale = None;
    match cached {
        Some((mut page, true)) => {
            page.provider = Some(provider);
            return decorate(context, page).await;
        }
        Some((page, false)) => stale = Some(page),
        None => {}
    }
    let _slot = SEARCHES.acquire().await.map_err(|_| Error::Unavailable)?;
    context.check()?;
    let url = providers::request_url(provider, &key, &query, cursor.as_deref(), &customer)
        .ok_or(Error::InvalidKey)?;
    let fetched = async {
        let client = provider_client(&url, 10, 15).await?;
        context.check()?;
        let mut response = client
            .get(url)
            .header(header::USER_AGENT, "Monogram-GIFs/1")
            .header(header::ACCEPT, "application/json")
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err(Error::KeyRejected),
            429 => return Err(Error::RateLimited),
            _ => return Err(Error::Unavailable),
        }
        if response
            .headers()
            .get(header::CONTENT_ENCODING)
            .is_some_and(|value| !value.as_bytes().eq_ignore_ascii_case(b"identity"))
            || response
                .content_length()
                .is_some_and(|size| size > JSON_LIMIT as u64)
        {
            return Err(Error::TooLarge);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
            context.check()?;
            if bytes.len() + chunk.len() > JSON_LIMIT {
                return Err(Error::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
            context.request.update(
                "Searching GIFs",
                bytes.len() as u64,
                response.content_length(),
            );
        }
        providers::parse_page(provider, &bytes, trending).ok_or(Error::Unavailable)
    };
    let fetched = tokio::time::timeout(Duration::from_secs(30), fetched)
        .await
        .map_err(|_| Error::Unavailable)
        .and_then(|result| result);
    let mut page = match fetched {
        Ok(page) => page,
        // Offline, rate limited or a provider outage: show what was cached, marked stale.
        Err(Error::Unavailable | Error::RateLimited) if stale.is_some() => {
            let mut page = stale.take().unwrap();
            page.provider = Some(provider);
            page.stale = true;
            return decorate(context, page).await;
        }
        Err(error) => return Err(error),
    };
    page.provider = Some(provider);
    context.check()?;
    let owner = context.owner.clone();
    let stored = page.clone();
    let save = context.clone();
    let _=worker(move||{let _gate=owner.gate.lock().unwrap();save.check()?;let db=open_db(&owner)?;let body=serde_json::to_string(&stored).map_err(|_|Error::Storage)?;
        db.execute("INSERT INTO pages VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body,expires=excluded.expires",params![cache_id,body,seconds()+CACHE_SECONDS]).map_err(|_|Error::Storage)?;
        prune_pages(&db,seconds())?;Ok(())}).await;
    decorate(context, page).await
}
/// `Some((page, fresh))`; entries older than the stale grace period are ignored.
fn cache_lookup(db: &Connection, id: &str, now: i64) -> Result<Option<(Page, bool)>> {
    let row: Option<(String, i64)> = db
        .query_row(
            "SELECT body,expires FROM pages WHERE id=? AND expires>?",
            params![id, now - STALE_SECONDS],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|_| Error::Storage)?;
    Ok(row.and_then(|(body, expires)| {
        Some((serde_json::from_str::<Page>(&body).ok()?, expires > now))
    }))
}
fn prune_pages(db: &Connection, now: i64) -> Result<()> {
    db.execute(
        "DELETE FROM pages WHERE expires<=? OR id NOT IN(SELECT id FROM pages ORDER BY expires DESC,id LIMIT ?)",
        params![now - STALE_SECONDS, CACHE_PAGES],
    )
    .map_err(|_| Error::Storage)?;
    Ok(())
}
async fn decorate(context: Context, mut page: Page) -> Result<Page> {
    context.check()?;
    let owner = context.owner.clone();
    let fallback = page.clone();
    let fence = context.clone();
    let result = worker(move || {
        context.check()?;
        let _gate = owner.gate.lock().unwrap();
        let snapshot = read_snapshot(&owner)?;
        let saved = snapshot
            .favorites
            .into_iter()
            .chain(snapshot.recents)
            .filter_map(|item| Some((library_id(&item).ok()?, item)))
            .collect::<HashMap<_, _>>();
        for item in &mut page.items {
            if let Ok(id) = library_id(item)
                && let Some(local) = saved.get(&id)
            {
                item.favorite = local.favorite;
                item.recent = local.recent;
                item.category = local.category.clone();
                if local.original.path.is_some() {
                    item.original = local.original.clone();
                }
                if local.preview.path.is_some() {
                    item.preview = local.preview.clone();
                }
            }
        }
        Ok(page)
    })
    .await;
    fence.check()?;
    Ok(result.unwrap_or(fallback))
}

struct Temporary(PathBuf);
impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn temporary(dir: &Path) -> Result<(Temporary, fs::File)> {
    private_dir(dir)?;
    let path = Temporary(dir.join(format!(".{}.part", uuid::Uuid::new_v4())));
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path.0)
        .map_err(|_| Error::Storage)?;
    Ok((path, file))
}
fn gif_structure(path: &Path, context: &Context) -> Result<(u32, u32)> {
    let mut file = std::io::BufReader::with_capacity(
        65536,
        fs::File::open(path).map_err(|_| Error::MissingFile)?,
    );
    let mut header = [0; 13];
    file.read_exact(&mut header)
        .map_err(|_| Error::InvalidAsset)?;
    let (width, height) = gif_dimensions(&header)?;
    let mut count = 13u64;
    let mut last = std::time::Instant::now();
    fn skip(file: &mut impl Read, length: usize, count: &mut u64) -> Result<()> {
        let mut bytes = [0; 768];
        file.read_exact(&mut bytes[..length])
            .map_err(|_| Error::InvalidAsset)?;
        *count += length as u64;
        Ok(())
    }
    fn blocks(
        file: &mut impl Read,
        context: &Context,
        count: &mut u64,
        last: &mut std::time::Instant,
    ) -> Result<()> {
        loop {
            context.check()?;
            let mut length = [0];
            file.read_exact(&mut length)
                .map_err(|_| Error::InvalidAsset)?;
            *count += 1;
            if length[0] == 0 {
                return Ok(());
            }
            skip(file, length[0] as usize, count)?;
            if last.elapsed() > Duration::from_millis(80) {
                context.request.update("Checking GIF", *count, None);
                *last = std::time::Instant::now();
            }
        }
    }
    if header[10] & 0x80 != 0 {
        skip(
            &mut file,
            3usize << (usize::from(header[10] & 7) + 1),
            &mut count,
        )?;
    }
    let mut frames = 0u64;
    loop {
        context.check()?;
        let mut tag = [0];
        file.read_exact(&mut tag).map_err(|_| Error::InvalidAsset)?;
        count += 1;
        match tag[0] {
            0x21 => {
                skip(&mut file, 1, &mut count)?;
                blocks(&mut file, context, &mut count, &mut last)?;
            }
            0x2c => {
                let mut image = [0; 9];
                file.read_exact(&mut image)
                    .map_err(|_| Error::InvalidAsset)?;
                count += 9;
                let x = u16::from_le_bytes([image[0], image[1]]) as u32;
                let y = u16::from_le_bytes([image[2], image[3]]) as u32;
                let w = u16::from_le_bytes([image[4], image[5]]) as u32;
                let h = u16::from_le_bytes([image[6], image[7]]) as u32;
                if w == 0
                    || h == 0
                    || w > 16384
                    || h > 16384
                    || u64::from(w) * u64::from(h) > 64_000_000
                    || x + w > width
                    || y + h > height
                {
                    return Err(Error::TooLarge);
                }
                if image[8] & 0x80 != 0 {
                    skip(
                        &mut file,
                        3usize << (usize::from(image[8] & 7) + 1),
                        &mut count,
                    )?;
                }
                let mut code = [0];
                file.read_exact(&mut code)
                    .map_err(|_| Error::InvalidAsset)?;
                count += 1;
                if !(2..=8).contains(&code[0]) {
                    return Err(Error::InvalidAsset);
                }
                blocks(&mut file, context, &mut count, &mut last)?;
                frames += 1;
            }
            0x3b => {
                return if frames > 0 {
                    Ok((width, height))
                } else {
                    Err(Error::InvalidAsset)
                };
            }
            _ => return Err(Error::InvalidAsset),
        }
    }
}
fn inspect(path: &Path, context: &Context, decode: bool) -> Result<(u32, u32)> {
    use std::io::{Seek, SeekFrom};
    context.check()?;
    let mut input = fs::File::open(path).map_err(|_| Error::MissingFile)?;
    let mut header = [0; 13];
    input
        .read_exact(&mut header)
        .map_err(|_| Error::InvalidAsset)?;
    let dimensions = gif_dimensions(&header)?;
    gif_structure(path, context)?;
    input
        .seek(SeekFrom::End(-1))
        .map_err(|_| Error::InvalidAsset)?;
    let mut trailer = [0];
    input
        .read_exact(&mut trailer)
        .map_err(|_| Error::InvalidAsset)?;
    if trailer[0] != 0x3b {
        return Err(Error::InvalidAsset);
    }
    if decode {
        input
            .seek(SeekFrom::Start(0))
            .map_err(|_| Error::InvalidAsset)?;
        let mut decoder = crate::image_loader::Decoder::open(
            downloads::VerifiedFile(input),
            &context.request.decoder,
        )
        .map_err(|_| Error::InvalidAsset)?;
        if decoder.mime != "image/gif" || dimensions != (decoder.width, decoder.height) {
            return Err(Error::InvalidAsset);
        }
        let frame = decoder.frame(320).map_err(|_| Error::InvalidAsset)?;
        if frame.texture.width() > 320 || frame.texture.height() > 320 {
            return Err(Error::InvalidAsset);
        }
    }
    context.check()?;
    Ok(dimensions)
}
fn digest_file(context: &Context, path: &Path, limit: u64) -> Result<String> {
    context.check()?;
    let mut file = fs::File::open(path).map_err(|_| Error::MissingFile)?;
    let size = file.metadata().map_err(|_| Error::Storage)?.len();
    if size == 0 || size > limit {
        return Err(Error::TooLarge);
    }
    let mut hasher = Hasher::new(MessageDigest::sha256()).map_err(|_| Error::Storage)?;
    let mut buffer = [0; 65536];
    let mut total = 0;
    let mut last = std::time::Instant::now();
    loop {
        context.check()?;
        let n = file.read(&mut buffer).map_err(|_| Error::Storage)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > limit {
            return Err(Error::TooLarge);
        }
        hasher.update(&buffer[..n]).map_err(|_| Error::Storage)?;
        if last.elapsed() > Duration::from_millis(80) {
            context.request.update("Checking GIF", total, Some(size));
            last = std::time::Instant::now();
        }
    }
    if total != size {
        return Err(Error::InvalidAsset);
    }
    Ok(hex(&hasher.finish().map_err(|_| Error::Storage)?))
}
fn finish_file(
    context: &Context,
    part: Temporary,
    size: u64,
    sha: String,
    url: Option<String>,
    preview: bool,
    decode: bool,
) -> Result<GifAsset> {
    context.request.update("Preparing GIF", size, Some(size));
    let (width, height) = inspect(&part.0, context, decode)?;
    let dir = if preview {
        &context.owner.cache
    } else {
        &context.owner.path.join("originals")
    };
    let destination = dir.join(format!("{sha}.gif"));
    {
        let _gate = context.owner.gate.lock().unwrap();
        context.check()?;
        fs::rename(&part.0, &destination).map_err(|_| Error::Storage)?;
    }
    let asset = GifAsset {
        url,
        path: Some(destination),
        width,
        height,
        size,
        sha256: Some(sha),
    };
    context.check()?;
    Ok(asset)
}
enum Chunk {
    Data(Vec<u8>),
    Complete,
}
async fn asset(context: Context, source: GifAsset, preview: bool) -> Result<GifAsset> {
    context.check()?;
    let limit = if preview {
        PREVIEW_LIMIT
    } else {
        crate::file_share::MAX
    };
    let local_context = context.clone();
    let local_source = source.clone();
    let ready = worker(move || {
        local_context.check()?;
        let owner = &local_context.owner;
        let found = local_asset(owner, &local_source, limit).or_else(|| {
            let address = local_source.url.as_ref()?;
            if local_source.size > limit {
                return None;
            }
            let _gate = owner.gate.lock().unwrap();
            let db = open_db(owner).ok()?;
            let key = format!(
                "{}:{}",
                if preview { "preview" } else { "original" },
                address
            );
            let body: Option<String> = db
                .query_row("SELECT body FROM files WHERE id=?", [key], |row| row.get(0))
                .optional()
                .ok()
                .flatten();
            let candidate: GifAsset = serde_json::from_str(&body?).ok()?;
            if local_source.size > 0 && local_source.size != candidate.size {
                return None;
            }
            local_asset(owner, &candidate, limit)
        });
        if let Some(found) = found {
            if !preview
                && digest_file(&local_context, found.path.as_ref().unwrap(), limit)?
                    != found.sha256.clone().unwrap_or_default()
            {
                return Ok(None);
            }
            return Ok(Some(found));
        }
        Ok(None)
    })
    .await?;
    if let Some(ready) = ready {
        return Ok(ready);
    }
    if source.size > limit {
        return Err(Error::TooLarge);
    }
    let url = asset_url(source.url.as_deref().ok_or(Error::MissingFile)?)?;
    let _slot = DOWNLOADS.acquire().await.map_err(|_| Error::Unavailable)?;
    context.check()?;
    let download = download(context.clone(), source, url, preview, limit);
    match tokio::time::timeout(Duration::from_secs(60), download).await {
        Ok(result) => result,
        Err(_) => {
            context.request.cancel();
            Err(Error::Unavailable)
        }
    }
}
async fn download(
    context: Context,
    source: GifAsset,
    mut url: Url,
    preview: bool,
    limit: u64,
) -> Result<GifAsset> {
    let canonical = url.to_string();
    for redirect in 0..=5 {
        context.check()?;
        let client = provider_client(&url, 5, 15).await?;
        let mut response = client
            .get(url.clone())
            .header(header::USER_AGENT, "Monogram-GIFs/1")
            .header(header::ACCEPT, "image/gif, application/octet-stream")
            .header(header::ACCEPT_ENCODING, "identity")
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        if [301, 302, 303, 307, 308].contains(&response.status().as_u16()) {
            if redirect == 5 {
                return Err(Error::InvalidAsset);
            }
            let next = response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or(Error::InvalidAsset)?;
            url = asset_url(url.join(next).map_err(|_| Error::InvalidAsset)?.as_str())?;
            continue;
        }
        if response.status().as_u16() != 200 {
            return Err(Error::Unavailable);
        }
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !(mime == "image/gif"
            || mime == "application/octet-stream"
                && url.path().to_ascii_lowercase().ends_with(".gif"))
            || response
                .headers()
                .get(header::CONTENT_ENCODING)
                .is_some_and(|v| !v.as_bytes().eq_ignore_ascii_case(b"identity"))
        {
            return Err(Error::InvalidAsset);
        }
        let expected = response.content_length();
        if expected.is_some_and(|size| size == 0 || size > limit) {
            return Err(Error::TooLarge);
        }
        if source.size > 0 && expected.is_some_and(|size| size != source.size) {
            return Err(Error::InvalidAsset);
        }
        let (send, mut receive) = tokio::sync::mpsc::channel::<Chunk>(2);
        let writing = context.clone();
        let address = canonical.clone();
        let writer = executor().spawn_blocking(move || {
            writing.check()?;
            let dir = if preview {
                writing.owner.cache.clone()
            } else {
                writing.owner.path.join("originals")
            };
            let (part, mut file) = {
                let _gate = writing.owner.gate.lock().unwrap();
                writing.check()?;
                temporary(&dir)?
            };
            let mut hasher = Hasher::new(MessageDigest::sha256()).map_err(|_| Error::Storage)?;
            let mut count = 0;
            let mut complete = false;
            let mut last = std::time::Instant::now();
            while let Some(chunk) = receive.blocking_recv() {
                writing.check()?;
                match chunk {
                    Chunk::Data(bytes) => {
                        count += bytes.len() as u64;
                        if count > limit {
                            return Err(Error::TooLarge);
                        }
                        file.write_all(&bytes).map_err(|_| Error::Storage)?;
                        hasher.update(&bytes).map_err(|_| Error::Storage)?;
                        if last.elapsed() > Duration::from_millis(80) {
                            writing.request.update(
                                if preview {
                                    "Loading GIF preview"
                                } else {
                                    "Downloading GIF"
                                },
                                count,
                                expected,
                            );
                            last = std::time::Instant::now();
                        }
                    }
                    Chunk::Complete => {
                        complete = true;
                        break;
                    }
                }
            }
            drop(file);
            if !complete {
                return Err(Error::Cancelled);
            }
            if count == 0
                || expected.is_some_and(|size| size != count)
                || source.size > 0 && source.size != count
            {
                return Err(Error::InvalidAsset);
            }
            let sha = hex(&hasher.finish().map_err(|_| Error::Storage)?);
            finish_file(&writing, part, count, sha, Some(address), preview, true)
        });
        let mut count = 0;
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
            context.check()?;
            count += chunk.len() as u64;
            if count > limit {
                return Err(Error::TooLarge);
            }
            send.send(Chunk::Data(chunk.to_vec()))
                .await
                .map_err(|_| Error::InvalidAsset)?;
        }
        let _decoder = DECODERS.acquire().await.map_err(|_| Error::Unavailable)?;
        send.send(Chunk::Complete)
            .await
            .map_err(|_| Error::InvalidAsset)?;
        drop(send);
        let result = writer.await.map_err(|_| Error::Unavailable)??;
        context.check()?;
        let owner = context.owner.clone();
        let recorded = result.clone();
        let key = format!(
            "{}:{}",
            if preview { "preview" } else { "original" },
            canonical
        );
        let commit = context.clone();
        worker(move||{let _gate=owner.gate.lock().unwrap();commit.check()?;let db=open_db(&owner)?;
            db.execute("INSERT INTO files VALUES(?,?,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body,used=excluded.used",params![key,serde_json::to_string(&recorded).map_err(|_|Error::Storage)?,seconds()]).map_err(|_|Error::Storage)?;
            db.execute("DELETE FROM files WHERE id NOT IN(SELECT id FROM files ORDER BY used DESC,id LIMIT 512)",[]).map_err(|_|Error::Storage)?;
            trim_previews(&owner.cache);Ok(())}).await?;
        return Ok(result);
    }
    Err(Error::InvalidAsset)
}
async fn preview(context: Context, item: GifItem) -> Result<GifAsset> {
    let owner = context.owner.clone();
    let preferred = item.preview.clone();
    let fallback = item.original.clone();
    if let Some(local) = worker(move || {
        check_owner(&owner)?;
        Ok(local_asset(&owner, &preferred, PREVIEW_LIMIT)
            .or_else(|| local_asset(&owner, &fallback, PREVIEW_LIMIT)))
    })
    .await?
    {
        return Ok(local);
    }
    asset(context, item.preview, true).await
}
fn trim_previews(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut files = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "gif") {
                return None;
            }
            let metadata = entry.metadata().ok()?;
            Some((
                metadata.modified().unwrap_or(UNIX_EPOCH),
                metadata.len(),
                path,
            ))
        })
        .collect::<Vec<_>>();
    files.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    let mut bytes = 0;
    for (index, (_, size, path)) in files.into_iter().enumerate() {
        bytes += size;
        if index >= 128 || bytes > 64 * 1024 * 1024 {
            let _ = fs::remove_file(path);
        }
    }
}
fn copy_into(
    context: &Context,
    source: &Path,
    directory: &Path,
    limit: u64,
    expected: Option<&str>,
    decode: bool,
) -> Result<GifAsset> {
    context.check()?;
    let mut input = fs::File::open(source).map_err(|_| Error::MissingFile)?;
    let size = input.metadata().map_err(|_| Error::Storage)?.len();
    if size == 0 || size > limit {
        return Err(Error::TooLarge);
    }
    let (part, mut output) = {
        let _gate = context.owner.gate.lock().unwrap();
        context.check()?;
        temporary(directory)?
    };
    let mut sha = Hasher::new(MessageDigest::sha256()).map_err(|_| Error::Storage)?;
    let mut buffer = [0; 65536];
    let mut count = 0;
    let mut last = std::time::Instant::now();
    loop {
        context.check()?;
        let n = input.read(&mut buffer).map_err(|_| Error::Storage)?;
        if n == 0 {
            break;
        }
        count += n as u64;
        if count > limit {
            return Err(Error::TooLarge);
        }
        output.write_all(&buffer[..n]).map_err(|_| Error::Storage)?;
        sha.update(&buffer[..n]).map_err(|_| Error::Storage)?;
        if last.elapsed() > Duration::from_millis(80) {
            context.request.update("Saving GIF", count, Some(size));
            last = std::time::Instant::now();
        }
    }
    drop(output);
    if count != size {
        return Err(Error::InvalidAsset);
    }
    let sha = hex(&sha.finish().map_err(|_| Error::Storage)?);
    if expected.is_some_and(|expected| expected != sha) {
        return Err(Error::InvalidAsset);
    }
    let (width, height) = inspect(&part.0, context, decode)?;
    let destination = directory.join(format!("{sha}.gif"));
    {
        let _gate = context.owner.gate.lock().unwrap();
        context.check()?;
        fs::rename(&part.0, &destination).map_err(|_| Error::Storage)?;
    }
    Ok(GifAsset {
        url: None,
        path: Some(destination),
        width,
        height,
        size,
        sha256: Some(sha),
    })
}
async fn import_local(context: Context, path: PathBuf, title: String) -> Result<GifItem> {
    let copy = context.clone();
    let _decoder = DECODERS.acquire().await.map_err(|_| Error::Unavailable)?;
    let original = worker(move || {
        copy_into(
            &copy,
            &path,
            &copy.owner.path.join("originals"),
            crate::file_share::MAX,
            None,
            true,
        )
    })
    .await?;
    context.check()?;
    let item = GifItem {
        id: format!("local-gif-{}", original.sha256.as_deref().unwrap()),
        title: title
            .chars()
            .filter(|c| !c.is_control())
            .take(256)
            .collect(),
        preview: original.clone(),
        original,
        favorite: true,
        ..Default::default()
    };
    let owner = context.owner.clone();
    let commit = context.clone();
    worker(move || {
        let _gate = owner.gate.lock().unwrap();
        commit.check()?;
        update_library(&owner, item, Some(true), false)
    })
    .await
}
async fn change_library(
    context: Context,
    mut item: GifItem,
    favorite: Option<bool>,
    remove_recent: bool,
) -> Result<GifItem> {
    context.check()?;
    if !remove_recent && favorite != Some(false) {
        item.original = asset(context.clone(), item.original.clone(), false).await?;
        if let Ok(ready) = preview(context.clone(), item.clone()).await {
            item.preview = ready;
        }
        if let Some(path) = item
            .preview
            .path
            .clone()
            .filter(|path| path.starts_with(&context.owner.cache))
        {
            let copy = context.clone();
            let expected = item.preview.sha256.clone();
            let url = item.preview.url.clone();
            if let Ok(mut saved) = worker(move || {
                copy_into(
                    &copy,
                    &path,
                    &copy.owner.path.join("previews"),
                    PREVIEW_LIMIT,
                    expected.as_deref(),
                    false,
                )
            })
            .await
            {
                saved.url = url;
                item.preview = saved;
            }
        }
    }
    context.check()?;
    let owner = context.owner.clone();
    worker(move || {
        let _gate = owner.gate.lock().unwrap();
        context.check()?;
        update_library(&owner, item, favorite, remove_recent)
    })
    .await
}
fn update_library(
    owner: &Owner,
    mut item: GifItem,
    favorite: Option<bool>,
    remove_recent: bool,
) -> Result<GifItem> {
    let id = library_id(&item)?;
    let db = open_db(owner)?;
    let mut dropped = Vec::new();
    let transaction = db.unchecked_transaction().map_err(|_| Error::Storage)?;
    let flags: Option<(bool, bool, String)> = transaction
        .query_row(
            "SELECT favorite,recent,body FROM library WHERE id=?",
            [&id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(|_| Error::Storage)?;
    let (old_favorite, old_recent) = if let Some((favorite, recent, body)) = flags {
        let previous: GifItem = serde_json::from_str(&body).map_err(|_| Error::Storage)?;
        if item.original.path.is_none() {
            item.original = previous.original;
        }
        if item.preview.path.is_none() {
            item.preview = previous.preview;
        }
        item.category = previous.category;
        if item.tags.is_empty() {
            item.tags = previous.tags;
        }
        (favorite, recent)
    } else {
        (false, false)
    };
    item.favorite = favorite.unwrap_or(old_favorite);
    item.recent = if favorite.is_none() {
        !remove_recent
    } else {
        old_recent
    };
    if item.favorite || item.recent {
        let position: i64 = transaction
            .query_row(
                "SELECT COALESCE(MAX(position),0)+1 FROM library",
                [],
                |row| row.get(0),
            )
            .map_err(|_| Error::Storage)?;
        let body = serde_json::to_string(&item).map_err(|_| Error::Storage)?;
        transaction.execute("INSERT INTO library VALUES(?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET body=excluded.body,favorite=excluded.favorite,recent=excluded.recent,position=excluded.position",params![id,body,item.favorite,item.recent,position]).map_err(|_|Error::Storage)?;
        let size: i64 = transaction
            .query_row(
                "SELECT COALESCE(SUM(length(CAST(body AS BLOB))),0) FROM library",
                [],
                |row| row.get(0),
            )
            .map_err(|_| Error::Storage)?;
        if size > JSON_LIMIT as i64 {
            return Err(Error::LibraryFull);
        }
    } else {
        transaction
            .execute("DELETE FROM library WHERE id=?", [id])
            .map_err(|_| Error::Storage)?;
        dropped.push(item.clone());
    }
    dropped.extend(trim_recents(&transaction)?);
    check_owner(owner)?;
    transaction.commit().map_err(|_| Error::Storage)?;
    remove_unreferenced(owner, &db, &dropped);
    Ok(item)
}
/// Keep only the newest `RECENT_LIMIT` recents. Older ones that are not favorites are removed;
/// favorites just lose their recent flag. Returns the removed items.
fn trim_recents(transaction: &rusqlite::Transaction<'_>) -> Result<Vec<GifItem>> {
    let mut removed = Vec::new();
    let rows: Vec<(String, String)> = {
        let mut query = transaction
            .prepare("SELECT id,body FROM library WHERE recent=1 ORDER BY position DESC,id LIMIT -1 OFFSET ?")
            .map_err(|_| Error::Storage)?;
        query
            .query_map([RECENT_LIMIT as i64], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|_| Error::Storage)?
            .flatten()
            .collect()
    };
    for (id, body) in rows {
        let Ok(mut old) = serde_json::from_str::<GifItem>(&body) else {
            transaction
                .execute("DELETE FROM library WHERE id=?", [&id])
                .map_err(|_| Error::Storage)?;
            continue;
        };
        old.recent = false;
        if old.favorite {
            let body = serde_json::to_string(&old).map_err(|_| Error::Storage)?;
            transaction
                .execute(
                    "UPDATE library SET recent=0,body=? WHERE id=?",
                    params![body, id],
                )
                .map_err(|_| Error::Storage)?;
        } else {
            transaction
                .execute("DELETE FROM library WHERE id=?", [&id])
                .map_err(|_| Error::Storage)?;
            removed.push(old);
        }
    }
    Ok(removed)
}
/// Delete the private files of items that left the library, unless another entry shares them
/// (the same bytes are stored once per hash).
fn remove_unreferenced(owner: &Owner, db: &Connection, dropped: &[GifItem]) {
    for item in dropped {
        for asset in [&item.original, &item.preview] {
            let (Some(path), Some(sha)) = (&asset.path, asset.sha256.as_deref()) else {
                continue;
            };
            if decode_hash(sha).is_none() || !owned_path(owner, path) {
                continue;
            }
            let pattern = format!("%{sha}%");
            // A failed lookup counts as shared: keep the file rather than risk deleting a used one.
            let shared = db
                .query_row(
                    "SELECT 1 FROM library WHERE body LIKE ? LIMIT 1",
                    [pattern],
                    |_| Ok(()),
                )
                .optional()
                .map_or(true, |found| found.is_some());
            if !shared {
                let _ = fs::remove_file(path);
            }
        }
    }
}
fn set_category(owner: &Owner, id: &str, category: Option<String>) -> Result<GifItem> {
    let category = match category {
        Some(name) => Some(providers::clean_category(&name).ok_or(Error::InvalidCategory)?),
        None => None,
    };
    let db = open_db(owner)?;
    let transaction = db.unchecked_transaction().map_err(|_| Error::Storage)?;
    let body: String = transaction
        .query_row("SELECT body FROM library WHERE id=? AND favorite=1", [id], |row| row.get(0))
        .map_err(|_| Error::Storage)?;
    let mut item: GifItem = serde_json::from_str(&body).map_err(|_| Error::Storage)?;
    if let Some(name) = &category {
        let mut query = transaction
            .prepare("SELECT body FROM library WHERE favorite=1 AND id!=?")
            .map_err(|_| Error::Storage)?;
        let used: std::collections::HashSet<String> = query
            .query_map([id], |row| row.get::<_, String>(0))
            .map_err(|_| Error::Storage)?
            .flatten()
            .filter_map(|body| serde_json::from_str::<GifItem>(&body).ok()?.category)
            .collect();
        if !used.contains(name) && used.len() >= providers::MAX_CATEGORIES {
            return Err(Error::InvalidCategory);
        }
    }
    item.category = category;
    let body = serde_json::to_string(&item).map_err(|_| Error::Storage)?;
    transaction
        .execute("UPDATE library SET body=? WHERE id=?", params![body, id])
        .map_err(|_| Error::Storage)?;
    check_owner(owner)?;
    transaction.commit().map_err(|_| Error::Storage)?;
    Ok(item)
}
/// A verified descriptor for a GIF file we wrote ourselves (hash, size and dimensions are read
/// from the file), for the sandboxed animation player. Blocking: call from a worker.
pub fn file_attachment(path: &Path) -> Result<Attachment> {
    let sha = file_sha(path)?;
    let mut input = fs::File::open(path).map_err(|_| Error::MissingFile)?;
    let size = input.metadata().map_err(|_| Error::Storage)?.len();
    let mut header = [0; 13];
    input.read_exact(&mut header).map_err(|_| Error::InvalidAsset)?;
    let (width, height) = gif_dimensions(&header)?;
    GifAsset {
        url: None,
        path: Some(path.to_owned()),
        width,
        height,
        size,
        sha256: Some(sha),
    }
    .attachment()
    .ok_or(Error::InvalidAsset)
}
/// Account removal. The shared credentials account purge separately removes provider secrets.
pub async fn forget(account: &str) -> Result<()> {
    if crate::protocol::bare(account).ok().as_deref() != Some(account) {
        return Err(Error::InvalidAccount);
    }
    let _lifecycle = LIFECYCLE.lock().await;
    let account = account.to_owned();
    worker(move || {
        let (path, cache) = roots(&account)?;
        let owner = OWNERS
            .lock()
            .unwrap()
            .remove(&path)
            .and_then(|owner| owner.upgrade());
        if let Some(owner) = &owner {
            owner.invalidate();
        }
        let _gate = owner.as_ref().map(|owner| owner.gate.lock().unwrap());
        for directory in [path, cache] {
            if directory.exists() {
                fs::remove_dir_all(directory).map_err(|_| Error::Storage)?;
            }
        }
        Ok(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_giphy_parser_scope_offline_library_and_cancellation() {
        assert!(valid_key("a-valid_key"));
        assert!(!valid_key("bad key"));
        assert!(!valid_key(&"a".repeat(257)));
        assert!(!valid_asset_url("http://media.giphy.com/a.gif"));
        assert!(valid_asset_url("https://media.giphy.com/a.gif"));
        let body=br#"{"data":[{"id":"fixture","title":"GIF","images":{"original":{"url":"https://media.giphy.com/a.gif","width":"1","height":"1","size":"35"},"fixed_width":{"url":"https://media.giphy.com/b.gif","width":"1","height":"1","size":"35"}}}],"pagination":{"offset":0,"count":25,"total_count":1000}}"#;
        let page = providers::parse_page(Provider::Giphy, body, true).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.next.as_deref(), Some("25"));
        assert_eq!(page.items[0].id, "giphy-fixture");
        let root =
            std::env::temp_dir().join(format!("monogram-gif-check-{}", uuid::Uuid::new_v4()));
        let path = root.join("data");
        let cache = root.join("cache");
        private_dir(&path).unwrap();
        private_dir(&cache).unwrap();
        private_dir(&path.join("originals")).unwrap();
        let (changed, _) = tokio::sync::watch::channel(0);
        let owner = Arc::new(Owner {
            account: "gif-check@example.invalid".into(),
            path: path.clone(),
            cache,
            gate: Mutex::new(()),
            valid: AtomicBool::new(true),
            key_saving: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            changed,
        });
        init_schema(&open_db(&owner).unwrap()).unwrap();
        let bytes=b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b";
        let sha = hash(bytes);
        let local = path.join("originals").join(format!("{sha}.gif"));
        fs::write(&local, bytes).unwrap();
        let mut item = page.items[0].clone();
        item.original.path = Some(local.clone());
        item.original.size = bytes.len() as u64;
        item.original.sha256 = Some(sha);
        item.preview = item.original.clone();
        let request = Request::new();
        let context = Context {
            owner: owner.clone(),
            request: request.clone(),
            search: None,
        };
        assert_eq!(gif_structure(&local, &context).unwrap(), (1, 1));
        item = update_library(&owner, item, Some(true), false).unwrap();
        item = update_library(&owner, item, None, false).unwrap();
        assert!(item.favorite && item.recent);
        let mut from_search = page.items[0].clone();
        from_search.original.path = None;
        from_search.preview.path = None;
        update_library(&owner, from_search, Some(false), false).unwrap();
        let snapshot = read_snapshot(&owner).unwrap();
        assert!(snapshot.favorites.is_empty());
        assert_eq!(snapshot.recents.len(), 1);
        assert_eq!(snapshot.recents[0].original.path.as_ref(), Some(&local));
        assert!(snapshot.recents[0].original.attachment().is_some());
        let searching = Context {
            owner: owner.clone(),
            request: Request::new(),
            search: Some(0),
        };
        owner.bump();
        assert_eq!(searching.check(), Err(Error::Cancelled));
        assert!(
            context.check().is_ok(),
            "key changes do not disable saved local files"
        );
        request.cancel();
        assert_eq!(context.check(), Err(Error::Cancelled));
        owner.invalidate();
        assert_eq!(context.check(), Err(Error::InvalidAccount));
        fs::remove_dir_all(root).unwrap();
    }

    fn scratch_owner() -> (Arc<Owner>, PathBuf) {
        let root = std::env::temp_dir().join(format!("monogram-gif-recents-{}", uuid::Uuid::new_v4()));
        let (path, cache) = (root.join("data"), root.join("cache"));
        private_dir(&path).unwrap();
        private_dir(&cache).unwrap();
        private_dir(&path.join("originals")).unwrap();
        let (changed, _) = tokio::sync::watch::channel(0);
        let owner = Arc::new(Owner {
            account: "recents@example.invalid".into(),
            path,
            cache,
            gate: Mutex::new(()),
            valid: AtomicBool::new(true),
            key_saving: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            changed,
        });
        init_schema(&open_db(&owner).unwrap()).unwrap();
        (owner, root)
    }
    fn remote(n: usize) -> GifItem {
        let asset = GifAsset {
            url: Some(format!("https://media.giphy.com/{n}.gif")),
            width: 2,
            height: 2,
            ..Default::default()
        };
        GifItem {
            id: format!("giphy-{n}"),
            tags: vec!["cat".into()],
            preview: asset.clone(),
            original: asset,
            ..Default::default()
        }
    }

    #[test]
    fn recents_hold_twenty_and_drop_the_oldest_but_favorites_survive() {
        let (owner, root) = scratch_owner();
        update_library(&owner, remote(0), Some(true), false).unwrap();
        update_library(&owner, remote(0), None, false).unwrap();
        for n in 1..=24 {
            update_library(&owner, remote(n), None, false).unwrap();
        }
        let snapshot = read_snapshot(&owner).unwrap();
        assert_eq!(snapshot.recents.len(), RECENT_LIMIT);
        let ids: Vec<_> = snapshot.recents.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids[0], "giphy-24", "newest first");
        assert!(ids.contains(&"giphy-5") && !ids.contains(&"giphy-4"), "oldest dropped");
        assert!(!ids.contains(&"giphy-0"), "a favorite that aged out is no longer a recent");
        assert_eq!(snapshot.favorites.len(), 1);
        assert_eq!(snapshot.favorites[0].id, "giphy-0");
        assert!(!snapshot.favorites[0].recent);
        assert_eq!(snapshot.favorites[0].tags, ["cat"], "tags are stored with the GIF");
        // Re-using an old recent moves it to the front instead of growing the list.
        update_library(&owner, remote(5), None, false).unwrap();
        let snapshot = read_snapshot(&owner).unwrap();
        assert_eq!(snapshot.recents.len(), RECENT_LIMIT);
        assert_eq!(snapshot.recents[0].id, "giphy-5");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn favorites_take_one_category_and_the_placeholder_is_none() {
        let (owner, root) = scratch_owner();
        let item = update_library(&owner, remote(1), Some(true), false).unwrap();
        assert_eq!(item.category, None, "uncategorized placeholder");
        let id = library_id(&item).unwrap();
        let moved = set_category(&owner, &id, Some("  Reactions\n".into())).unwrap();
        assert_eq!(moved.category.as_deref(), Some("Reactions"));
        // Toggling the favorite from a search result keeps the chosen category.
        let again = update_library(&owner, remote(1), Some(true), false).unwrap();
        assert_eq!(again.category.as_deref(), Some("Reactions"));
        assert_eq!(set_category(&owner, &id, None).unwrap().category, None);
        assert!(set_category(&owner, &id, Some("\u{7}".into())).is_err());
        for n in 0..providers::MAX_CATEGORIES {
            let item = update_library(&owner, remote(100 + n), Some(true), false).unwrap();
            set_category(&owner, &library_id(&item).unwrap(), Some(format!("c{n}"))).unwrap();
        }
        assert_eq!(
            set_category(&owner, &id, Some("one too many".into())).err(),
            Some(Error::InvalidCategory),
            "categories stay bounded"
        );
        assert!(set_category(&owner, &id, Some("c3".into())).is_ok(), "joining an existing one is fine");
        // Categories only exist for favorites.
        let recent = update_library(&owner, remote(999), None, false).unwrap();
        assert!(set_category(&owner, &library_id(&recent).unwrap(), Some("x".into())).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    const TINY: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x44\x01\0\x3b";
    fn local(owner: &Owner, bytes: &[u8], n: usize) -> GifItem {
        let sha = hash(bytes);
        let path = owner.path.join("originals").join(format!("{sha}.gif"));
        fs::write(&path, bytes).unwrap();
        let asset = GifAsset {
            url: Some(format!("https://media.giphy.com/{n}.gif")),
            path: Some(path),
            width: 1,
            height: 1,
            size: bytes.len() as u64,
            sha256: Some(sha),
        };
        GifItem {
            id: format!("giphy-{n}"),
            preview: asset.clone(),
            original: asset,
            ..Default::default()
        }
    }

    #[test]
    fn links_from_other_hosts_are_refused_before_any_request() {
        let (owner, root) = scratch_owner();
        let library = Library { owner };
        for bad in [
            "https://evil.example/a.gif",
            "http://media.giphy.com/a.gif",
            "https://media.giphy.com/page",
            "https://media.giphy.com/a.gif?api_key=x",
            "javascript:alert(1)",
        ] {
            let result = executor().block_on(library.add_link(bad, Request::new()));
            assert_eq!(result.err(), Some(Error::InvalidLink), "{bad}");
        }
        assert!(read_snapshot(&library.owner).unwrap().favorites.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_favorite_is_found_by_the_bytes_of_a_file() {
        let (owner, root) = scratch_owner();
        let item = local(&owner, TINY, 1);
        update_library(&owner, item, Some(true), false).unwrap();
        let library = Library { owner: owner.clone() };
        let copy = root.join("received.gif");
        fs::write(&copy, TINY).unwrap();
        let found = executor().block_on(library.favorite_for_file(copy.clone())).unwrap();
        assert_eq!(found.map(|i| i.id), Some("giphy-1".to_string()));
        let mut other = TINY.to_vec();
        other[6] = 2;
        fs::write(&copy, &other).unwrap();
        assert!(executor().block_on(library.favorite_for_file(copy.clone())).unwrap().is_none());
        // Symlinks and missing files are refused rather than followed.
        let link = root.join("link.gif");
        std::os::unix::fs::symlink(&copy, &link).unwrap();
        assert!(executor().block_on(library.favorite_for_file(link)).is_err());
        assert!(executor().block_on(library.favorite_for_file(root.join("none.gif"))).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn files_leave_with_the_last_entry_that_uses_them() {
        let (owner, root) = scratch_owner();
        let kept = local(&owner, TINY, 0);
        let kept_path = kept.original.path.clone().unwrap();
        update_library(&owner, kept, Some(true), false).unwrap();
        // A different entry sharing the same bytes must not lose the file when it ages out.
        let mut twin = local(&owner, TINY, 1);
        twin.id = "giphy-1".into();
        update_library(&owner, twin, None, false).unwrap();
        let mut unique = TINY.to_vec();
        unique[6] = 3;
        let lone = local(&owner, &unique, 2);
        let lone_path = lone.original.path.clone().unwrap();
        update_library(&owner, lone, None, false).unwrap();
        for n in 10..40 {
            update_library(&owner, remote(n), None, false).unwrap();
        }
        assert!(!lone_path.exists(), "unshared file of an aged-out recent is deleted");
        assert!(kept_path.exists(), "bytes still used by a favorite are kept");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_customer_id_is_random_stable_and_not_the_account() {
        let (owner, root) = scratch_owner();
        let first = customer_id(&owner).unwrap();
        assert_eq!(first, customer_id(&owner).unwrap());
        assert_eq!(first.len(), 32);
        assert!(!first.contains("recents"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cached_pages_are_fresh_then_stale_then_gone_and_the_cache_is_bounded() {
        let (owner, root) = scratch_owner();
        let db = open_db(&owner).unwrap();
        let page = Page { items: vec![remote(1)], ..Default::default() };
        let put = |id: &str, expires: i64| {
            db.execute(
                "INSERT OR REPLACE INTO pages VALUES(?,?,?)",
                params![id, serde_json::to_string(&page).unwrap(), expires],
            )
            .unwrap();
        };
        let now = 1_000_000;
        put("fresh", now + 10);
        put("stale", now - 10);
        put("ancient", now - STALE_SECONDS - 10);
        assert!(cache_lookup(&db, "fresh", now).unwrap().unwrap().1);
        let (stale, fresh) = cache_lookup(&db, "stale", now).unwrap().unwrap();
        assert!(!fresh && stale.items.len() == 1, "expired pages remain as a fallback");
        assert!(cache_lookup(&db, "ancient", now).unwrap().is_none());
        assert!(cache_lookup(&db, "missing", now).unwrap().is_none());
        db.execute("UPDATE pages SET body='not json' WHERE id='fresh'", []).unwrap();
        assert!(cache_lookup(&db, "fresh", now).unwrap().is_none(), "corrupt entries are ignored");
        for n in 0..100 {
            put(&format!("p{n}"), now + 100 + n);
        }
        prune_pages(&db, now).unwrap();
        let count: i64 = db.query_row("SELECT COUNT(*) FROM pages", [], |r| r.get(0)).unwrap();
        assert_eq!(count, CACHE_PAGES);
        let ancient: i64 = db
            .query_row("SELECT COUNT(*) FROM pages WHERE id='ancient'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ancient, 0);
        drop(db);
        fs::remove_dir_all(root).unwrap();
    }
}
