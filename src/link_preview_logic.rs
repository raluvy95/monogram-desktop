//! Account-owned preview jobs; GTK keeps cached cards while optional I/O runs off-thread.
use crate::{
    link_preview_sources::{Action, Rules},
    link_previews::{self, Permit, Preview, Privacy},
    link_metadata::LinkMetadata,
    model::{Chat, Message},
    storage::Store,
    ui::Ui,
};
use gtk::glib;
use rusqlite::params;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone)]
struct Entry {
    preview: Option<Preview>,
    expires: i64,
    used: u64,
}
#[derive(Clone)]
struct Job {
    id: u64,
    epoch: u64,
    owner: String,
    url: String,
    permit: Option<Permit>,
    db: PathBuf,
    /// Metadata the sender attached, with the link it is for. `url` is then a per-message cache
    /// key, so a stranger's card is never shown for the same link in another message.
    embedded: Option<(String, LinkMetadata)>,
    /// Enhanced preview was on when this job was made.
    enhanced: bool,
    /// Look the link up again even though the stored card has not expired: this job exists to
    /// replace a card built without Enhanced preview.
    force: bool,
}
#[derive(Default)]
pub struct Jobs {
    owner: String,
    permissions: (bool, bool),
    saving: bool,
    policy: Option<Privacy>,
    /// Explicit video playback is independent of automatic embeds, but source/account
    /// changes must revoke its requests as well.
    media_policy: Option<Privacy>,
    epoch: u64,
    next: u64,
    clock: u64,
    cache: HashMap<String, Entry>,
    queue: VecDeque<Job>,
    pending: HashMap<(String, String), u64>,
    active: HashSet<u64>,
    history_pending: Option<HistoryWindow>,
    history_idle: bool,
    history_active: Option<(u64, Permit)>,
    history_attempts: VecDeque<HistoryAttempt>,
    /// Links whose card has already been looked up again for Enhanced preview this session.
    upgrades: HashSet<(String, String)>,
}
/// How long sending waits for a link lookup before the message goes out without a preview.
const SEND_LOOKUP: Duration = Duration::from_secs(8);
thread_local! {
    /// Contacts that did or did not say they accept XEP-0511 metadata, and when we asked.
    static ACCEPTS_METADATA: RefCell<HashMap<String, (Instant, bool)>> = RefCell::new(HashMap::new());
}
const CACHE_LIMIT: usize = 256;
const QUEUE_LIMIT: usize = 150;
#[derive(Clone)]
struct HistoryWindow {
    peer: String,
    start: chrono::DateTime<chrono::Utc>,
    end: chrono::DateTime<chrono::Utc>,
    encrypted: bool,
}
impl HistoryWindow {
    fn contains(&self, peer: &str, time: chrono::DateTime<chrono::Utc>) -> bool {
        self.peer == peer && self.start <= time && time <= self.end
    }
    fn overlaps(&self, other: &Self) -> bool {
        self.peer == other.peer && self.start <= other.end && other.start <= self.end
    }
}
struct HistoryAttempt {
    id: u64,
    window: HistoryWindow,
    attempts: u8,
    success: bool,
    active: bool,
    retry_after: Instant,
}
impl Jobs {
    fn cached(&mut self, url: &str) -> Option<Entry> {
        self.clock = self.clock.wrapping_add(1);
        let entry = self.cache.get_mut(url)?;
        entry.used = self.clock;
        Some(entry.clone())
    }
    fn remember(&mut self, url: String, mut entry: Entry) {
        self.clock = self.clock.wrapping_add(1);
        entry.used = self.clock;
        while self.cache.len() >= CACHE_LIMIT && !self.cache.contains_key(&url) {
            let Some(oldest) = self
                .cache
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(url, _)| url.clone())
            else {
                break;
            };
            self.cache.remove(&oldest);
        }
        self.cache.insert(url, entry);
    }
    fn enqueue(&mut self, job: Job, visible: bool) {
        let key = (job.owner.clone(), job.url.clone());
        if self.pending.contains_key(&key) {
            if visible
                && let Some(index) = self
                    .queue
                    .iter()
                    .position(|queued| queued.owner == job.owner && queued.url == job.url)
            {
                let queued = self.queue.remove(index).unwrap();
                self.queue.push_front(queued);
            }
            return;
        }
        // A completed task rescans the viewport, so deferred visible rows cannot be lost.
        if self.queue.len() >= QUEUE_LIMIT {
            if !visible {
                return;
            }
            if let Some(displaced) = self.queue.pop_back() {
                self.pending.remove(&(displaced.owner, displaced.url));
                if let Some(permit) = displaced.permit {
                    permit.cancel();
                }
            }
        }
        self.pending.insert(key, job.id);
        if visible {
            self.queue.push_front(job);
        } else {
            self.queue.push_back(job);
        }
    }
    fn note_history(
        &mut self,
        peer: &str,
        time: chrono::DateTime<chrono::Utc>,
        encrypted: bool,
    ) -> bool {
        let now = Instant::now();
        if self.history_attempts.iter().any(|attempt| {
            attempt.window.contains(peer, time)
                && (attempt.active
                    || attempt.success
                    || attempt.attempts >= 3
                    || now < attempt.retry_after)
        }) {
            return false;
        }
        let Some(start) = time.checked_sub_signed(chrono::Duration::seconds(1)) else {
            return false;
        };
        let Some(end) = time.checked_add_signed(chrono::Duration::seconds(1)) else {
            return false;
        };
        if let Some((id, permit)) = &self.history_active
            && self
                .history_attempts
                .iter()
                .any(|attempt| attempt.id == *id && attempt.window.peer != peer)
        {
            permit.cancel();
        }
        if let Some(window) = self
            .history_pending
            .as_mut()
            .filter(|window| window.peer == peer)
        {
            window.start = window.start.min(start);
            window.end = window.end.max(end);
            window.encrypted |= encrypted;
        } else {
            self.history_pending = Some(HistoryWindow {
                peer: peer.into(),
                start,
                end,
                encrypted,
            });
        }
        true
    }
    fn cancel_history(&mut self) {
        if let Some((_, permit)) = self.history_active.take() {
            permit.cancel();
        }
        self.history_pending = None;
        self.history_idle = false;
        self.history_attempts.retain(|attempt| !attempt.active);
    }
    pub fn cancel(&mut self) {
        if let Some(policy) = self.policy.take() {
            policy.cancel();
        }
        if let Some(policy) = self.media_policy.take() {
            policy.cancel();
        }
        SETTINGS_SERIAL.fetch_add(1, Ordering::AcqRel);
        self.cancel_history();
        self.history_attempts.clear();
        self.epoch = self.epoch.wrapping_add(1);
        self.saving = false;
        self.owner.clear();
        self.cache.clear();
        self.upgrades.clear();
        self.queue.clear();
        self.pending.retain(|_, id| self.active.contains(id));
    }
    /// Whether to look `url` up again for Enhanced preview, recording the attempt. An attempt is
    /// made once per link and session whatever it achieves: if it fails, or the page does not
    /// give an enhanced card, trying again on every re-render is an endless loop, since each
    /// finished lookup re-renders the chat.
    fn take_upgrade(&mut self, owner: &str, url: &str, wanted: UpgradeWanted<'_>) -> bool {
        let key = (owner.to_owned(), url.to_owned());
        let go = wanted.go(self.upgrades.contains(&key));
        if go {
            self.upgrades.insert(key);
        }
        go
    }
    fn initialise(&mut self, owner: &str, permissions: (bool, bool)) {
        if self.owner != owner {
            self.cancel();
            self.owner = owner.into();
            self.permissions = permissions;
            self.policy = Some(Privacy::new(owner, permissions.0, permissions.1));
            self.media_policy = Some(Privacy::new(owner, true, true));
        }
    }
}
impl Drop for Jobs {
    fn drop(&mut self) {
        self.cancel();
    }
}
static SETTINGS_SERIAL: AtomicU64 = AtomicU64::new(0);
static SETTINGS_WRITER: Mutex<()> = Mutex::new(());

