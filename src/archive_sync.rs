use super::*;
use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};

#[derive(Default)]
pub(super) struct ArchiveSync {
    pub(super) startup_peer: Option<String>,
    runs: HashMap<String, Run>,
}

struct Coverage {
    head: String,
    stamp: String,
    oldest: String,
    complete: bool,
}

// Keep the previous checkpoint intact until the new range actually joins it.
// A crash can replay a page, but cannot turn a partial range into a closed gap.
#[derive(Default)]
struct Run {
    startup: bool,
    catch_up: bool,
    browsing: bool,
    previous: Option<Coverage>,
    floor: Option<DateTime<Utc>>,
    unread_after: Option<DateTime<Utc>>,
    head: Option<(String, String)>,
    overlap: bool,
    cursors: HashSet<String>,
    pending: HashMap<String, bool>,
    finished: Option<(String, bool, Instant)>,
    failed: bool,
}

fn time(stamp: &str) -> Option<DateTime<Utc>> {
    stamp.parse().ok()
}

impl Run {
    fn start(store: &Store, owner: &str, peer: &str) -> rusqlite::Result<Self> {
        let previous = store.db.query_row(
            "SELECT head,stamp,oldest,complete FROM archive_coverage WHERE account=? AND peer=?",
            params![owner, peer],
            |r| Ok(Coverage { head: r.get(0)?, stamp: r.get(1)?, oldest: r.get(2)?, complete: r.get(3)? }),
        ).optional()?;
        // On upgrade a cached suffix may already hide a hole. Bridge down to the
        // oldest local row once. A brand new chat only needs its newest page.
        let (floor, unread_after) = if let Some(old) = &previous {
            (None, time(&old.stamp))
        } else {
            let (first, last): (Option<String>, Option<String>) = store.db.query_row(
                "SELECT (SELECT min(timestamp) FROM messages WHERE account=?1 AND peer=?2),
                        (SELECT max(timestamp) FROM messages WHERE account=?1 AND peer=?2)",
                params![owner, peer],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            (
                first.as_deref().and_then(time),
                last.as_deref().and_then(time),
            )
        };
        Ok(Self {
            previous,
            floor,
            unread_after,
            ..Default::default()
        })
    }

    fn observe(&mut self, alias: String, stamp: String) {
        // XEP-0313 sends a backward page in chronological order.
        if !self.browsing && self.cursors.is_empty() {
            self.head = Some((alias.clone(), stamp.clone()));
        }
        let at = time(&stamp);
        self.overlap |= self.previous.as_ref().is_some_and(|old| old.head == alias)
            || self.floor.zip(at).is_some_and(|(floor, at)| at < floor);
        let missed = self
            .unread_after
            .zip(at)
            .is_some_and(|(last, at)| at > last);
        self.pending.insert(alias, missed);
    }

    fn commit(
        &self,
        store: &Store,
        owner: &str,
        peer: &str,
        mut before: String,
        mut complete: bool,
    ) -> rusqlite::Result<(String, bool)> {
        if let Some((head, stamp)) = &self.head {
            if self.overlap
                && !complete
                && let Some(old) = &self.previous
            {
                before = old.oldest.clone();
                complete = old.complete;
            }
            store.db.execute(
                "INSERT OR REPLACE INTO archive_coverage VALUES(?,?,?,?,?,?)",
                params![owner, peer, head, stamp, before, complete],
            )?;
        } else {
            store.db.execute(
                "UPDATE archive_coverage SET oldest=?,complete=? WHERE account=? AND peer=?",
                params![before, complete, owner, peer],
            )?;
        }
        Ok((before, complete))
    }
}

impl Ui {
    pub(super) fn start_history(&self, peer: &str, initial: bool, catch_up: bool) -> bool {
        let mut sync = self.archive_sync.borrow_mut();
        if initial {
            let Ok(mut run) = Run::start(&self.store, &self.state.borrow().account, peer) else {
                return false;
            };
            run.catch_up = catch_up;
            run.startup = !catch_up && sync.startup_peer.as_deref() == Some(peer);
            if sync.startup_peer.as_deref() == Some(peer) {
                sync.startup_peer.take();
            }
            sync.runs.insert(peer.into(), run);
        } else {
            sync.runs.entry(peer.into()).or_insert_with(|| Run {
                browsing: true,
                ..Default::default()
            });
        }
        true
    }

