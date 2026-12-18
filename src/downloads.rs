//! Account-owned downloads. Each retry owns its own progress and partial file.
use crate::file_share::{Attachment, MAX};
use blake2::{
    Blake2b,
    digest::{Digest, consts::U32},
};
use openssl::{
    hash::{Hasher, MessageDigest},
    symm::{Cipher, Crypter, Mode},
};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, Write},
    os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Running {
        bytes: u64,
        total: Option<u64>,
        reconnecting: bool,
    },
    Ready(PathBuf),
    Failed(&'static str),
    Deferred {
        reason: &'static str,
        total: Option<u64>,
    },
    Cancelled,
}
pub(crate) const DEFAULT_AUTO_MAX: u64 = 15 * 1024 * 1024;
/// The server may not serve a just-uploaded file yet (404), or is overloaded; worth retrying.
const UNAVAILABLE: &str = "Attachment server is not serving the file yet";
const RETRYABLE: [&str; 6] = [
    UNAVAILABLE,
    "HTTPS connection failed",
    "HTTPS download failed",
    "Download interrupted",
    "Download stalled: server timed out",
    "Download server timed out before responding",
];
/// Transient network failures are retried a few times, resuming from scratch each time,
/// so one dropped connection or a slow-to-propagate upload does not leave a sticky failure.
async fn download_retrying(
    client: &reqwest::Client,
    file: &Attachment,
    root: &Path,
    cancel: &AtomicBool,
    state: &Mutex<Status>,
    policy: Policy,
    shared: &Arc<Shared>,
) -> Result<PathBuf, &'static str> {
    let mut attempt = 0;
    loop {
        match download_shared(client, file, root, cancel, state, policy, shared).await {
            Err(reason) if attempt < 3 && RETRYABLE.contains(&reason) => {
                attempt += 1;
                eprintln!("Monogram attachment download retry {attempt}: {reason}");
                *state.lock().unwrap() = Status::Running {
                    bytes: 0,
                    total: file.size,
                    reconnecting: true,
                };
                tokio::time::sleep(Duration::from_secs(attempt * 2)).await;
                checked(cancel)?;
            }
            result => return result,
        }
    }
}
const AUTO_SIZE: &str = "File exceeds the automatic download limit or its size is unknown";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Cache,
    Manual,
    Automatic(u64),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TailState {
    Unknown,
    NotNeeded,
    Pending,
    Fetched,
    Refused,
}
#[derive(Clone, Debug)]
#[allow(dead_code)] // Read by the progressive video viewer.
pub struct Progressive {
    /// The `.part` file being written (plaintext).
    pub part: PathBuf,
    /// Available plaintext `[start, end)`, sorted and merged.
    pub ranges: Vec<(u64, u64)>,
    /// Plaintext size when known.
    pub total: Option<u64>,
    pub tail: TailState,
}
#[derive(Default)]
struct Live {
    view: Option<Progressive>,
    committed: u64,
    tail: Option<(u64, u64)>,
}
impl Live {
    fn refresh(&mut self) {
        let committed = self.committed;
        let tail = self.tail;
        if let Some(view) = self.view.as_mut() {
            view.ranges.clear();
            if committed > 0 {
                view.ranges.push((0, committed));
            }
            if let Some((start, end)) = tail.filter(|(start, end)| start < end) {
                match view.ranges.last_mut() {
                    Some(head) if head.1 >= start => head.1 = head.1.max(end),
                    _ => view.ranges.push((start, end)),
                }
            }
        }
    }
    fn set_tail(&mut self, state: TailState) {
        if let Some(view) = self.view.as_mut() {
            view.tail = state;
        }
    }
}
/// State shared between a running download and the UI for progressive playback.
#[derive(Default)]
struct Shared {
    live: Mutex<Live>,
    want: AtomicBool,
    wake: tokio::sync::Notify,
}
struct Task {
    policy: Policy,
    state: Arc<Mutex<Status>>,
    cancel: Arc<AtomicBool>,
    signal: Option<tokio::sync::oneshot::Sender<()>>,
    shared: Arc<Shared>,
}
impl Drop for Task {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(signal) = self.signal.take() {
            let _ = signal.send(());
        }
    }
}
#[derive(Default)]
pub struct Downloads {
    tasks: HashMap<(String, String), Task>,
    /// No chat is on screen: automatic downloads neither start nor continue.
    paused: bool,
}
// Account removal must fence cache creation/commit; network and hashing stay outside this lock.
pub(crate) static CACHE_IO: Mutex<()> = Mutex::new(());
impl Downloads {
    pub fn token(&self, account: &str, file: &Attachment) -> Option<Arc<AtomicBool>> {
        self.tasks
            .get(&(account.into(), file.key()))
            .map(|task| task.cancel.clone())
    }
    pub fn invalidate(&mut self, account: &str, file: &Attachment) {
        self.tasks.remove(&(account.into(), file.key()));
    }
    /// Whether the download of the file with this `Attachment::key` is running.
    pub fn running(&self, account: &str, key: &str) -> bool {
        self.tasks.get(&(account.into(), key.into())).is_some_and(|task| matches!(*task.state.lock().unwrap(), Status::Running { .. }))
    }
    /// Tests only: records `file` as downloaded to `path`.
    #[cfg(test)]
    pub(crate) fn insert_ready(&mut self, account: &str, file: &Attachment, path: PathBuf) {
        self.tasks.insert(
            (account.into(), file.key()),
            Task {
                policy: Policy::Manual,
                state: Arc::new(Mutex::new(Status::Ready(path))),
                cancel: Arc::new(AtomicBool::new(false)),
                signal: None,
                shared: Arc::new(Shared::default()),
            },
        );
    }
    pub fn status(&self, account: &str, file: &Attachment) -> Option<Status> {
        self.tasks
            .get(&(account.into(), file.key()))
            .and_then(|task| {
                let status = task.state.lock().unwrap().clone();
                if task.policy == Policy::Cache && matches!(status, Status::Failed(_)) {
                    None
                } else {
                    Some(status)
                }
            })
    }
    /// Snapshot for a running download, None otherwise.
    #[allow(dead_code)] // Used by the progressive video viewer.
    pub fn progressive(&self, account: &str, file: &Attachment) -> Option<Progressive> {
        let task = self.tasks.get(&(account.into(), file.key()))?;
        if task.policy == Policy::Cache
            || !matches!(*task.state.lock().unwrap(), Status::Running { .. })
        {
            return None;
        }
        task.shared.live.lock().unwrap().view.clone()
    }
    /// Ask the running download to fetch the tail if its layout needs one. Idempotent.
    #[allow(dead_code)] // Used by the progressive video viewer.
    pub fn want_tail(&self, account: &str, file: &Attachment) {
        if let Some(task) = self.tasks.get(&(account.into(), file.key()))
            && task.policy != Policy::Cache
            && !task.shared.want.swap(true, Ordering::AcqRel)
        {
            task.shared.wake.notify_one();
        }
    }
    pub fn cancel(&mut self, account: &str, file: &Attachment) {
        if let Some(task) = self.tasks.get_mut(&(account.into(), file.key())) {
            task.cancel.store(true, Ordering::Release);
            if let Some(signal) = task.signal.take() {
                let _ = signal.send(());
            }
            *task.state.lock().unwrap() = Status::Cancelled;
        }
    }
    pub fn reset_automatic(&mut self) {
        self.tasks.retain(|_,task| !matches!(task.policy,Policy::Automatic(_)));
    }
    /// Stops the automatic downloads still running. Dropping a task cancels it and forgets its
    /// status, so the chat starts it again (resuming the `.part`) when it is shown. Manual
    /// downloads and finished files stay.
    pub fn cancel_running_automatic(&mut self) {
        self.tasks.retain(|_, task| !(matches!(task.policy, Policy::Automatic(_)) && matches!(*task.state.lock().unwrap(), Status::Running { .. })));
    }
    /// The window left the screen: stop automatic downloads and keep new ones from starting.
    pub fn pause_automatic(&mut self) {
        self.paused = true;
        self.cancel_running_automatic();
    }
    /// A chat is on screen again: automatic downloads may start.
    pub fn resume_automatic(&mut self) {
        self.paused = false;
    }
    pub fn clear(&mut self) {
        self.tasks.clear();
    }
    /// Stops and forgets every download of `account` (a dropped task is cancelled).
    pub fn cancel_account(&mut self, account: &str) {
        self.tasks.retain(|(owner, _), _| owner != account);
    }
    pub fn start(&mut self, account: &str, file: Attachment) -> Result<(), &'static str> {
        self.start_with_policy(account, file, Policy::Manual)
    }
    pub fn restore_cached(&mut self, account: &str, file: Attachment) -> Result<(), &'static str> {
        self.start_with_policy(account, file, Policy::Cache)
    }
    pub fn start_automatic(&mut self, account: &str, file: Attachment, limit:u64) {
        if limit>0 && !self.paused && (file.media_candidate() || file.audio_candidate() || file.player_audio_candidate()) && !file.manual && self.status(account, &file).is_none() {
            let _ = self.start_with_policy(account, file, Policy::Automatic(limit.min(MAX)));
        }
    }
    fn start_with_policy(
        &mut self,
        account: &str,
        file: Attachment,
        policy: Policy,
    ) -> Result<(), &'static str> {
        if account.is_empty() || file.link().is_none() {
            return Err("Invalid attachment");
        }
        let key = (account.to_string(), file.key());
        if policy == Policy::Cache && self.tasks.contains_key(&key) {
            return Ok(());
        }
        if self
            .tasks
            .get(&key)
            .is_some_and(|t| matches!(*t.state.lock().unwrap(), Status::Running { .. }))
        {
            return Ok(());
        }
        if self
            .tasks
            .values()
            .filter(|t| matches!(*t.state.lock().unwrap(), Status::Running { .. }))
            .count()
            >= 4
        {
            return Err("Wait for another download to finish");
        }
        let root = account_root(account)?;
        let state = Arc::new(Mutex::new(Status::Running {
            bytes: 0,
            total: file.size,
            reconnecting: false,
        }));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = tokio::sync::oneshot::channel();
        let shared = Arc::new(Shared::default());
        self.tasks.insert(
            key,
            Task {
                policy,
                state: state.clone(),
                cancel: cancel.clone(),
                signal: Some(tx),
                shared: shared.clone(),
            },
        );
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            let result = match runtime {
                Ok(rt) => rt.block_on(async {
                    tokio::select! {biased; _=rx=>Err("Cancelled"),result=async {
                        if policy == Policy::Cache {
                            let path = root.join(file.key());
                            verify(&path, &file, &cancel)?;
                            Ok(path)
                        } else {
                            let client = client()?;
                            download_retrying(&client, &file, &root, &cancel, &state, policy, &shared).await
                        }
                    }=>result}
                }),
                Err(_) => Err("Download runtime unavailable"),
            };
            *shared.live.lock().unwrap() = Live::default();
            let mut current = state.lock().unwrap();
            if cancel.load(Ordering::Acquire) {
                *current = Status::Cancelled;
            } else {
                *current = match result {
                    Ok(path) => Status::Ready(path),
                    Err(reason @ AUTO_SIZE) => Status::Deferred {
                        reason,
                        total: match *current {
                            Status::Running { total, .. } => total,
                            _ => None,
                        },
                    },
                    Err(reason) => Status::Failed(reason),
                };
            }
        });
        Ok(())
    }
}
pub fn account_root(account: &str) -> Result<PathBuf, &'static str> {
    let root = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|v| PathBuf::from(v).join(".cache")))
        .ok_or("Attachment cache unavailable")?;
    let id: String = openssl::sha::sha256(account.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(root.join("monogram-desktop").join("attachments").join(id))
}
pub fn forget(account: &str) -> Result<(), &'static str> {
    let _guard = CACHE_IO.lock().unwrap();
    let root = account_root(account)?;
    if root.exists() {
        fs::remove_dir_all(root).map_err(|_| "Attachment cache could not be removed")?;
    }
    Ok(())
}
/// A downloaded original (named by `Attachment::key`) or a download's leftover `.part`. Everything
/// else under the account root (queued upload snapshots, pasted images, pending contact pictures,
/// avatars, the sticker upload list) is not downloaded media.
fn is_downloaded_media(name: &str) -> bool {
    let hex = |text: &str, length: usize| text.len() == length && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    hex(name, 64) || name.strip_suffix(".part").is_some_and(|id| hex(id, 32))
}
/// The downloaded media under `root` and the thumbnails made from them: bytes and their paths.
fn downloaded_media_in(root: &Path) -> (u64, Vec<PathBuf>) {
    let mut paths = Vec::new();
    let mut bytes = 0;
    let Ok(entries) = fs::read_dir(root) else { return (0, paths) };
    for entry in entries.flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let Ok(metadata) = fs::symlink_metadata(&path) else { continue };
        let thumbnails = name == "thumbnails" && metadata.is_dir();
        if thumbnails {
            for thumbnail in fs::read_dir(&path).into_iter().flatten().flatten() {
                if let Some(metadata) = fs::symlink_metadata(thumbnail.path()).ok().filter(|m| m.is_file()) {
                    bytes += metadata.len();
                    paths.push(thumbnail.path());
                }
            }
        } else if metadata.is_file() && name.to_str().is_some_and(is_downloaded_media) {
            bytes += metadata.len();
            paths.push(path);
        }
    }
    (bytes, paths)
}
/// How many bytes the downloaded media of `account` take on this device.
pub fn media_usage(account: &str) -> Result<u64, &'static str> {
    Ok(downloaded_media_in(&account_root(account)?).0)
}
/// Deletes the downloaded media of `account` and their thumbnails, nothing else. Stop its downloads
/// first (`Downloads::cancel_account`). Returns the bytes freed.
pub fn forget_media(account: &str) -> Result<u64, &'static str> {
    let _guard = CACHE_IO.lock().unwrap();
    forget_media_in(&account_root(account)?)
}
fn forget_media_in(root: &Path) -> Result<u64, &'static str> {
    let (_, paths) = downloaded_media_in(root);
    let mut freed = 0;
    let mut failed = false;
    for path in paths {
        let length = fs::symlink_metadata(&path).map(|m| m.len()).unwrap_or(0);
        match fs::remove_file(&path) {
            Ok(()) => freed += length,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => failed = true,
        }
    }
    if failed { Err("Some downloaded media could not be deleted") } else { Ok(freed) }
}
fn client() -> Result<reqwest::Client, &'static str> {
    // Attachment URLs come from other people, so they may only reach public addresses. Name lookups
    // are filtered by the resolver, which also pins the connection to the addresses it checked;
    // IP-literal hosts skip the resolver and are checked in `fetch`.
    client_builder().dns_resolver(PublicOnly(guarded())).build().map_err(|_| "HTTPS unavailable")
}
/// False only in tests that talk to a local HTTPS fixture.
fn guarded() -> bool {
    #[cfg(test)]
    if TEST_ROOT.lock().unwrap().is_some() {
        return false;
    }
    true
}
struct PublicOnly(bool);
impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let (host, guarded) = (name.as_str().to_owned(), self.0);
        Box::pin(async move {
            let found: Vec<_> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if guarded && (found.is_empty() || found.iter().any(|a| !crate::link_previews::public_address(a.ip()))) {
                return Err("Download address is not public".into());
            }
            Ok(Box::new(found.into_iter()) as reqwest::dns::Addrs)
        })
    }
}
/// A URL whose host is an IP literal must be a public address (names are checked by `PublicOnly`).
fn public_literal(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else { return false };
    match host.trim_start_matches('[').trim_end_matches(']').parse::<std::net::IpAddr>() {
        Ok(ip) => crate::link_previews::public_address(ip),
        Err(_) => true,
    }
}
pub(crate) fn client_builder() -> reqwest::ClientBuilder {
    let builder = https_client_builder().read_timeout(Duration::from_secs(30));
    #[cfg(test)]
    let builder = match TEST_ROOT.lock().unwrap().as_deref() {
        Some(pem) => builder.no_proxy().add_root_certificate(reqwest::Certificate::from_pem(pem).unwrap()),
        None => builder,
    };
    builder
}
/// Tests only: one more trusted root (PEM) for downloads, for a local HTTPS server.
#[cfg(test)]
pub(crate) static TEST_ROOT: Mutex<Option<Vec<u8>>> = Mutex::new(None);
pub(crate) fn https_client_builder() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .referer(false)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(Duration::from_secs(15))
}
fn transfer_error(error: &reqwest::Error, body: bool) -> &'static str {
    // Match mobile's safe exception categories; private URLs and keys stay out of logs.
    eprintln!(
        "Monogram attachment HTTPS failure: body={body} timeout={} connect={} request={}",
        error.is_timeout(),
        error.is_connect(),
        error.is_request()
    );
    if error.is_timeout() {
        if body {
            "Download stalled: server timed out"
        } else {
            "Download server timed out before responding"
        }
    } else if error.is_connect() {
        "HTTPS connection failed"
    } else if body {
        "Download interrupted"
    } else {
        "HTTPS download failed"
    }
}
struct Partial(PathBuf);
impl Drop for Partial {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
fn checked(cancel: &AtomicBool) -> Result<(), &'static str> {
    if cancel.load(Ordering::Acquire) {
        Err("Cancelled")
    } else {
        Ok(())
    }
}
pub fn verify(path: &Path, file: &Attachment, cancel: &AtomicBool) -> Result<(), &'static str> {
    verified_input(path, file, cancel).map(|_| ())
}
pub struct VerifiedFile(pub(crate) File);
impl VerifiedFile {
    pub fn reopen(&self) -> Result<Self, &'static str> {
        use std::os::fd::AsRawFd;
        File::open(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
            .map(Self)
            .map_err(|_| "Verified artwork is unavailable")
    }
}
pub fn verified_input(
    path: &Path,
    file: &Attachment,
    cancel: &AtomicBool,
) -> Result<VerifiedFile, &'static str> {
    checked(cancel)?;
    let mut input = File::open(path).map_err(|_| "Attachment cache unavailable")?;
    let metadata = input
        .metadata()
        .map_err(|_| "Attachment cache unavailable")?;
    if !metadata.is_file()
        || metadata.len() > MAX
        || file.size.is_some_and(|size| size != metadata.len())
    {
        return Err("Attachment integrity check failed");
    }
    let mut sha = Hasher::new(MessageDigest::sha256()).map_err(|_| "Hash unavailable")?;
    let mut sha3 = Hasher::new(MessageDigest::sha3_256()).map_err(|_| "Hash unavailable")?;
    let mut blake = Blake2b::<U32>::new();
    let mut buffer = [0; 65536];
    loop {
        checked(cancel)?;
        let size = input
            .read(&mut buffer)
            .map_err(|_| "Attachment cache unavailable")?;
        if size == 0 {
            break;
        }
        sha.update(&buffer[..size])
            .map_err(|_| "Hash unavailable")?;
        sha3.update(&buffer[..size])
            .map_err(|_| "Hash unavailable")?;
        blake.update(&buffer[..size]);
    }
    let sha = sha.finish().map_err(|_| "Hash unavailable")?;
    let sha3 = sha3.finish().map_err(|_| "Hash unavailable")?;
    let blake = blake.finalize();
    for (name, expected) in &file.hashes {
        let actual: &[u8] = match name.as_str() {
            "sha-256" => &sha,
            "sha3-256" => &sha3,
            "id-blake2b256" => blake.as_slice(),
            _ => return Err("Unsupported attachment hash"),
        };
        if expected.len() != 32 || !openssl::memcmp::eq(actual, expected) {
            return Err("Attachment integrity check failed");
        }
    }
    checked(cancel)?;
    input.rewind().map_err(|_| "Attachment cache unavailable")?;
    Ok(VerifiedFile(input))
}
/// GET with `Accept-Encoding: identity`, following up to five redirects, each checked by
/// `Link::parse`. While `recoveries` remain, a response stalled for 3 s is retried after
/// `stalled` runs.
async fn fetch(
    client: &reqwest::Client,
    mut url: reqwest::Url,
    range: Option<u64>,
    cancel: &AtomicBool,
    mut recoveries: u32,
    mut stalled: impl FnMut(),
) -> Result<reqwest::Response, &'static str> {
    for _ in 0..=5 {
        checked(cancel)?;
        if guarded() && !public_literal(&url) {
            return Err("Unsafe download address");
        }
        let request = || {
            let request = client
                .get(url.clone())
                .header(reqwest::header::ACCEPT_ENCODING, "identity");
            match range {
                Some(start) => request.header(reqwest::header::RANGE, format!("bytes={start}-")),
                None => request,
            }
            .send()
        };
        let reply = loop {
            if recoveries == 0 {
                break request().await;
            }
            match tokio::time::timeout(Duration::from_secs(3), request()).await {
                Ok(result) => break result,
                Err(_) => {
                    // GET is safe to repeat; dropping the stalled future releases its connection.
                    recoveries -= 1;
                    stalled();
                    checked(cancel)?;
                }
            }
        }
        .map_err(|error| transfer_error(&error, false))?;
        if [301, 302, 303, 307, 308].contains(&reply.status().as_u16()) {
            let target = reply
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|h| h.to_str().ok())
                .ok_or("Invalid download redirect")?;
            let next = url.join(target).map_err(|_| "Invalid download redirect")?;
            url = crate::file_share::Link::parse(next.as_str())
                .ok_or("Unsafe download redirect")?
                .url
                .clone();
        } else {
            return Ok(reply);
        }
    }
    Err("Too many download redirects")
}
/// Streams ciphertext into the `.part`, holding back the last 16 bytes as the GCM tag.
struct Sink {
    output: File,
    cipher: Option<Crypter>,
    held: Vec<u8>,
    /// Network bytes consumed.
    count: u64,
    /// Plaintext bytes written.
    written: u64,
    /// The first plaintext bytes, for the MP4 box walk.
    head: zeroize::Zeroizing<Vec<u8>>,
    max: u64,
}
impl Sink {
    fn feed(&mut self, data: &[u8]) -> Result<(), &'static str> {
        self.count += data.len() as u64;
        if self.count > self.max {
            return Err("Attachment exceeds size limit");
        }
        for chunk in data.chunks(32768) {
            if let Some(cipher) = self.cipher.as_mut() {
                self.held.extend_from_slice(chunk);
                if self.held.len() <= 16 {
                    continue;
                }
                let length = self.held.len() - 16;
                let mut plain = zeroize::Zeroizing::new(vec![0; length + 16]);
                let written = cipher
                    .update(&self.held[..length], &mut plain)
                    .map_err(|_| "File authentication failed")?;
                self.write(&plain[..written])?;
                self.held.drain(..length);
            } else {
                self.write(chunk)?;
            }
        }
        Ok(())
    }
    fn write(&mut self, plain: &[u8]) -> Result<(), &'static str> {
        self.output
            .write_all(plain)
            .map_err(|_| "Attachment cache unavailable")?;
        self.written += plain.len() as u64;
        let room = mp4_tail::WALK_LIMIT.saturating_sub(self.head.len());
        self.head.extend_from_slice(&plain[..plain.len().min(room)]);
        Ok(())
    }
    fn finish(&mut self) -> Result<(), &'static str> {
        if let Some(cipher) = self.cipher.as_mut() {
            if self.held.len() != 16 {
                return Err("File authentication failed");
            }
            cipher
                .set_tag(&self.held)
                .map_err(|_| "File authentication failed")?;
            let mut final_bytes = [0; 16];
            let written = cipher
                .finalize(&mut final_bytes)
                .map_err(|_| "File authentication failed")?;
            self.output
                .write_all(&final_bytes[..written])
                .map_err(|_| "Attachment cache unavailable")?;
            self.written += written as u64;
        }
        Ok(())
    }
}
use crate::mp4_tail;
/// A running tail request. Dropping it aborts the request and forbids further writes.
struct TailTask {
    start: u64,
    handle: tokio::task::JoinHandle<Option<Vec<u8>>>,
    cancel: Arc<AtomicBool>,
    gate: Arc<Mutex<bool>>,
}
impl Drop for TailTask {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.handle.abort();
        *self.gate.lock().unwrap() = false;
    }
}
struct TailRequest {
    client: reqwest::Client,
    link: crate::file_share::Link,
    start: u64,
    /// Expected ciphertext length of the whole file.
    total: u64,
    output: File,
    shared: Arc<Shared>,
    cancel: Arc<AtomicBool>,
    gate: Arc<Mutex<bool>>,
}
/// Fetches `[start, total)` of the ciphertext, writes its plaintext into the `.part` and
/// returns the ciphertext (tag included). None when the server does not honour the range.
async fn fetch_tail(request: TailRequest) -> Option<Vec<u8>> {
    let TailRequest {
        client,
        link,
        start,
        total,
        output,
        shared,
        cancel,
        gate,
    } = request;
    let response = tokio::time::timeout(
        Duration::from_secs(3),
        fetch(&client, link.url.clone(), Some(start), &cancel, 0, || {}),
    )
    .await
    .ok()?
    .ok()?;
    let headers = response.headers();
    let range = format!("bytes {start}-{}/{total}", total - 1);
    let length = total - start;
    if response.status() != reqwest::StatusCode::PARTIAL_CONTENT
        || headers
            .get(reqwest::header::CONTENT_ENCODING)
            .is_some_and(|v| v.as_bytes() != b"identity")
        || headers
            .get(reqwest::header::CONTENT_RANGE)
            .is_none_or(|v| v.as_bytes() != range.as_bytes())
        || headers
            .get(reqwest::header::CONTENT_LENGTH)
            .is_some_and(|v| v.as_bytes() != length.to_string().as_bytes())
        || length > mp4_tail::MAX_TAIL + 16
    {
        eprintln!("Monogram attachment tail request refused");
        return None;
    }
    let mut response = response;
    let mut body = Vec::with_capacity(length as usize);
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len() as u64 + chunk.len() as u64 > length {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    if body.len() as u64 != length {
        return None;
    }
    let overhead = if link.encrypted() { 16 } else { 0 };
    if body.len() < overhead {
        return None;
    }
    let plain = if link.encrypted() {
        let ciphertext = body[..body.len() - 16].to_vec();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            crate::gcm_offset::decrypt_at(&link.key, &link.iv, start, &ciphertext, &cancel)
        })
        .await
        .ok()?
        .ok()?
    } else {
        body.clone()
    };
    let plain = zeroize::Zeroizing::new(plain);
    let allowed = gate.lock().unwrap();
    if !*allowed || cancel.load(Ordering::Acquire) {
        return None;
    }
    output.write_all_at(&plain, start).ok()?;
    let mut live = shared.live.lock().unwrap();
    live.tail = Some((start, total - overhead as u64));
    live.set_tail(TailState::Fetched);
    live.refresh();
    Some(body)
}
#[cfg(test)]
async fn download(
    client: &reqwest::Client,
    file: &Attachment,
    root: &Path,
    cancel: &AtomicBool,
    state: &Mutex<Status>,
    policy: Policy,
) -> Result<PathBuf, &'static str> {
    download_shared(client, file, root, cancel, state, policy, &Arc::default()).await
}
async fn download_shared(
    client: &reqwest::Client,
    file: &Attachment,
    root: &Path,
    cancel: &AtomicBool,
    state: &Mutex<Status>,
    policy: Policy,
    shared: &Arc<Shared>,
) -> Result<PathBuf, &'static str> {
    checked(cancel)?;
    if file.size.is_some_and(|size| size > MAX) {
        return Err("Attachment exceeds size limit");
    }
    let destination = root.join(file.key());
    if destination.exists() && verify(&destination, file, cancel).is_ok() {
        return Ok(destination);
    }
    let link = file.link().ok_or("Invalid attachment")?;
    let mut response = fetch(client, link.url.clone(), None, cancel, 2, || {
        *state.lock().unwrap() = Status::Running {
            bytes: 0,
            total: file.size,
            reconnecting: true,
        };
        eprintln!("Monogram attachment response stalled; reconnecting");
    })
    .await?;
    if response.status() != reqwest::StatusCode::OK {
        let code = response.status().as_u16();
        return Err(if [404, 408, 425, 429].contains(&code) || code >= 500 {
            UNAVAILABLE
        } else {
            "Attachment server refused download"
        });
    }
    if response
        .headers()
        .get(reqwest::header::CONTENT_ENCODING)
        .is_some_and(|v| v.as_bytes() != b"identity")
    {
        return Err("Unsupported download encoding");
    }
    let expected = response
        .headers()
        .get(reqwest::header::CONTENT_LENGTH)
        .map(|v| {
            v.to_str()
                .ok()
                .filter(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or("Invalid download size")
        })
        .transpose()?;
    let overhead = if link.encrypted() { 16 } else { 0 };
    if expected.is_some_and(|size| size > MAX + overhead || size < overhead) {
        return Err("Invalid download size");
    }
    let total = expected.map(|size| size - overhead).or(file.size);
    *state.lock().unwrap() = Status::Running {
        bytes: 0,
        total,
        reconnecting: false,
    };
    let limit = if let Policy::Automatic(limit)=policy {
        if total.is_none_or(|total|total>limit) || file.size.is_some_and(|size|size>limit) {
            return Err(AUTO_SIZE);
        }
        limit
    }else{MAX};
    if let (Some(expected), Some(size)) = (expected, file.size)
        && expected - overhead != size
    {
        return Err("Download size mismatch");
    }
    let partial = Partial(root.join(format!("{}.part", crate::model::new_id())));
    let output = {
        let _guard = CACHE_IO.lock().unwrap();
        checked(cancel)?;
        fs::create_dir_all(root).map_err(|_| "Attachment cache unavailable")?;
        fs::set_permissions(root, fs::Permissions::from_mode(0o700))
            .map_err(|_| "Attachment cache unavailable")?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial.0)
            .map_err(|_| "Attachment cache unavailable")?
    };
    let cipher = if link.encrypted() {
        Some(
            Crypter::new(
                Cipher::aes_256_gcm(),
                Mode::Decrypt,
                &link.key,
                Some(&link.iv),
            )
            .map_err(|_| "File decryption unavailable")?,
        )
    } else {
        None
    };
    *shared.live.lock().unwrap() = Live {
        view: Some(Progressive {
            part: partial.0.clone(),
            ranges: Vec::new(),
            total,
            tail: TailState::Unknown,
        }),
        ..Live::default()
    };
    let publish = |sink: &Sink| {
        let mut live = shared.live.lock().unwrap();
        live.committed = sink.written;
        live.refresh();
    };
    let set_tail = |state: TailState| shared.live.lock().unwrap().set_tail(state);
    let mut sink = Sink {
        output,
        cipher,
        held: Vec::new(),
        count: 0,
        written: 0,
        head: zeroize::Zeroizing::new(Vec::new()),
        max: limit + overhead,
    };
    enum Event<C> {
        Chunk(Option<C>),
        Tail(Option<Vec<u8>>),
        Want,
    }
    let mut tail = TailState::Unknown;
    let mut task: Option<TailTask> = None;
    let mut fetched: Option<(u64, Vec<u8>)> = None;
    let mut stitch = false;
    let mut last = Instant::now();
    loop {
        checked(cancel)?;
        if tail == TailState::Unknown
            && shared.want.load(Ordering::Acquire)
            && !sink.head.is_empty()
        {
            tail = match total.filter(|_| policy != Policy::Cache) {
                None => TailState::NotNeeded,
                Some(total) => match mp4_tail::layout(&sink.head, total) {
                    mp4_tail::Layout::NeedMore => TailState::Unknown,
                    mp4_tail::Layout::Tail(start)
                        if start > sink.count
                            && start < total
                            && total + overhead - start <= mp4_tail::MAX_TAIL + 16 =>
                    {
                        match sink.output.try_clone() {
                            Ok(output) => {
                                let cancel = Arc::new(AtomicBool::new(false));
                                let gate = Arc::new(Mutex::new(true));
                                let handle = tokio::spawn(fetch_tail(TailRequest {
                                    client: client.clone(),
                                    link: link.clone(),
                                    start,
                                    total: total + overhead,
                                    output,
                                    shared: shared.clone(),
                                    cancel: cancel.clone(),
                                    gate: gate.clone(),
                                }));
                                task = Some(TailTask {
                                    start,
                                    handle,
                                    cancel,
                                    gate,
                                });
                                TailState::Pending
                            }
                            Err(_) => TailState::NotNeeded,
                        }
                    }
                    _ => TailState::NotNeeded,
                },
            };
            if tail != TailState::Unknown {
                set_tail(tail);
            }
        }
        let waiting = tail == TailState::Unknown && !shared.want.load(Ordering::Acquire);
        let event = tokio::select! {
            biased;
            result = async { (&mut task.as_mut().unwrap().handle).await }, if task.is_some() => {
                Event::Tail(result.ok().flatten())
            }
            _ = shared.wake.notified(), if waiting => Event::Want,
            chunk = response.chunk() => Event::Chunk(chunk.map_err(|error| transfer_error(&error, true))?),
        };
        match event {
            Event::Want => continue,
            Event::Tail(result) => {
                let start = task.take().map(|task| task.start).unwrap_or_default();
                match result {
                    Some(ciphertext) => {
                        tail = TailState::Fetched;
                        fetched = Some((start, ciphertext));
                    }
                    None => {
                        tail = TailState::Refused;
                        set_tail(tail);
                    }
                }
            }
            Event::Chunk(None) => break,
            Event::Chunk(Some(chunk)) => {
                checked(cancel)?;
                let mut data = &chunk[..];
                if let Some((start, _)) = &fetched {
                    let room = start.saturating_sub(sink.count);
                    if data.len() as u64 >= room {
                        data = &data[..room as usize];
                        stitch = true;
                    }
                } else if task
                    .as_ref()
                    .is_some_and(|task| sink.count + data.len() as u64 >= task.start)
                {
                    // The sequential download caught up first; the tail is no longer useful.
                    drop(task.take());
                    tail = TailState::NotNeeded;
                    let mut live = shared.live.lock().unwrap();
                    live.tail = None;
                    live.set_tail(tail);
                }
                sink.feed(data)?;
                if stitch {
                    break;
                }
                if last.elapsed() > Duration::from_millis(80) {
                    *state.lock().unwrap() = Status::Running {
                        bytes: sink.count.saturating_sub(overhead),
                        total,
                        reconnecting: false,
                    };
                    publish(&sink);
                    last = Instant::now();
                }
            }
        }
    }
    drop(task);
    drop(response);
    if stitch && let Some((_, ciphertext)) = fetched.take() {
        // The stored tail goes through the same decryptor, so the GCM tag covers it.
        sink.feed(&ciphertext)?;
    }
    checked(cancel)?;
    if expected.is_some_and(|size| size != sink.count) {
        return Err("Download size mismatch");
    }
    sink.finish()?;
    sink.output
        .sync_all()
        .map_err(|_| "Attachment cache unavailable")?;
    publish(&sink);
    drop(sink);
    verify(&partial.0, file, cancel)?;
    {
        let _guard = CACHE_IO.lock().unwrap();
        checked(cancel)?;
        fs::rename(&partial.0, &destination).map_err(|_| "Cannot commit attachment")?;
    }
    Ok(destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn download_addresses_must_be_public() {
        let url = |u: &str| reqwest::Url::parse(u).unwrap();
        for bad in ["https://127.0.0.1/a", "https://10.1.2.3/a", "https://192.168.0.5/a", "https://169.254.169.254/a",
            "https://2130706433/a", "https://0x7f.1/a", "https://[::1]/a", "https://[fd00::1]/a", "https://[::ffff:127.0.0.1]/a"] {
            assert!(!public_literal(&url(bad)), "{bad}");
        }
        for good in ["https://example.org/a", "https://93.184.216.34/a", "https://[2606:2800:220:1::1]/a"] {
            assert!(public_literal(&url(good)), "{good}");
        }
    }
    #[test]
    fn the_download_resolver_refuses_names_that_reach_the_local_network() {
        use reqwest::dns::Resolve;
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let ask = |host: &str, guarded| rt.block_on(PublicOnly(guarded).resolve(host.parse().unwrap()));
        assert!(ask("localhost", true).is_err());
        assert!(ask("localhost", false).is_ok());
    }

    #[test]
    fn forget_media_deletes_downloads_and_thumbnails_only() {
        let root = std::env::temp_dir().join(format!("forget-media-{}", crate::model::new_id()));
        let key = "a".repeat(64);
        let part = format!("{}.part", crate::model::new_id());
        for (path, bytes) in [
            (key.clone(), 10),
            (part.clone(), 5),
            (format!("thumbnails/{key}-512.preview"), 3),
            ("uploads/0123.input".into(), 7),
            ("clipboard/x/pasted.png".into(), 7),
            ("avatars/b.avatar".into(), 7),
            ("contact-pending-1.png".into(), 7),
            ("sticker-uploads.json".into(), 7),
            ("A".repeat(64), 7),
            (format!("{key}.json"), 7),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![0; bytes]).unwrap();
        }
        // A directory named like a download is not one.
        fs::create_dir_all(root.join("b".repeat(64))).unwrap();
        std::os::unix::fs::symlink(root.join("uploads/0123.input"), root.join("c".repeat(64))).unwrap();
        assert_eq!(downloaded_media_in(&root).0, 18);
        assert_eq!(forget_media_in(&root), Ok(18));
        for gone in [key.clone(), part, format!("thumbnails/{key}-512.preview")] {
            assert!(!root.join(gone).exists());
        }
        for kept in ["uploads/0123.input", "clipboard/x/pasted.png", "avatars/b.avatar", "contact-pending-1.png", "sticker-uploads.json", &"A".repeat(64), &format!("{key}.json"), &"b".repeat(64)] {
            assert!(root.join(kept).exists(), "{kept} is kept");
        }
        assert!(fs::symlink_metadata(root.join("c".repeat(64))).is_ok(), "a symlink is left alone");
        assert_eq!(forget_media_in(&root.join("missing")), Ok(0));
        fs::remove_dir_all(root).unwrap();
    }
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use openssl::{
        asn1::Asn1Time,
        bn::BigNum,
        pkey::PKey,
        rsa::Rsa,
        ssl::{SslAcceptor, SslMethod},
        x509::{
            X509, X509NameBuilder,
            extension::{BasicConstraints, SubjectAlternativeName},
        },
    };
    use std::{net::TcpListener, thread};
    struct Server {
        url: String,
        cert: Vec<u8>,
        stop: Arc<AtomicBool>,
        requests: Arc<Mutex<Vec<String>>>,
        thread: Option<thread::JoinHandle<()>>,
    }
    impl Server {
        fn new(bytes: Vec<u8>) -> Self {
            let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
            let mut name = X509NameBuilder::new().unwrap();
            name.append_entry_by_text("CN", "localhost").unwrap();
            let name = name.build();
            let mut cert = X509::builder().unwrap();
            cert.set_version(2).unwrap();
            let serial = BigNum::from_u32(1).unwrap().to_asn1_integer().unwrap();
            cert.set_serial_number(&serial).unwrap();
            cert.set_subject_name(&name).unwrap();
            cert.set_issuer_name(&name).unwrap();
            cert.set_pubkey(&key).unwrap();
            cert.set_not_before(&Asn1Time::days_from_now(0).unwrap())
                .unwrap();
            cert.set_not_after(&Asn1Time::days_from_now(1).unwrap())
                .unwrap();
            cert.append_extension(BasicConstraints::new().critical().ca().build().unwrap())
                .unwrap();
            let san = SubjectAlternativeName::new()
                .dns("localhost")
                .ip("127.0.0.1")
                .build(&cert.x509v3_context(None, None))
                .unwrap();
            cert.append_extension(san).unwrap();
            cert.sign(&key, MessageDigest::sha256()).unwrap();
            let cert = cert.build();
            let mut acceptor = SslAcceptor::mozilla_intermediate(SslMethod::tls()).unwrap();
            acceptor.set_certificate(&cert).unwrap();
            acceptor.set_private_key(&key).unwrap();
            let acceptor = acceptor.build();
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!(
                "https://localhost:{}",
                listener.local_addr().unwrap().port()
            );
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = stop.clone();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let seen = requests.clone();
            let base = url.clone();
            let thread = thread::spawn(move || {
                let mut workers = Vec::new();
                while !stopped.load(Ordering::Acquire) {
                    let socket = match listener.accept() {
                        Ok((s, _)) => s,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                            continue;
                        }
                        Err(e) => panic!("{e}"),
                    };
                    socket
                        .set_read_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    socket
                        .set_write_timeout(Some(Duration::from_secs(3)))
                        .unwrap();
                    let acceptor = acceptor.clone();
                    let bytes = bytes.clone();
                    let seen = seen.clone();
                    let stopped = stopped.clone();
                    let base = base.clone();
                    workers.push(thread::spawn(move||{
                        let Ok(mut socket)=acceptor.accept(socket)else{return;};let mut header=Vec::new();let mut byte=[0];
                        while header.len()<16384 && !header.ends_with(b"\r\n\r\n"){if socket.read(&mut byte).ok()!=Some(1){return;}header.push(byte[0]);}
                        let header=String::from_utf8(header).unwrap();assert!(!header.contains('#'));assert!(!header.contains("aesgcm"));
                        let path=header.split_whitespace().nth(1).unwrap().to_string();let attempt={let mut requests=seen.lock().unwrap();requests.push(path.clone());requests.iter().filter(|seen|**seen==path).count()};
                        if path=="/redirect"||path=="/downgrade" {let location=if path=="/redirect"{format!("{base}/file")}else{base.replace("https:","http:")+"/file"};let _=write!(socket,"HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");return;}
                        if path=="/late"&&attempt<=1||path=="/gone"||path=="/forbidden"{let status=if path=="/forbidden"{"403 Forbidden"}else{"404 Not Found"};let _=write!(socket,"HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");return;}
                        if path=="/headers-slow" || path=="/recover" && attempt<=2 {while !stopped.load(Ordering::Acquire){thread::sleep(Duration::from_millis(5));}return;}
                        let range=header.to_ascii_lowercase().lines().find_map(|line|line.strip_prefix("range: bytes=").map(|v|v.trim().to_string()));
                        if let Some(range)=range {
                            seen.lock().unwrap().push(format!("{path} bytes={range}"));
                            let start:usize=range.trim_end_matches('-').parse().unwrap();let total=bytes.len();
                            let (status,content_range)=match path.as_str(){
                                "/movie-200"=>("200 OK".to_string(),None),
                                "/movie-start"=>("206 Partial Content".into(),Some(format!("bytes {}-{}/{total}",start+1,total-1))),
                                "/movie-total"=>("206 Partial Content".into(),Some(format!("bytes {start}-{}/{}",total-1,total+1))),
                                "/movie-star"=>("206 Partial Content".into(),Some(format!("bytes {start}-{}/*",total-1))),
                                _=>("206 Partial Content".into(),Some(format!("bytes {start}-{}/{total}",total-1))),
                            };
                            let mut body=if content_range.is_some(){bytes[start..].to_vec()}else{bytes.clone()};
                            if path=="/movie-tamper"{body[10]^=1;}
                            let content_range=content_range.map(|v|format!("Content-Range: {v}\r\n")).unwrap_or_default();
                            let _=write!(socket,"HTTP/1.1 {status}\r\nContent-Length: {}\r\n{content_range}Connection: close\r\n\r\n",body.len());
                            let _=socket.write_all(&body);return;
                        }
                        if path.starts_with("/movie")||path=="/faststart"{
                            let _=write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",bytes.len());
                            for part in bytes.chunks(8192){if socket.write_all(part).is_err(){break;}thread::sleep(Duration::from_millis(10));}
                            return;
                        }
                        let mut body=bytes;if path=="/bad"{if let Some(b)=body.last_mut(){*b^=1;}}
                        let length=if path=="/huge"{MAX+17}else{body.len() as u64+if path=="/short"{1}else{0}};
                        let encoding=if path=="/encoding"{"Content-Encoding: gzip\r\n"}else{""};
                        let _=write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n{encoding}Connection: close\r\n\r\n");
                        if path=="/slow"{let _=socket.write_all(&body[..1]);while !stopped.load(Ordering::Acquire){thread::sleep(Duration::from_millis(5));}}
                        else {for part in body.chunks(7){if socket.write_all(part).is_err(){break;}}}
                    }));
                }
                for worker in workers {
                    worker.join().unwrap();
                }
            });
            Self {
                url,
                cert: cert.to_pem().unwrap(),
                stop,
                requests,
                thread: Some(thread),
            }
        }
        fn client(&self) -> reqwest::Client {
            client_builder()
                .no_proxy()
                .add_root_certificate(reqwest::Certificate::from_pem(&self.cert).unwrap())
                .build()
                .unwrap()
        }
    }
    impl Drop for Server {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.thread.take().unwrap().join().unwrap();
        }
    }
    #[test]
    fn ordinary_documents_never_start_automatically() {
        let mut downloads=Downloads::default();
        let mut file=Attachment::bare("https://fixture.invalid/document.zip").unwrap();
        file.name="document.zip".into();file.mime="application/zip".into();file.manual=false;
        downloads.start_automatic("owner@fixture.invalid",file.clone(),DEFAULT_AUTO_MAX);
        assert!(downloads.status("owner@fixture.invalid",&file).is_none());
        assert!(downloads.tasks.is_empty());
    }
    #[test]
    fn automatic_media_obey_the_configured_limit() {
        let server=Server::new(b"a small document".to_vec());let client=server.client();
        let mut file=Attachment::bare(&format!("{}/file",server.url)).unwrap();file.name="photo.png".into();file.mime="image/png".into();file.manual=false;
        let root=std::env::temp_dir().join(crate::model::new_id());
        let state=Mutex::new(Status::Running{bytes:0,total:None,reconnecting:false});
        let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        assert_eq!(DEFAULT_AUTO_MAX,15*1024*1024);
        let path=rt.block_on(download(&client,&file,&root,&AtomicBool::new(false),&state,Policy::Automatic(16))).unwrap();
        assert_eq!(fs::read(&path).unwrap(),b"a small document");fs::remove_file(&path).unwrap();
        assert_eq!(rt.block_on(download(&client,&file,&root,&AtomicBool::new(false),&state,Policy::Automatic(15))),Err(AUTO_SIZE));
        assert!(!path.exists(),"over-limit documents are not committed");
        let _=fs::remove_dir_all(root);
    }

    #[test]
    fn stalled_headers_report_timeout_without_committing_a_file() {
        let server = Server::new(b"untrusted".to_vec());
        let client = client_builder()
            .no_proxy()
            .add_root_certificate(reqwest::Certificate::from_pem(&server.cert).unwrap())
            .read_timeout(Duration::from_millis(200))
            .build()
            .unwrap();
        let file = Attachment::bare(&format!("{}/headers-slow", server.url)).unwrap();
        let root = std::env::temp_dir().join(crate::model::new_id());
        let progress = Mutex::new(Status::Running {
            bytes: 0,
            total: None,
            reconnecting: false,
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert_eq!(
            runtime.block_on(download(
                &client,
                &file,
                &root,
                &AtomicBool::new(false),
                &progress,
                Policy::Manual
            )),
            Err("Download server timed out before responding")
        );
        assert!(
            !root.exists(),
            "a request with no headers must not commit media"
        );
    }

    fn retry_fixture(route: &str, body: &[u8]) -> (Server, Result<PathBuf, &'static str>) {
        let server = Server::new(body.to_vec());
        let client = server.client();
        let file = Attachment::bare(&format!("{}{route}", server.url)).unwrap();
        let root = std::env::temp_dir().join(crate::model::new_id());
        let state = Mutex::new(Status::Running { bytes: 0, total: None, reconnecting: false });
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let result = rt.block_on(download_retrying(&client, &file, &root, &AtomicBool::new(false), &state, Policy::Manual, &Arc::default()));
        let _ = fs::remove_dir_all(root);
        (server, result)
    }
    fn hits(server: &Server, route: &str) -> usize {
        server.requests.lock().unwrap().iter().filter(|p| p.as_str() == route).count()
    }
    #[test]
    fn a_file_the_server_does_not_serve_yet_is_retried_until_it_appears() {
        let (server, result) = retry_fixture("/late", b"just uploaded");
        assert!(result.is_ok());
        assert_eq!(hits(&server, "/late"), 2);
    }
    #[test]
    fn a_file_that_never_appears_gives_up_after_three_retries() {
        let (server, result) = retry_fixture("/gone", b"x");
        assert_eq!(result, Err(UNAVAILABLE));
        assert_eq!(hits(&server, "/gone"), 4);
    }
    #[test]
    fn a_refused_download_is_not_retried() {
        let (server, result) = retry_fixture("/forbidden", b"x");
        assert_eq!(result, Err("Attachment server refused download"));
        assert_eq!(hits(&server, "/forbidden"), 1);
    }

    #[test]
    fn first_start_recovers_two_stalled_gets_without_manual_restart() {
        let server = Server::new(b"authenticated after reconnect".to_vec());
        let client = server.client();
        let mut file = Attachment::bare(&format!("{}/recover", server.url)).unwrap();
        file.hashes.insert(
            "sha-256".into(),
            openssl::sha::sha256(b"authenticated after reconnect").to_vec(),
        );
        let root = std::env::temp_dir().join(crate::model::new_id());
        let progress = Mutex::new(Status::Running {
            bytes: 0,
            total: None,
            reconnecting: false,
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let started = Instant::now();
        let path = rt
            .block_on(download(
                &client,
                &file,
                &root,
                &AtomicBool::new(false),
                &progress,
                Policy::Manual,
            ))
            .unwrap();
        assert_eq!(fs::read(path).unwrap(), b"authenticated after reconnect");
        assert!(started.elapsed() < Duration::from_secs(9));
        assert_eq!(
            server
                .requests
                .lock()
                .unwrap()
                .iter()
                .filter(|path| path.as_str() == "/recover")
                .count(),
            3
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn mobile_stream_cipher_and_hashes_commit_only_verified_https_bytes() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../tests/mobile-reference/file-cipher-vectors.json"
        ))
        .unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for value in cases {
            let bytes = |key: &str| STANDARD.decode(value[key].as_str().unwrap()).unwrap();
            let plain = bytes("plain");
            let encrypted = bytes("ciphertext");
            let mut material = bytes("iv");
            material.extend(bytes("key"));
            let secret: String = material.iter().map(|b| format!("{b:02x}")).collect();
            let server = Server::new(encrypted);
            let client = server.client();
            let mut file = Attachment::bare(&format!(
                "aesgcm{}#{}",
                &format!("{}/file", server.url)[5..],
                secret
            ))
            .unwrap();
            file.size = Some(plain.len() as u64);
            file.hashes = value["hashes"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), STANDARD.decode(v.as_str().unwrap()).unwrap()))
                .collect();
            let root = std::env::temp_dir().join(crate::model::new_id());
            let cancel = AtomicBool::new(false);
            let progress = Mutex::new(Status::Running {
                bytes: 0,
                total: None,
                reconnecting: false,
            });
            let path = rt
                .block_on(download(
                    &client,
                    &file,
                    &root,
                    &cancel,
                    &progress,
                    Policy::Manual,
                ))
                .unwrap();
            assert_eq!(fs::read(&path).unwrap(), plain);
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let requests = server.requests.lock().unwrap().len();
            rt.block_on(download(
                &client,
                &file,
                &root,
                &cancel,
                &progress,
                Policy::Manual,
            ))
            .unwrap();
            assert_eq!(server.requests.lock().unwrap().len(), requests);
            fs::write(&path, b"corrupted cache").unwrap();
            rt.block_on(download(
                &client,
                &file,
                &root,
                &cancel,
                &progress,
                Policy::Manual,
            ))
            .unwrap();
            assert_eq!(fs::read(&path).unwrap(), plain);
            for route in [
                "bad",
                "short",
                "huge",
                "encoding",
                "downgrade",
                "hash",
                "size",
            ] {
                let mut wrong = file.clone();
                if route == "hash" {
                    wrong.hashes.insert("sha-256".into(), vec![255; 32]);
                }
                if route == "size" {
                    wrong.size = Some(plain.len() as u64 + 1);
                }
                wrong.wire_url = wrong
                    .wire_url
                    .replace("/file?", "/unused?")
                    .replace("/file#", &format!("/{route}#"));
                let result = rt.block_on(download(
                    &client,
                    &wrong,
                    &root,
                    &cancel,
                    &progress,
                    Policy::Manual,
                ));
                assert!(result.is_err(), "route {route}");
                assert!(!root.join(wrong.key()).exists());
                assert!(
                    fs::read_dir(&root).unwrap().all(|e| !e
                        .unwrap()
                        .path()
                        .extension()
                        .is_some_and(|s| s == "part"))
                );
            }
            let mut redirect = file.clone();
            redirect.wire_url = redirect.wire_url.replace("/file#", "/redirect#");
            let result = rt
                .block_on(download(
                    &client,
                    &redirect,
                    &root,
                    &cancel,
                    &progress,
                    Policy::Manual,
                ))
                .unwrap();
            assert_eq!(fs::read(result).unwrap(), plain);
            let mut slow = file.clone();
            slow.wire_url = slow.wire_url.replace("/file#", "/slow#");
            let timeout = rt.block_on(async {
                tokio::time::timeout(
                    Duration::from_millis(100),
                    download(&client, &slow, &root, &cancel, &progress, Policy::Manual),
                )
                .await
            });
            assert!(timeout.is_err());
            assert!(!root.join(slow.key()).exists());
            assert!(
                fs::read_dir(&root).unwrap().all(|e| !e
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|s| s == "part"))
            );
            let mut untrusted = file.clone();
            untrusted.wire_url = untrusted.wire_url.replace("/file#", "/untrusted#");
            assert!(
                rt.block_on(download(
                    &super::client().unwrap(),
                    &untrusted,
                    &root,
                    &cancel,
                    &progress,
                    Policy::Manual,
                ))
                .is_err()
            );
            fs::remove_dir_all(root).unwrap();
        }
    }

    fn mp4_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((8 + body.len()) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }
    fn media(size: usize) -> Vec<u8> {
        (0..size).map(|i| (i * 31 % 251) as u8).collect()
    }
    /// ftyp, a large mdat, then a small moov: returns the file and the tail offset.
    fn moov_at_end() -> (Vec<u8>, u64) {
        let mut out = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
        out.extend(mp4_box(b"mdat", &media(400 * 1024)));
        let start = out.len() as u64;
        out.extend(mp4_box(b"moov", &[7; 3000]));
        (out, start)
    }
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
    /// Serves `plain` (encrypted with an IV of `iv` bytes when given) at `route`.
    fn progressive_fixture(plain: &[u8], iv: Option<usize>, route: &str) -> (Server, Attachment) {
        let (served, wire) = match iv {
            None => (plain.to_vec(), None),
            Some(length) => {
                let iv: Vec<u8> = (0..length as u8).map(|b| b ^ 0x5a).collect();
                let key = [9u8; 32];
                let mut tag = [0; 16];
                let mut out = openssl::symm::encrypt_aead(
                    Cipher::aes_256_gcm(),
                    &key,
                    Some(&iv),
                    &[],
                    plain,
                    &mut tag,
                )
                .unwrap();
                out.extend_from_slice(&tag);
                (out, Some([iv, key.to_vec()].concat()))
            }
        };
        let server = Server::new(served);
        let url = format!("{}{route}", server.url);
        let mut file = match wire {
            None => Attachment::bare(&url).unwrap(),
            Some(secret) => {
                Attachment::bare(&format!("aesgcm{}#{}", &url[5..], hex(&secret))).unwrap()
            }
        };
        file.size = Some(plain.len() as u64);
        file.hashes
            .insert("sha-256".into(), openssl::sha::sha256(plain).to_vec());
        (server, file)
    }
    struct Run {
        result: Result<PathBuf, &'static str>,
        samples: Vec<Progressive>,
        last: Progressive,
        root: PathBuf,
    }
    fn progressive_run(server: &Server, file: &Attachment, want: bool) -> Run {
        let client = server.client();
        let root = std::env::temp_dir().join(crate::model::new_id());
        let state = Mutex::new(Status::Running {
            bytes: 0,
            total: None,
            reconnecting: false,
        });
        let shared = Arc::new(Shared::default());
        shared.want.store(want, Ordering::Release);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut samples = Vec::new();
        let cancel = AtomicBool::new(false);
        let result = rt.block_on(async {
            let download = download_shared(
                &client,
                file,
                &root,
                &cancel,
                &state,
                Policy::Manual,
                &shared,
            );
            tokio::pin!(download);
            loop {
                tokio::select! {
                    result = &mut download => break result,
                    _ = tokio::time::sleep(Duration::from_millis(5)) => {
                        if let Some(view) = shared.live.lock().unwrap().view.clone() {
                            samples.push(view);
                        }
                    }
                }
            }
        });
        let last = shared.live.lock().unwrap().view.clone().unwrap();
        Run {
            result,
            samples,
            last,
            root,
        }
    }
    fn no_part_left(root: &Path) -> bool {
        fs::read_dir(root).map_or(true, |entries| {
            entries
                .into_iter()
                .all(|e| !e.unwrap().path().extension().is_some_and(|s| s == "part"))
        })
    }
    fn range_requests(server: &Server) -> Vec<String> {
        server
            .requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.contains(" bytes="))
            .cloned()
            .collect()
    }
    #[test]
    fn progressive_faststart_ranges_grow_and_need_no_tail() {
        let mut plain = mp4_box(b"ftyp", b"isom\0\0\0\0isom");
        plain.extend(mp4_box(b"moov", &[7; 3000]));
        plain.extend(mp4_box(b"mdat", &media(200 * 1024)));
        let total = plain.len() as u64;
        let (server, file) = progressive_fixture(&plain, Some(12), "/faststart");
        let run = progressive_run(&server, &file, true);
        assert_eq!(fs::read(run.result.unwrap()).unwrap(), plain);
        assert_eq!(run.last.tail, TailState::NotNeeded);
        assert_eq!(run.last.ranges, vec![(0, total)]);
        assert_eq!(run.last.total, Some(total));
        assert!(range_requests(&server).is_empty());
        let mut previous = 0;
        for sample in &run.samples {
            assert!(sample.ranges.len() <= 1);
            if let Some(&(start, end)) = sample.ranges.first() {
                assert_eq!(start, 0);
                assert!(end >= previous && end <= total);
                previous = end;
            }
        }
        assert!(
            run.samples
                .iter()
                .any(|s| s.ranges.first().is_some_and(|r| r.1 > 0 && r.1 < total)),
            "partial ranges are reported while the download runs"
        );
        fs::remove_dir_all(run.root).unwrap();
    }
    #[test]
    fn progressive_moov_at_end_fetches_and_stitches_the_tail() {
        let (plain, start) = moov_at_end();
        let total = plain.len() as u64;
        for iv in [None, Some(12), Some(16)] {
            let (server, file) = progressive_fixture(&plain, iv, "/movie");
            let run = progressive_run(&server, &file, true);
            let path = run.result.unwrap_or_else(|e| panic!("{iv:?}: {e}"));
            assert_eq!(fs::read(&path).unwrap(), plain, "{iv:?}");
            assert_eq!(
                range_requests(&server),
                vec![format!("/movie bytes={start}-")],
                "{iv:?}"
            );
            assert_eq!(run.last.tail, TailState::Fetched);
            assert_eq!(run.last.ranges, vec![(0, total)]);
            assert!(
                run.samples.iter().any(|s| s.ranges.len() == 2
                    && s.ranges[1] == (start, total)
                    && s.ranges[0].1 < start),
                "{iv:?}: the tail is available before the head reaches it"
            );
            assert!(no_part_left(&run.root));
            fs::remove_dir_all(run.root).unwrap();
        }
    }
    #[test]
    fn progressive_refused_tail_responses_keep_the_download() {
        let (plain, start) = moov_at_end();
        for route in ["/movie-200", "/movie-start", "/movie-total", "/movie-star"] {
            let (server, file) = progressive_fixture(&plain, Some(12), route);
            let run = progressive_run(&server, &file, true);
            let path = run.result.unwrap_or_else(|e| panic!("{route}: {e}"));
            assert_eq!(fs::read(&path).unwrap(), plain, "{route}");
            assert_eq!(run.last.tail, TailState::Refused, "{route}");
            assert_eq!(
                range_requests(&server),
                vec![format!("{route} bytes={start}-")],
                "{route}"
            );
            fs::remove_dir_all(run.root).unwrap();
        }
    }
    #[test]
    fn progressive_tampered_tail_fails_authentication() {
        let (plain, _) = moov_at_end();
        let (server, mut file) = progressive_fixture(&plain, Some(12), "/movie-tamper");
        // Without hashes only the GCM tag protects the file.
        file.hashes.clear();
        let run = progressive_run(&server, &file, true);
        assert_eq!(run.result, Err("File authentication failed"));
        assert_eq!(range_requests(&server).len(), 1);
        assert!(!run.root.join(file.key()).exists());
        assert!(no_part_left(&run.root));
        let _ = fs::remove_dir_all(run.root);
    }
    #[test]
    fn progressive_without_want_tail_makes_no_range_request() {
        let (plain, _) = moov_at_end();
        let (server, file) = progressive_fixture(&plain, Some(16), "/movie");
        let run = progressive_run(&server, &file, false);
        assert_eq!(fs::read(run.result.unwrap()).unwrap(), plain);
        assert_eq!(run.last.tail, TailState::Unknown);
        assert!(range_requests(&server).is_empty());
        fs::remove_dir_all(run.root).unwrap();
    }
}