fn save_permissions(
    store: &Store,
    owner: &str,
    enabled: bool,
    encrypted: bool,
    serial: u64,
) -> Result<(), String> {
    let _writer = SETTINGS_WRITER
        .lock()
        .map_err(|_| "Link preview settings could not be saved")?;
    if SETTINGS_SERIAL.load(Ordering::Acquire) != serial {
        return Err("Link preview settings changed".into());
    }
    let transaction = store
        .db
        .unchecked_transaction()
        .map_err(|_| "Link preview settings could not be saved")?;
    let exists: bool = transaction
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM accounts WHERE jid=?)",
            [owner],
            |row| row.get(0),
        )
        .map_err(|_| "Account settings are unavailable")?;
    if !exists {
        return Err("This account is no longer available".into());
    }
    for (key, value) in [
        (format!("link-previews-enabled:{owner}"), enabled),
        (format!("link-previews-encrypted:{owner}"), encrypted),
    ] {
        transaction.execute("INSERT INTO preferences(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, if value {"true"} else {"false"}]).map_err(|_| "Link preview settings could not be saved")?;
    }
    if SETTINGS_SERIAL.load(Ordering::Acquire) != serial {
        return Err("Link preview settings changed".into());
    }
    transaction
        .commit()
        .map_err(|_| String::from("Link preview settings could not be saved"))
}
fn effective_permissions(
    previous: (bool, bool),
    wanted: (bool, bool),
    saved: bool,
) -> (bool, bool) {
    if saved {
        wanted
    } else {
        (previous.0 && wanted.0, previous.1 && wanted.1)
    }
}
fn message_consent_key(owner: &str, peer: &str, id: &str, identity: &str, url: &str) -> String {
    // JSON keeps separators in untrusted IDs/URLs from making two scopes collide.
    format!(
        "link-preview-consent:{owner}\n{}",
        serde_json::to_string(&(peer, id, identity, url)).expect("string tuple")
    )
}
fn message_identity(message: &Message) -> String {
    serde_json::to_string(&(message.own, &message.sender, &message.author)).expect("message identity")
}
fn message_consent(store: &Store, owner: &str, peer: &str, id: &str, identity: &str, url: &str) -> Option<bool> {
    match store.pref(&message_consent_key(owner, peer, id, identity, url), "").as_str() {
        "allow" => Some(true),
        "deny" => Some(false),
        _ => None,
    }
}
fn effective_source_action(action: Action, consent: Option<bool>) -> Action {
    match (action, consent) {
        (Action::Block, _) | (_, Some(false)) => Action::Block,
        (Action::Ask, Some(true)) => Action::Allow,
        (action, _) => action,
    }
}
fn source_display_allowed(action: Action) -> bool {
    action == Action::Allow
}
fn history_source_allowed(action: Action) -> bool {
    // This asks the account's XMPP archive for missing context, never the website.
    action != Action::Block
}
fn outgoing_source_allowed(rules: &Rules, url: &str) -> bool {
    rules.action(url) == Action::Allow
}
/// Whether a chat may start network preview fetches without the user asking. Fetching a link
/// reveals the user's IP and read time to the link host, so strangers never qualify; encryption
/// is not trust because anyone can encrypt. Source rules also gate cached previews.
fn automatic_preview_allowed(own: bool, chat: &Chat) -> bool {
    own || chat.contact || chat.group && chat.room_joined
}
fn message_fetch_allowed(own: bool, chat: &Chat, source: Action, consent: Option<bool>) -> bool {
    effective_source_action(source, consent) == Action::Allow
        && (automatic_preview_allowed(own, chat) || consent == Some(true))
}
pub(crate) fn executor() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("monogram-preview")
            .enable_all()
            .build()
            .expect("preview executor")
    })
}
/// Previews that make this device contact a website are off until the user turns them on.
/// Sender metadata and cached cards need no request, but source and message consent still apply.
fn permissions(store: &Store, owner: &str) -> (bool, bool) {
    (
        store.pref(&format!("link-previews-enabled:{owner}"), "false") == "true",
        store.pref(&format!("link-previews-encrypted:{owner}"), "true") == "true",
    )
}
/// What decides whether a card built without Enhanced preview is looked up again.
struct UpgradeWanted<'a> {
    /// The message is newer than the moment Enhanced preview was turned on.
    applies: bool,
    /// The link is on X or Instagram, the only pages that look different.
    platform_link: bool,
    /// Looking up is allowed right now.
    permitted: bool,
    cached: Option<&'a Preview>,
}
impl UpgradeWanted<'_> {
    fn go(&self, tried: bool) -> bool {
        self.applies
            && self.platform_link
            && self.permitted
            && !tried
            && self.cached.is_some_and(|card| !card.enhanced)
    }
}
/// Whether the stored card is good enough to show without looking the link up. A job made to
/// replace it must not accept it, or the card never changes and the upgrade repeats forever.
fn stored_card_is_enough(expires: i64, now: i64, force: bool) -> bool {
    !force && expires > now
}
/// A failed forced lookup keeps the card the user already sees; it must not be saved over it as
/// "no preview".
/// A lookup that just finished must not leave the card expired in memory. `no-store` pages and
/// refused GIF cards have no stored expiry (0), so every row rebuild would fetch them again, and the
/// fetch's own rebuild would start the next one: a connection loop. Keep it for an hour instead.
fn remembered_expiry(stored: i64, now: i64) -> i64 {
    if stored > now { stored } else { now + 60 * 60 * 1000 }
}
fn keep_card_after_failed_lookup(force: bool, found: bool) -> bool {
    force && !found
}
fn enhanced_key(owner: &str) -> String {
    format!("link-previews-enhanced:{owner}")
}
/// When the user turned Enhanced preview on, or `None` while it is off. The stored value is that
/// moment (RFC 3339) or `false`.
fn enhanced_since(store: &Store, owner: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(&store.pref(&enhanced_key(owner), "false"))
        .ok()
        .map(|since| since.with_timezone(&chrono::Utc))
}
/// Enhanced preview: the real picture of X and Instagram posts instead of a thumbnail. A separate
/// choice that is off even when link previews are on, and only takes effect while they are.
pub(crate) fn enhanced_enabled(store: &Store, owner: &str) -> bool {
    enhanced_since(store, owner).is_some()
}
/// Enhanced preview reaches only messages dated after it was turned on. Turning it on never
/// reaches back to look up links in messages that were already there.
fn enhanced_applies(store: &Store, owner: &str, timestamp: &str) -> bool {
    enhanced_since(store, owner).is_some_and(|since| {
        chrono::DateTime::parse_from_rfc3339(timestamp).is_ok_and(|sent| sent >= since)
    })
}
fn open_store(path: &Path, write: bool) -> rusqlite::Result<Store> {
    let flags = if write {
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
    } else {
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
    };
    let db = rusqlite::Connection::open_with_flags(
        path,
        flags | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    if write {
        db.pragma_update(None, "foreign_keys", true)?;
    }
    Ok(Store { db })
}
async fn load(job: &Job) -> Option<Entry> {
    if let Some((_, metadata)) = &job.embedded {
        let (owner, key, metadata) = (job.owner.clone(), job.url.clone(), metadata.clone());
        let preview = tokio::task::spawn_blocking(move || {
            link_previews::embedded_preview(&owner, &key, &metadata, &gtk::gio::Cancellable::new()).ok()
        })
        .await
        .ok()
        .flatten()?;
        return Some(Entry {
            preview: Some(preview),
            expires: i64::MAX,
            used: 0,
        });
    }
    let (owner, url, db) = (job.owner.clone(), job.url.clone(), job.db.clone());
    let mut cached = tokio::task::spawn_blocking(move || {
        let store = open_store(&db, false).ok()?;
        Some(Entry {
            preview: store.cached_link_preview(&owner, &url),
            expires: store.link_preview_expiry(&owner, &url).unwrap_or(0),
            used: 0,
        })
    })
    .await
    .ok()
    .flatten()?;
    if stored_card_is_enough(cached.expires, link_previews::now_ms(), job.force) {
        return Some(cached);
    }
    let Some(permit) = &job.permit else {
        return Some(cached);
    };
    if !permit.allowed() {
        return None;
    }
    let fetched = link_previews::fetch(&job.url, permit, job.enhanced).await.ok();
    if !permit.allowed() {
        return None;
    }
    if keep_card_after_failed_lookup(job.force, fetched.is_some()) {
        return Some(cached);
    }
    let (owner, url, permit, db) = (
        job.owner.clone(),
        job.url.clone(),
        permit.clone(),
        job.db.clone(),
    );
    let result = tokio::task::spawn_blocking(move || {
        let store = open_store(&db, true).ok()?;
        if !store
            .save_link_preview(
                &owner,
                &url,
                fetched.as_ref(),
                link_previews::now_ms(),
                &permit,
            )
            .ok()?
        {
            return None;
        }
        Some((
            fetched,
            store.link_preview_expiry(&owner, &url).unwrap_or(0),
        ))
    })
    .await
    .ok()
    .flatten();
    if let Some((preview, expires)) = result {
        cached.preview = preview.or(cached.preview);
        cached.expires = remembered_expiry(expires, link_previews::now_ms());
    } else {
        // A cache failure must not cause a request storm while the chat stays open.
        cached.expires = link_previews::now_ms() + 60 * 60 * 1000;
    }
    Some(cached)
}
impl Ui {
    pub(crate) fn link_preview_media_permit(&self) -> Option<Permit> {
        let owner = self.state.borrow().account.clone();
        if owner.is_empty() {
            return None;
        }
        let permissions = self.link_preview_permissions();
        let rules = Rules::load(&self.store, &owner);
        let mut jobs = self.link_preview_jobs.borrow_mut();
        jobs.initialise(&owner, permissions);
        jobs.media_policy.as_ref()?.ticket(false)
            .map(|permit| permit.with_sources(rules, None))
    }

    pub(crate) fn link_preview_source_action(&self, message: &Message) -> Action {
        let Some(url) = link_previews::candidate(message) else {
            return Action::Block;
        };
        let state = self.state.borrow();
        if state.account.is_empty() {
            return Action::Block;
        }
        let consent = message_consent(
            &self.store, &state.account, &state.current().jid, &message.id,
            &message_identity(message), &url,
        );
        effective_source_action(Rules::load(&self.store, &state.account).action(&url), consent)
    }
    pub(crate) fn set_link_preview_message_consent(
        self: &Rc<Self>, message: &Message, allow: bool,
    ) -> Result<(), String> {
        let url = link_previews::candidate(message).ok_or("This message has no preview link")?;
        let (owner, peer) = {
            let state = self.state.borrow();
            // A callback from a row that was replaced or edited must not authorize its replacement.
            if !state.current().messages.iter().any(|row| {
                row.id == message.id && message_identity(row) == message_identity(message)
                    && link_previews::candidate(row).as_deref() == Some(url.as_str())
            }) {
                return Err("This message changed".into());
            }
            (state.account.clone(), state.current().jid.clone())
        };
        if owner.is_empty() || self.link_preview_jobs.borrow().saving {
            return Err("Link preview settings are unavailable".into());
        }
        self.store.set_pref(
            &message_consent_key(&owner, &peer, &message.id, &message_identity(message), &url),
            if allow { "allow" } else { "deny" },
        ).map_err(|_| "Link preview consent could not be saved")?;
        self.reset_link_preview_sources();
        Ok(())
    }
    pub(crate) fn set_link_preview_sources(self: &Rc<Self>, rules: Rules) -> Result<(), String> {
        let owner = self.state.borrow().account.clone();
        if owner.is_empty() || self.link_preview_jobs.borrow().saving {
            return Err("Link preview settings are unavailable".into());
        }
        let result = rules.save(&self.store, &owner);
        // Even a failed save must not leave work/display state carrying old permits.
        self.reset_link_preview_sources();
        result
    }
    fn reset_link_preview_sources(self: &Rc<Self>) {
        let owner = self.state.borrow().account.clone();
        let permissions = self.link_preview_permissions();
        {
            let mut jobs = self.link_preview_jobs.borrow_mut();
            jobs.cancel();
            jobs.initialise(&owner, permissions);
        }
        self.invalidate_link_preview_rows();
        self.prepare_link_previews();
    }
    pub fn link_preview_permissions(&self) -> (bool, bool) {
        let owner = self.state.borrow().account.clone();
        let jobs = self.link_preview_jobs.borrow();
        if jobs.owner == owner && jobs.policy.is_some() {
            jobs.permissions
        } else {
            permissions(&self.store, &owner)
        }
    }
    pub fn set_link_preview_permissions(
        self: &Rc<Self>,
        enabled: bool,
        encrypted: bool,
    ) -> impl std::future::Future<Output = Result<(), String>> + 'static {
        let owner = self.state.borrow().account.clone();
        let weak = Rc::downgrade(self);
        let prepared = (|| -> Result<_, String> {
            if owner.is_empty() {
                return Err("Sign in before changing link previews".into());
            }
            let previous = self.link_preview_permissions();
            let db = self
                .store
                .db
                .path()
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .ok_or("Link preview settings are unavailable")?;
            let mut jobs = self.link_preview_jobs.borrow_mut();
            jobs.initialise(&owner, previous);
            if jobs.saving {
                return Err("A link preview setting is still being saved".into());
            }
            jobs.saving = true;
            jobs.permissions = (enabled, encrypted);
            if let Some(policy) = &jobs.policy {
                policy.set_permissions(false, false);
            }
            jobs.epoch = jobs.epoch.wrapping_add(1);
            jobs.cancel_history();
            jobs.history_attempts.retain(|attempt| attempt.success);
            jobs.queue.clear();
            let active = jobs.active.clone();
            jobs.pending.retain(|_, id| active.contains(id));
            let serial = SETTINGS_SERIAL.fetch_add(1, Ordering::AcqRel) + 1;
            Ok((previous, jobs.epoch, serial, db))
        })();
        async move {
            let (previous, epoch, serial, db) = prepared?;
            let account = owner.clone();
            let result = match Store::retry_blocking(std::sync::Arc::new(
                move || -> rusqlite::Result<Result<(), String>> {
                    let store = open_store(&db, true)?;
                    Ok(save_permissions(&store, &account, enabled, encrypted, serial))
                },
            ))
            .await
            {
                Ok(result) => result,
                Err(_) => Err("Link preview settings could not be saved".into()),
            };
            let Some(ui) = weak
                .upgrade()
                .filter(|ui| ui.state.borrow().account == owner)
            else {
                return Err("The active account changed".into());
            };
            {
                let mut jobs = ui.link_preview_jobs.borrow_mut();
                if jobs.owner != owner || jobs.epoch != epoch {
                    return Err("Link preview settings changed".into());
                }
                jobs.saving = false;
                let permissions =
                    effective_permissions(previous, (enabled, encrypted), result.is_ok());
                jobs.permissions = permissions;
                if let Some(policy) = &jobs.policy {
                    policy.set_permissions(permissions.0, permissions.1);
                }
            }
            ui.prepare_link_previews();
            result
        }
    }
    pub fn link_preview_for_message(self: &Rc<Self>, message: &Message) -> Option<Preview> {
        let Some(url) = link_previews::candidate(message) else {
            self.request_preview_history(message, false);
            return None;
        };
        let owner = self.state.borrow().account.clone();
        if owner.is_empty() {
            return None;
        }
        let permissions = self.link_preview_permissions();
        if !source_display_allowed(self.link_preview_source_action(message)) {
            return None;
        }
        let rules = Rules::load(&self.store, &owner);
        let approved_url = (rules.action(&url) == Action::Ask).then_some(url.as_str());
        let visible = self
            .bubbles
            .borrow()
            .get(&message.id)
            .is_some_and(|widget| self.in_chat_viewport(widget));
        if let Some(metadata) = message.link_metadata.as_ref().filter(|metadata| metadata.url == url) {
            return self.embedded_link_preview(&owner, message, &url, metadata, permissions, visible);
        }
        // New messages only: see `enhanced_applies`. A platform link whose card was built before
        // the switch is looked up again only for such a message.
        let applies = permissions.0 && enhanced_applies(&self.store, &owner, &message.timestamp);
        let platform_link = link_previews::safe_url(&url)
            .ok()
            .and_then(|link| link.host_str().map(crate::platform_media::platform_page))
            .unwrap_or(false);
        // Note-to-self counts as the user's own chat. Computed before borrowing the jobs.
        let network_allowed = {
            let state = self.state.borrow();
            let chat = state.current();
            let consent = message_consent(
                &self.store, &owner, &chat.jid, &message.id, &message_identity(message), &url,
            );
            message_fetch_allowed(
                message.own || chat.jid == owner, chat, rules.action(&url), consent,
            )
        };
        let cached = {
            let mut jobs = self.link_preview_jobs.borrow_mut();
            jobs.initialise(&owner, permissions);
            let entry = jobs.cached(&url);
            let preview = entry.as_ref().and_then(|entry| entry.preview.clone());
            let acknowledged = !message.own
                || matches!(message.delivery.as_str(), "sent" | "delivered" | "read")
                || (message.delivery == "stored" && self.state.borrow().current().jid == owner);
            let permit = (acknowledged && network_allowed)
                .then(|| {
                    jobs.policy
                        .as_ref()
                        .and_then(|policy| policy.ticket(message.encrypted))
                })
                .flatten()
                .map(|permit| permit.with_sources(rules.clone(), approved_url));
            let upgrade = jobs.take_upgrade(
                &owner,
                &url,
                UpgradeWanted {
                    applies,
                    platform_link,
                    permitted: permit.is_some(),
                    cached: preview.as_ref(),
                },
            );
            let refresh = entry.is_none()
                || upgrade
                || permit.is_some()
                    && entry
                        .as_ref()
                        .is_some_and(|entry| entry.expires <= link_previews::now_ms());
            if refresh && let Some(db) = self.store.db.path().filter(|path| !path.is_empty()) {
                jobs.next = jobs.next.wrapping_add(1);
                let enhanced = applies;
                let job = Job {
                    id: jobs.next,
                    epoch: jobs.epoch,
                    owner,
                    url,
                    db: PathBuf::from(db),
                    // Show a persisted stale card before starting optional network refresh.
                    permit: if entry.is_none() { None } else { permit },
                    embedded: None,
                    enhanced,
                    force: upgrade,
                };
                jobs.enqueue(job, visible);
            }
            preview
        };
        self.pump_link_previews();
        cached
    }
    /// Saves the Enhanced preview choice, stamped with the moment it was turned on. Nothing that
    /// is already in a conversation is looked up again.
    pub(crate) fn set_enhanced_previews(self: &Rc<Self>, enabled: bool) -> bool {
        let owner = self.state.borrow().account.clone();
        !owner.is_empty()
            && self
                .store
                .set_pref(&enhanced_key(&owner), &if enabled { crate::model::now() } else { "false".into() })
                .is_ok()
    }
    /// Whether `peer` says it accepts XEP-0511 metadata inside encrypted messages. Any failure
    /// counts as no: a client that does not know the element may reject the whole message.
    async fn peer_accepts_link_metadata(self: &Rc<Self>, peer: &str) -> bool {
        const DISCO: &str = "http://jabber.org/protocol/disco#info";
        let known = ACCEPTS_METADATA.with(|known| {
            known
                .borrow()
                .get(peer)
                .filter(|(asked, yes)| asked.elapsed() < Duration::from_secs(if *yes { 600 } else { 120 }))
                .map(|(_, yes)| *yes)
        });
        if let Some(known) = known {
            return known;
        }
        let Some(iq) = self
            .session
            .borrow()
            .as_ref()
            .map(|session| crate::iq::Client::new(session.tx.clone()))
        else {
            return false;
        };
        let query = tokio_xmpp::minidom::Element::builder("query", DISCO).build();
        let reply = glib::future_with_timeout(
            Duration::from_secs(4),
            iq.request_on_main_loop(peer, crate::iq::Kind::Get, query),
        )
        .await;
        let yes = matches!(&reply, Ok(Ok(Some(result)))
            if result.is("query", DISCO)
                && result.children().any(|feature| {
                    feature.is("feature", DISCO) && feature.attr("var") == Some(crate::link_metadata::FEATURE)
                }));
        ACCEPTS_METADATA.with(|known| {
            let mut known = known.borrow_mut();
            if known.len() >= 256 {
                known.clear();
            }
            known.insert(peer.into(), (Instant::now(), yes));
        });
        yes
    }
    /// What to attach to an outgoing message: this device looks up the first link and the
    /// recipient only displays the result. Nothing is looked up unless previews are on, and
    /// encrypted messages carry it only to a contact who said they accept it. Legacy OMEMO
    /// protects just the body and encrypted rooms have no per-member check, so neither carries it.
    pub(crate) async fn link_metadata_for_send(
        self: &Rc<Self>,
        peer: &str,
        message: &Message,
        mode: crate::encryption_policy::Mode,
    ) -> Option<LinkMetadata> {
        use crate::encryption_policy::Mode;
        if mode == Mode::Legacy {
            return None;
        }
        let url = link_previews::candidate(message)?;
        let (enabled, encrypted) = self.link_preview_permissions();
        if !enabled || mode.encrypted() && !encrypted {
            return None;
        }
        let owner = self.state.borrow().account.clone();
        if owner.is_empty()
            || !outgoing_source_allowed(&Rules::load(&self.store, &owner), &url)
            || message_consent(&self.store, &owner, peer, &message.id, &message_identity(message), &url) == Some(false)
        {
            return None;
        }
        if let Some(metadata) = message.link_metadata.as_ref().filter(|metadata| metadata.url == url) {
            return Some(metadata.clone());
        }
        if mode.encrypted() {
            let group = self
                .state
                .borrow()
                .chats
                .iter()
                .find(|chat| chat.jid == peer)
                .is_none_or(|chat| chat.group);
            if group || !self.peer_accepts_link_metadata(peer).await {
                return None;
            }
        }
        if self.state.borrow().account != owner {
            return None;
        }
        let rules = Rules::load(&self.store, &owner);
        if !outgoing_source_allowed(&rules, &url)
            || message_consent(&self.store, &owner, peer, &message.id, &message_identity(message), &url) == Some(false)
        {
            return None;
        }
        let permit = {
            let mut jobs = self.link_preview_jobs.borrow_mut();
            jobs.initialise(&owner, (enabled, encrypted));
            jobs.policy.as_ref().and_then(|policy| policy.ticket(mode.encrypted()))
        }?.with_sources(rules, None);
        let work_permit = permit.clone();
        let (reply, receive) = tokio::sync::oneshot::channel();
        executor().spawn(async move {
            let result = async {
                let preview = tokio::time::timeout(SEND_LOOKUP, link_previews::fetch(&url, &work_permit, false))
                    .await
                    .ok()?
                    .ok()?;
                tokio::task::spawn_blocking(move || {
                    crate::link_metadata::from_preview(&url, &preview, &gtk::gio::Cancellable::new())
                })
                .await
                .ok()
                .flatten()
            }
            .await;
            let _ = reply.send(result);
        });
        let metadata = receive.await.ok().flatten();
        if !permit.allowed() || self.state.borrow().account != owner {
            return None;
        }
        metadata
    }
    /// The card for metadata that came with the message. The caller applies preview/source
    /// settings first. Never fetches anything or reuses another message's card.
    fn embedded_link_preview(
        self: &Rc<Self>,
        owner: &str,
        message: &Message,
        url: &str,
        metadata: &LinkMetadata,
        permissions: (bool, bool),
        visible: bool,
    ) -> Option<Preview> {
        let key = format!("embedded\n{}\n{url}", message.id);
        let preview = {
            let mut jobs = self.link_preview_jobs.borrow_mut();
            jobs.initialise(owner, permissions);
            let entry = jobs.cached(&key);
            let preview = entry.as_ref().and_then(|entry| entry.preview.clone());
            if entry.is_none()
                && let Some(db) = self.store.db.path().filter(|path| !path.is_empty())
            {
                jobs.next = jobs.next.wrapping_add(1);
                let job = Job {
                    id: jobs.next,
                    epoch: jobs.epoch,
                    owner: owner.into(),
                    url: key,
                    db: PathBuf::from(db),
                    permit: None,
                    embedded: Some((url.into(), metadata.clone())),
                    enhanced: false,
                    force: false,
                };
                jobs.enqueue(job, visible);
            }
            preview
        };
        self.pump_link_previews();
        preview
    }
    fn pump_link_previews(self: &Rc<Self>) {
        loop {
            let job = {
                let mut jobs = self.link_preview_jobs.borrow_mut();
                if jobs.active.len() >= 2 {
                    return;
                }
                let Some(job) = jobs.queue.pop_front() else {
                    return;
                };
                jobs.active.insert(job.id);
                job
            };
            let (reply, receive) = tokio::sync::oneshot::channel();
            let work = job.clone();
            executor().spawn(async move {
                let result = load(&work).await;
                let _ = reply.send(result);
            });
            let weak = Rc::downgrade(self);
            glib::MainContext::default().spawn_local(async move {
                let result = receive.await.ok().flatten();
                let Some(ui) = weak.upgrade() else { return };
                let current = {
                    let mut jobs = ui.link_preview_jobs.borrow_mut();
                    jobs.active.remove(&job.id);
                    let key = (job.owner.clone(), job.url.clone());
                    if jobs.pending.get(&key) == Some(&job.id) {
                        jobs.pending.remove(&key);
                    }
                    let current = jobs.owner == job.owner
                        && jobs.epoch == job.epoch
                        && job.permit.as_ref().is_none_or(Permit::allowed);
                    if current {
                        let preview = jobs
                            .cache
                            .get(&job.url)
                            .and_then(|entry| entry.preview.clone());
                        let entry = result.unwrap_or(Entry {
                            preview,
                            expires: link_previews::now_ms() + 60 * 60 * 1000,
                            used: 0,
                        });
                        jobs.remember(job.url.clone(), entry);
                    }
                    current
                };
                if ui.state.borrow().account == job.owner {
                    ui.refresh_link_preview_rows(job.embedded.as_ref().map_or(&job.url, |(url, _)| url));
                    if !current {
                        ui.prepare_loaded_link_previews();
                    }
                }
                ui.prepare_visible_link_previews();
                ui.pump_link_previews();
            });
        }
    }
    fn prepare_visible_link_previews(self: &Rc<Self>) {
        let messages = self
            .state
            .borrow()
            .current()
            .messages
            .iter()
            .filter(|message| {
                self.bubbles
                    .borrow()
                    .get(&message.id)
                    .is_some_and(|widget| self.in_chat_viewport(widget))
            })
            .cloned()
            .collect::<Vec<_>>();
        for message in messages {
            self.link_preview_for_message(&message);
        }
    }
    pub(crate) fn prepare_loaded_link_previews(self: &Rc<Self>) {
        self.prepare_visible_link_previews();
        let messages: Vec<_> = self
            .state
            .borrow()
            .current()
            .messages
            .iter()
            .rev()
            .take(150)
            .cloned()
            .collect();
        for message in messages {
            self.link_preview_for_message(&message);
        }
    }
    pub(crate) fn prepare_link_previews(self: &Rc<Self>) {
        self.prepare_loaded_link_previews();
        let (owner, peer) = {
            let state = self.state.borrow();
            (state.account.clone(), state.current().jid.clone())
        };
        let Some(db) = self
            .store
            .db
            .path()
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
        else {
            return;
        };
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let (account, address) = (owner.clone(), peer.clone());
            let messages = Store::retry_blocking(std::sync::Arc::new(move || {
                let store = open_store(&db, false)?;
                store.try_history(&account, &address, None, 150)
            }))
            .await;
            let Some(ui) = weak.upgrade().filter(|ui| {
                let state = ui.state.borrow();
                state.account == owner && state.current().jid == peer
            }) else {
                return;
            };
            if let Ok(messages) = messages {
                for message in messages {
                    ui.request_preview_history(&message, true);
                    ui.link_preview_for_message(&message);
                }
            }
        });
    }
}