    pub(super) fn archive_entry(&self, peer: &str, alias: String, stamp: String) {
        if let Some(run) = self.archive_sync.borrow_mut().runs.get_mut(peer) {
            run.observe(alias, stamp);
        }
    }

    pub(super) fn missed_message(&self, peer: &str, message: &Message) -> bool {
        self.archive_sync
            .borrow()
            .runs
            .get(peer)
            .is_some_and(|run| {
                message
                    .aliases
                    .iter()
                    .any(|a| run.pending.get(a) == Some(&true))
            })
    }

    pub(super) fn startup_archive_item(&self, peer: &str, aliases: &[String]) -> bool {
        self.archive_sync.borrow().runs.get(peer).is_some_and(|run| {
            run.startup && self.history_pending.borrow().contains(peer)
                && aliases.iter().any(|alias| run.pending.contains_key(alias))
        })
    }

    pub(super) fn archive_saved(self: &Rc<Self>, peer: &str, aliases: &[String], saved: bool) {
        let mut sync = self.archive_sync.borrow_mut();
        let Some(run) = sync.runs.get_mut(peer) else {
            return;
        };
        for alias in aliases {
            if run.pending.remove(alias).is_some() && !saved {
                run.failed = true;
            }
        }
        if run.pending.is_empty()
            && let Some((before, complete, _)) = run.finished.take()
        {
            drop(sync);
            self.finish_history(peer.into(), before, complete, false);
        }
    }

    pub(super) fn finish_history(
        self: &Rc<Self>,
        peer: String,
        before: String,
        complete: bool,
        mut error: bool,
    ) {
        let mut sync = self.archive_sync.borrow_mut();
        let Some(run) = sync.runs.get_mut(&peer) else {
            return;
        };
        error |= run.failed;
        if !error && !run.pending.is_empty() {
            let started = Instant::now();
            run.finished = Some((before.clone(), complete, started));
            let weak = Rc::downgrade(self);
            let generation = self.generation.get();
            glib::timeout_add_local_once(Duration::from_secs(30), move || {
                let Some(ui) = weak.upgrade() else { return };
                let waiting = ui
                    .archive_sync
                    .borrow()
                    .runs
                    .get(&peer)
                    .and_then(|r| r.finished.as_ref())
                    .is_some_and(|f| f.2 == started);
                if generation == ui.generation.get() && waiting {
                    ui.finish_history(peer, before, complete, true);
                }
            });
            return;
        }
        if !complete && (before.is_empty() || !run.cursors.insert(before.clone())) {
            error = true;
        }
        let bridge =
            !error && !complete && !run.overlap && (run.previous.is_some() || run.floor.is_some());
        let continue_sync = bridge && run.catch_up;
        self.history_pending.borrow_mut().remove(&peer);
        if bridge {
            run.startup = false;
            self.history_pages
                .borrow_mut()
                .insert(peer.clone(), (before, false));
            // A scroll pauses here. Retain the gap and checkpoint until the next request.
        } else {
            let run = sync.runs.remove(&peer).unwrap();
            if !error {
                match run.commit(
                    &self.store,
                    &self.state.borrow().account,
                    &peer,
                    before,
                    complete,
                ) {
                    Ok(cursor) => {
                        self.history_pages.borrow_mut().insert(peer.clone(), cursor);
                    }
                    Err(_) => error = true,
                }
            }
            if error && (run.previous.is_some() || run.floor.is_some()) {
                self.history_pages.borrow_mut().remove(&peer);
            }
        }
        drop(sync);
        self.update_history_spinner();
        let search = self.pages.visible_child_name().as_deref() == Some("search")
            && !self.search.text().trim().is_empty();
        if error {
            if search {
                self.search_history_failed.borrow_mut().insert(peer.clone());
            } else if self.state.borrow().current().jid == peer {
                self.notice("Could not finish syncing history. Try Sync History again.");
            }
        }
        if continue_sync {
            self.request_history_page(&peer, true);
        }
        if search {
            self.load_search_matches();
        }
    }
}