impl Ui {
    fn request_preview_history(self: &Rc<Self>, message: &Message, latest: bool) {
        if !self.online.get()
            || message
                .preview_spoilers
                .as_ref()
                .is_some_and(|context| context.matches(&message.text))
        {
            return;
        }
        // Eligibility probing never authorizes HTTP: only recovered, hash-bound metadata can do that.
        let mut probe = message.clone();
        probe.preview_spoilers = Some(crate::spoilers::Context::clear());
        if link_previews::candidate(&probe).is_none() {
            return;
        }
        if !history_source_allowed(self.link_preview_source_action(&probe)) {
            return;
        }
        let Ok(time) = chrono::DateTime::parse_from_rfc3339(&message.timestamp)
            .map(|time| time.with_timezone(&chrono::Utc))
        else {
            return;
        };
        let (owner, peer, in_latest) = {
            let state = self.state.borrow();
            (
                state.account.clone(),
                state.current().jid.clone(),
                state
                    .current()
                    .messages
                    .iter()
                    .rev()
                    .take(150)
                    .any(|row| row.id == message.id),
            )
        };
        let visible = self
            .bubbles
            .borrow()
            .get(&message.id)
            .is_some_and(|widget| self.in_chat_viewport(widget));
        if owner.is_empty() || !latest && !in_latest && !visible {
            return;
        }
        let permissions = self.link_preview_permissions();
        let epoch = {
            let mut jobs = self.link_preview_jobs.borrow_mut();
            jobs.initialise(&owner, permissions);
            if jobs
                .policy
                .as_ref()
                .and_then(|policy| policy.ticket(message.encrypted))
                .is_none()
            {
                return;
            }
            if !jobs.note_history(&peer, time, message.encrypted) {
                return;
            }
            if jobs.history_idle {
                return;
            }
            jobs.history_idle = true;
            jobs.epoch
        };
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(ui) = weak
                .upgrade()
                .filter(|ui| ui.state.borrow().account == owner)
            else {
                return;
            };
            {
                let mut jobs = ui.link_preview_jobs.borrow_mut();
                if jobs.owner != owner || jobs.epoch != epoch {
                    return;
                }
                jobs.history_idle = false;
            }
            ui.pump_preview_history();
        });
    }
    fn pump_preview_history(self: &Rc<Self>) {
        let (owner, peer) = {
            let state = self.state.borrow();
            (state.account.clone(), state.current().jid.clone())
        };
        if !self.online.get() {
            return;
        }
        let generation = self.generation.get();
        let (id, epoch, window, permit) = {
            let mut jobs = self.link_preview_jobs.borrow_mut();
            if jobs.owner != owner || jobs.history_active.is_some() {
                return;
            }
            let Some(window) = jobs
                .history_pending
                .take()
                .filter(|window| window.peer == peer)
            else {
                return;
            };
            let Some(permit) = jobs
                .policy
                .as_ref()
                .and_then(|policy| policy.ticket(window.encrypted))
            else {
                return;
            };
            let attempts = jobs
                .history_attempts
                .iter()
                .filter(|attempt| !attempt.success && attempt.window.overlaps(&window))
                .map(|attempt| attempt.attempts)
                .max()
                .unwrap_or(0)
                + 1;
            if attempts > 3 {
                return;
            }
            jobs.history_attempts
                .retain(|attempt| attempt.success || !attempt.window.overlaps(&window));
            jobs.next = jobs.next.wrapping_add(1);
            let id = jobs.next;
            jobs.history_attempts.push_back(HistoryAttempt {
                id,
                window: window.clone(),
                attempts,
                success: false,
                active: true,
                retry_after: Instant::now(),
            });
            while jobs.history_attempts.len() > 64 {
                jobs.history_attempts.pop_front();
            }
            jobs.history_active = Some((id, permit.clone()));
            (id, jobs.epoch, window, permit)
        };
        let (reply, mut receive) = tokio::sync::oneshot::channel();
        self.command(crate::protocol::Command::PreviewHistory {
            peer: window.peer.clone(),
            start: window
                .start
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            end: window
                .end
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
            reply,
        });
        let weak = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let deadline = Instant::now() + Duration::from_secs(65);
            let result = loop {
                if !permit.allowed() {
                    break None;
                }
                let Some(ui) = weak.upgrade() else {
                    return;
                };
                let current = {
                    let jobs = ui.link_preview_jobs.borrow();
                    ui.state.borrow().account == owner && jobs.owner == owner && jobs.epoch == epoch
                };
                let same_generation = ui.generation.get() == generation;
                drop(ui);
                if !current {
                    break None;
                }
                if !same_generation || Instant::now() >= deadline {
                    break Some(false);
                }
                match receive.try_recv() {
                    Ok(success) => break Some(success),
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => break Some(false),
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                }
                glib::timeout_future(Duration::from_millis(150)).await;
            };
            // Closing this receiver also cancels the backend's paged metadata-only request.
            drop(receive);
            let Some(ui) = weak
                .upgrade()
                .filter(|ui| ui.state.borrow().account == owner)
            else {
                return;
            };
            let retry = {
                let mut jobs = ui.link_preview_jobs.borrow_mut();
                if jobs.history_active.as_ref().map(|active| active.0) != Some(id) {
                    return;
                }
                jobs.history_active.take();
                let current = jobs.owner == owner && jobs.epoch == epoch;
                if !current || result.is_none() {
                    jobs.history_attempts.retain(|attempt| attempt.id != id);
                    None
                } else if let Some(attempt) = jobs
                    .history_attempts
                    .iter_mut()
                    .find(|attempt| attempt.id == id)
                {
                    attempt.active = false;
                    attempt.success = result == Some(true);
                    let delay = Duration::from_secs(30u64 << (attempt.attempts - 1));
                    attempt.retry_after = Instant::now() + delay;
                    (!attempt.success && attempt.attempts < 3).then_some(delay)
                } else {
                    None
                }
            };
            ui.pump_preview_history();
            if let Some(delay) = retry {
                let weak = Rc::downgrade(&ui);
                let peer = window.peer.clone();
                glib::timeout_add_local_once(delay, move || {
                    let Some(ui) = weak.upgrade().filter(|ui| {
                        let state = ui.state.borrow();
                        state.account == owner && state.current().jid == peer
                    }) else {
                        return;
                    };
                    if ui.link_preview_jobs.borrow().epoch == epoch {
                        ui.prepare_loaded_link_previews();
                    }
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_sources_can_recover_spoiler_context_without_authorizing_http() {
        let message = Message {
            id: "historical-link".into(),
            text: "https://unknown.example/post".into(),
            kind: "text".into(),
            preview_spoilers: None,
            ..Message::default()
        };
        assert!(link_previews::candidate(&message).is_none());
        let mut probe = message;
        probe.preview_spoilers = Some(crate::spoilers::Context::clear());
        let url = link_previews::candidate(&probe).unwrap();
        let rules = Rules::default();
        assert!(history_source_allowed(rules.action(&url)), "server metadata recovery must not require permission to contact the website");
        assert!(!history_source_allowed(Action::Block));
        let policy = Privacy::new("owner@example.org", true, true);
        let permit = policy.ticket(false).unwrap().with_sources(rules, None);
        assert!(permit.check_url(&link_previews::safe_url(&url).unwrap()).is_err());
    }
    #[test]
    fn consent_is_bound_to_account_peer_message_and_candidate_url() {
        let store = Store::open(true).unwrap();
        let key = message_consent_key("a", "peer", "m1", "sender", "https://example.org/a");
        store.set_pref(&key, "allow").unwrap();
        assert_eq!(message_consent(&store, "a", "peer", "m1", "sender", "https://example.org/a"), Some(true));
        for (owner, peer, id, sender, url) in [
            ("b", "peer", "m1", "sender", "https://example.org/a"),
            ("a", "other", "m1", "sender", "https://example.org/a"),
            ("a", "peer", "m2", "sender", "https://example.org/a"),
            ("a", "peer", "m1", "other", "https://example.org/a"),
            ("a", "peer", "m1", "sender", "https://example.org/edited"),
        ] {
            assert_eq!(message_consent(&store, owner, peer, id, sender, url), None);
        }
        assert_ne!(message_consent_key("a", "b:c", "m", "s", "u"), message_consent_key("a", "b", "c:m", "s", "u"));
        assert!(key.starts_with("link-preview-consent:a\n"));
        let incoming = Message { sender: "sender".into(), ..Message::default() };
        let outgoing = Message { own: true, ..incoming.clone() };
        assert_ne!(message_identity(&incoming), message_identity(&outgoing));
    }

    #[test]
    fn source_decision_never_lets_consent_override_block_or_denial() {
        use crate::link_preview_sources::Action;
        assert_eq!(effective_source_action(Action::Ask, None), Action::Ask);
        assert_eq!(effective_source_action(Action::Ask, Some(true)), Action::Allow);
        assert_eq!(effective_source_action(Action::Block, Some(true)), Action::Block);
        assert_eq!(effective_source_action(Action::Ask, Some(false)), Action::Block);
        assert_eq!(effective_source_action(Action::Allow, Some(false)), Action::Block);
    }

    #[test]
    fn source_display_is_independent_of_network_permissions() {
        for (permissions, encrypted, may_fetch) in [
            ((false, false), false, false),
            ((false, true), true, false),
            ((true, false), true, false),
            ((true, true), true, true),
        ] {
            let policy = Privacy::new("owner@example.org", permissions.0, permissions.1);
            assert!(source_display_allowed(Action::Allow), "local allowed cards need no network permission");
            assert!(!source_display_allowed(Action::Ask));
            assert!(!source_display_allowed(Action::Block));
            assert_eq!(policy.ticket(encrypted).is_some(), may_fetch);
        }
    }

    #[test]
    fn explicit_message_consent_allows_manual_stranger_fetch_only() {
        let stranger = Chat::default();
        assert!(!message_fetch_allowed(false, &stranger, Action::Ask, None));
        assert!(!message_fetch_allowed(false, &stranger, Action::Ask, Some(false)));
        assert!(!message_fetch_allowed(false, &stranger, Action::Allow, None));
        assert!(message_fetch_allowed(false, &stranger, Action::Ask, Some(true)));
        assert!(!message_fetch_allowed(false, &stranger, Action::Block, Some(true)));
        assert!(!automatic_preview_allowed(false, &stranger), "manual consent does not change automatic trust");
        let contact = Chat { contact: true, ..Chat::default() };
        assert!(message_fetch_allowed(false, &contact, Action::Allow, None));
        assert!(!message_fetch_allowed(false, &contact, Action::Ask, None));
        assert!(!message_fetch_allowed(false, &contact, Action::Allow, Some(false)));
    }

    #[test]
    fn a_denial_survives_reload_and_unknown_outgoing_sources_are_not_eligible() {
        use crate::link_preview_sources::{Action, Rules};
        let store = Store::open(true).unwrap();
        store.set_pref(&message_consent_key("a", "peer", "m", "sender", "https://example.org/a"), "deny").unwrap();
        let consent = message_consent(&store, "a", "peer", "m", "sender", "https://example.org/a");
        assert_eq!(effective_source_action(Action::Ask, consent), Action::Block);
        assert_eq!(
            effective_source_action(Action::Ask, message_consent(&store, "a", "peer", "other", "sender", "https://example.org/a")),
            Action::Ask,
            "denying one row does not deny another row with the same URL",
        );
        store.set_pref(&message_consent_key("a", "peer", "m", "sender", "https://example.org/a"), "allow").unwrap();
        assert_eq!(
            effective_source_action(Action::Ask, message_consent(&store, "a", "peer", "other", "sender", "https://example.org/a")),
            Action::Ask,
            "a cached card approved for one row remains gated in an unapproved row",
        );
        assert!(!outgoing_source_allowed(&Rules::default(), "https://unlisted-preview-source.invalid/a"));
        assert!(outgoing_source_allowed(&Rules::default(), "https://github.com/example/project"));
    }

    #[test]
    fn a_new_account_starts_with_website_previews_off() {
        let store = Store::open(true).unwrap();
        let owner = "newcomer@example.invalid";
        assert!(!permissions(&store, owner).0, "nothing contacts a website until the user opts in");
        store.migrate_chat_defaults(owner).unwrap();
        assert!(!permissions(&store, owner).0, "the one-time defaults upgrade leaves it off");
        // A choice already made stays as it is.
        store.set_pref(&format!("link-previews-enabled:{owner}"), "true").unwrap();
        store.migrate_chat_defaults(owner).unwrap();
        assert!(permissions(&store, owner).0);
    }
    #[test]
    fn enhanced_preview_stays_off_when_link_previews_are_turned_on() {
        let store = Store::open(true).unwrap();
        let owner = "newcomer@example.invalid";
        store.set_pref(&format!("link-previews-enabled:{owner}"), "true").unwrap();
        store.migrate_chat_defaults(owner).unwrap();
        assert!(permissions(&store, owner).0);
        assert!(!enhanced_enabled(&store, owner), "a separate choice, off by default");
        store.set_pref(&enhanced_key(owner), &crate::model::now()).unwrap();
        assert!(enhanced_enabled(&store, owner));
    }
    fn card(enhanced: bool) -> Preview {
        Preview {
            url: "https://x.com/a/status/1".into(),
            display_url: "x.com".into(),
            site_name: "X".into(),
            title: "Post".into(),
            description: String::new(),
            kind: link_previews::Kind::Article,
            thumbnail: None,
            media: None,
            enhanced,
            direct_image: false,
            cache: link_previews::Cache::Default,
        }
    }
    fn wanting(cached: Option<&Preview>) -> UpgradeWanted<'_> {
        UpgradeWanted { applies: true, platform_link: true, permitted: true, cached }
    }

    /// The chat used to move faster and faster: a lookup that changed nothing re-rendered the
    /// chat, the render asked for the same lookup again, and so on. Whatever the lookup achieves,
    /// including nothing, it is asked for once.
    #[test]
    fn a_lookup_that_changes_nothing_is_not_asked_for_again_and_again() {
        let mut jobs = Jobs::default();
        let stuck = card(false);
        let mut asked = 0;
        for _ in 0..50 {
            // Each pass is a re-render after the previous lookup finished, with the same card.
            if jobs.take_upgrade("me@example.org", "https://x.com/a/status/1", wanting(Some(&stuck))) {
                asked += 1;
            }
        }
        assert_eq!(asked, 1, "one lookup, however many times the chat is rendered");
    }

    #[test]
    fn each_link_gets_its_own_single_lookup_and_a_fresh_start_after_a_reset() {
        let mut jobs = Jobs::default();
        let stuck = card(false);
        assert!(jobs.take_upgrade("me@example.org", "https://x.com/a/status/1", wanting(Some(&stuck))));
        assert!(jobs.take_upgrade("me@example.org", "https://x.com/b/status/2", wanting(Some(&stuck))));
        assert!(jobs.take_upgrade("other@example.org", "https://x.com/a/status/1", wanting(Some(&stuck))));
        assert!(!jobs.take_upgrade("me@example.org", "https://x.com/a/status/1", wanting(Some(&stuck))));
        jobs.cancel();
        assert!(
            jobs.take_upgrade("me@example.org", "https://x.com/a/status/1", wanting(Some(&stuck))),
            "turning the setting off and on again may try once more"
        );
    }

    #[test]
    fn nothing_is_looked_up_again_unless_every_condition_holds() {
        let plain = card(false);
        let done = card(true);
        let mut jobs = Jobs::default();
        let url = "https://x.com/a/status/1";
        let ask = |jobs: &mut Jobs, wanted: UpgradeWanted<'_>| jobs.take_upgrade("me@example.org", url, wanted);
        assert!(!ask(&mut jobs, UpgradeWanted { applies: false, ..wanting(Some(&plain)) }), "an older message");
        assert!(!ask(&mut jobs, UpgradeWanted { platform_link: false, ..wanting(Some(&plain)) }), "another site");
        assert!(!ask(&mut jobs, UpgradeWanted { permitted: false, ..wanting(Some(&plain)) }), "no permission");
        assert!(!ask(&mut jobs, wanting(None)), "no card yet: the ordinary lookup handles that");
        assert!(!ask(&mut jobs, wanting(Some(&done))), "already enhanced");
        assert!(jobs.upgrades.is_empty(), "refusals leave no mark, so a later real chance still works");
        assert!(ask(&mut jobs, wanting(Some(&plain))));
    }

    #[test]
    fn a_job_made_to_replace_a_card_does_not_accept_the_card_it_replaces() {
        let (now, later) = (1_000, 5_000);
        assert!(stored_card_is_enough(later, now, false), "an ordinary job keeps a fresh card");
        assert!(!stored_card_is_enough(now, later, false), "an expired card is looked up again");
        assert!(!stored_card_is_enough(later, now, true), "a forced job looks up even a fresh card");
    }

    #[test]
    fn a_finished_lookup_is_never_left_expired() {
        assert_eq!(remembered_expiry(0, 1_000), 1_000 + 3_600_000);
        assert_eq!(remembered_expiry(1_000, 1_000), 1_000 + 3_600_000);
        assert_eq!(remembered_expiry(9_000_000, 1_000), 9_000_000);
    }
    #[test]
    fn a_failed_forced_lookup_keeps_the_card_that_is_shown() {
        assert!(keep_card_after_failed_lookup(true, false));
        assert!(!keep_card_after_failed_lookup(true, true), "a found card is saved");
        assert!(!keep_card_after_failed_lookup(false, false), "an ordinary failure is remembered as before");
    }

    #[test]
    fn enhanced_preview_reaches_only_messages_from_after_it_was_turned_on() {
        let store = Store::open(true).unwrap();
        let owner = "newcomer@example.invalid";
        let at = |text: &str| text.to_owned();
        assert!(!enhanced_applies(&store, owner, &at("2030-01-01T00:00:00+00:00")), "off: nothing");
        store.set_pref(&enhanced_key(owner), "2026-12-07T12:00:00.000000+00:00").unwrap();
        assert!(!enhanced_applies(&store, owner, &at("2026-12-07T11:59:59.999999+00:00")), "an older message");
        assert!(!enhanced_applies(&store, owner, &at("2026-01-01T00:00:00+00:00")), "history loaded later");
        assert!(enhanced_applies(&store, owner, &at("2026-12-07T12:00:00.000000+00:00")));
        assert!(enhanced_applies(&store, owner, &at("2026-12-07T15:30:00+03:00")), "other time zones compare by instant");
        assert!(!enhanced_applies(&store, owner, &at("not a time")));
        store.set_pref(&enhanced_key(owner), "true").unwrap();
        assert!(!enhanced_enabled(&store, owner), "an old yes/no value is off, not 'everything'");
        store.set_pref(&enhanced_key(owner), "false").unwrap();
        assert!(!enhanced_applies(&store, owner, &at("2030-01-01T00:00:00+00:00")), "off again");
    }
    #[test]
    fn automatic_preview_requires_own_contact_or_joined_room() {
        let mut chat = Chat::default();
        assert!(!automatic_preview_allowed(false, &chat), "stranger");
        chat.contact = true;
        assert!(automatic_preview_allowed(false, &chat), "contact");
        chat.contact = false;
        chat.group = true;
        assert!(!automatic_preview_allowed(false, &chat), "unjoined room");
        chat.room_joined = true;
        assert!(automatic_preview_allowed(false, &chat), "joined room");
        chat.group = false;
        chat.room_joined = false;
        assert!(automatic_preview_allowed(true, &chat), "own");
    }
    #[test]
    fn bounded_cache_queue_recovery_and_atomic_settings() {
        let owner = "controller@example.invalid";
        {
            let mut jobs = Jobs::default();
            jobs.initialise(owner, (true, true));
            let entry = || Entry {
                preview: None,
                expires: 123,
                used: 0,
            };
            for i in 0..256 {
                jobs.remember(format!("url-{i}"), entry());
            }
            jobs.cached("url-0");
            jobs.remember("extra".into(), entry());
            assert_eq!(jobs.cache.len(), 256);
            assert!(jobs.cache.contains_key("url-0"));
            assert!(!jobs.cache.contains_key("url-1"));
            let job = |id, url: String| Job {
                id,
                epoch: jobs.epoch,
                owner: owner.into(),
                url,
                permit: Some(Privacy::new(owner, true, true).ticket(false).unwrap()),
                db: PathBuf::from("/unused-fixture.sqlite"),
                embedded: None,
                enhanced: false,
                force: false,
            };
            let queued = (0..200)
                .map(|i| job(i, format!("queued-{i}")))
                .collect::<Vec<_>>();
            for item in queued {
                jobs.enqueue(item, false);
            }
            assert_eq!((jobs.queue.len(), jobs.pending.len()), (150, 150));
            let displaced = jobs.queue.back().unwrap().clone();
            let displaced_permit = displaced.permit.clone().unwrap();
            jobs.enqueue(
                Job {
                    id: 1000,
                    epoch: jobs.epoch,
                    owner: owner.into(),
                    url: "visible".into(),
                    permit: None,
                    db: PathBuf::new(),
                    embedded: None,
                    enhanced: false,
                    force: false,
                },
                true,
            );
            assert_eq!(jobs.queue.len(), 150);
            assert_eq!(jobs.queue.front().unwrap().url, "visible");
            assert!(!jobs.pending.contains_key(&(owner.into(), displaced.url)));
            assert!(!displaced_permit.allowed());
            let time = chrono::DateTime::parse_from_rfc3339("2026-11-11T12:00:00.123Z")
                .unwrap()
                .with_timezone(&chrono::Utc);
            assert!(jobs.note_history("peer@example.invalid", time, false));
            assert!(jobs.note_history(
                "peer@example.invalid",
                time + chrono::Duration::seconds(10),
                true
            ));
            let window = jobs.history_pending.take().unwrap();
            assert_eq!(window.start, time - chrono::Duration::seconds(1));
            assert_eq!(window.end, time + chrono::Duration::seconds(11));
            assert!(window.encrypted);
            jobs.history_attempts.push_back(HistoryAttempt {
                id: 2000,
                window: window.clone(),
                attempts: 1,
                success: true,
                active: false,
                retry_after: Instant::now(),
            });
            assert!(
                !jobs.note_history(&window.peer, time, false),
                "a completed window must not loop on unrecoverable metadata"
            );
            jobs.history_attempts.back_mut().unwrap().success = false;
            jobs.history_attempts.back_mut().unwrap().retry_after =
                Instant::now() + Duration::from_secs(30);
            assert!(
                !jobs.note_history(&window.peer, time, false),
                "failed queries must back off"
            );
            jobs.history_attempts.back_mut().unwrap().retry_after =
                Instant::now() - Duration::from_secs(1);
            jobs.history_attempts.back_mut().unwrap().attempts = 3;
            assert!(
                !jobs.note_history(&window.peer, time, false),
                "bounded retries"
            );
            let permit = jobs.policy.as_ref().unwrap().ticket(false).unwrap();
            jobs.cancel();
            assert!(!permit.allowed());
            assert!(jobs.cache.is_empty());
            assert!(jobs.queue.is_empty());
            assert!(jobs.history_pending.is_none());
        }
        assert_eq!(
            effective_permissions((false, true), (true, false), false),
            (false, false),
            "a failed combined save may revoke, but cannot grant"
        );
        let store = Store::open(true).unwrap();
        store
            .save_account(&crate::model::Account {
                jid: owner.into(),
                host: String::new(),
                port: 5222,
                direct_tls: false,
            })
            .unwrap();
        let enabled = format!("link-previews-enabled:{owner}");
        let encrypted = format!("link-previews-encrypted:{owner}");
        store.set_pref(&enabled, "false").unwrap();
        store.set_pref(&encrypted, "false").unwrap();
        store.db.execute_batch(&format!("CREATE TEMP TRIGGER fail_second_preview_setting BEFORE INSERT ON preferences WHEN NEW.key='{encrypted}' BEGIN SELECT RAISE(ABORT,'fixture'); END;")).unwrap();
        let serial = SETTINGS_SERIAL.fetch_add(1, Ordering::AcqRel) + 1;
        assert!(save_permissions(&store, owner, true, true, serial).is_err());
        assert_eq!(
            permissions(&store, owner),
            (false, false),
            "both preferences roll back together"
        );
        store
            .db
            .execute_batch("DROP TRIGGER fail_second_preview_setting")
            .unwrap();
        save_permissions(&store, owner, true, true, serial).unwrap();
        assert_eq!(permissions(&store, owner), (true, true));
        SETTINGS_SERIAL.fetch_add(1, Ordering::AcqRel);
        assert!(save_permissions(&store, owner, false, false, serial).is_err());
        assert_eq!(
            permissions(&store, owner),
            (true, true),
            "stale callbacks cannot commit"
        );
    }
}
