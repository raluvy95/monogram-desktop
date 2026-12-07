//! Scheduled messages: XMPP has no server queue, so a text message waits in a local journal and is
//! handed to the normal send queue when it falls due (mobile: `MonogramScheduledMessages`).
//! Text only; a due row is claimed first so a slow or failed hand-off retries after a back-off.
use crate::{storage::Store, ui::Ui};
use adw::prelude::*;
use gtk::glib;
use rusqlite::params;
use std::{cell::Cell, rc::Rc};

const RETRY_MIN: i64 = 5;
const RETRY_MAX: i64 = 5 * 60;
const MAX_BODY: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scheduled {
    pub id: i64,
    pub peer: String,
    pub body: String,
    /// JSON of the authored formatting, empty for plain text.
    pub formatting: String,
    pub due: i64,
    pub occurrence: i64,
    pub repeat: i64,
    pub attempts: i64,
}

/// Seconds to wait before handing an unfinished claim over again: 5 s doubling to 5 min.
pub fn backoff(attempts: i64) -> i64 {
    (RETRY_MIN << attempts.clamp(0, 6)).min(RETRY_MAX)
}

/// The next occurrence after `now`, skipping the ones missed while the app was closed.
pub fn next_due(previous: i64, period: i64, now: i64) -> i64 {
    let period = period.max(1);
    let next = previous + period;
    if next > now {
        return next;
    }
    next + ((now - next) / period + 1) * period
}

impl Store {
    pub(crate) fn init_scheduled(&self) -> rusqlite::Result<()> {
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS scheduled_messages(id INTEGER PRIMARY KEY AUTOINCREMENT,account TEXT NOT NULL,peer TEXT NOT NULL,body TEXT NOT NULL,formatting TEXT NOT NULL DEFAULT '',due INTEGER NOT NULL,occurrence INTEGER NOT NULL,repeat INTEGER NOT NULL DEFAULT 0,attempts INTEGER NOT NULL DEFAULT 0);CREATE INDEX IF NOT EXISTS scheduled_due ON scheduled_messages(account,due);",
        )
    }
    pub fn schedule_message(&self, owner: &str, peer: &str, body: &str, formatting: &str, due: i64, repeat: i64) -> rusqlite::Result<i64> {
        self.db.execute(
            "INSERT INTO scheduled_messages(account,peer,body,formatting,due,occurrence,repeat) VALUES(?,?,?,?,?,?,?)",
            params![owner, peer, body, formatting, due, due, repeat],
        )?;
        Ok(self.db.last_insert_rowid())
    }
    pub fn scheduled_messages(&self, owner: &str) -> rusqlite::Result<Vec<Scheduled>> {
        let mut query = self.db.prepare("SELECT id,peer,body,formatting,due,occurrence,repeat,attempts FROM scheduled_messages WHERE account=? ORDER BY occurrence,id")?;
        query.query_map([owner], row)?.collect()
    }
    pub fn cancel_scheduled(&self, owner: &str, id: i64) -> rusqlite::Result<()> {
        self.db.execute("DELETE FROM scheduled_messages WHERE account=? AND id=?", params![owner, id]).map(drop)
    }
    pub fn send_scheduled_now(&self, owner: &str, id: i64, now: i64) -> rusqlite::Result<()> {
        self.db.execute("UPDATE scheduled_messages SET due=? WHERE account=? AND id=?", params![now, owner, id]).map(drop)
    }
    /// Rows that are due. Each is pushed back by its retry delay, so it comes round again unless
    /// [`Store::complete_scheduled`] runs first.
    pub fn claim_due_scheduled(&self, owner: &str, now: i64) -> rusqlite::Result<Vec<Scheduled>> {
        let tx = rusqlite::Transaction::new_unchecked(&self.db, rusqlite::TransactionBehavior::Immediate)?;
        let due = {
            let mut query = tx.prepare("SELECT id,peer,body,formatting,due,occurrence,repeat,attempts FROM scheduled_messages WHERE account=? AND due<=? ORDER BY due,id LIMIT 20")?;
            query.query_map(params![owner, now], row)?.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for item in &due {
            tx.execute("UPDATE scheduled_messages SET due=?,attempts=attempts+1 WHERE id=?", params![now + backoff(item.attempts), item.id])?;
        }
        tx.commit()?;
        Ok(due)
    }
    /// The hand-off succeeded: drop a one-shot row, or move a repeating one to its next occurrence.
    pub fn complete_scheduled(&self, owner: &str, item: &Scheduled, now: i64) -> rusqlite::Result<()> {
        if item.repeat <= 0 {
            return self.cancel_scheduled(owner, item.id);
        }
        let next = next_due(item.occurrence, item.repeat, now);
        self.db
            .execute("UPDATE scheduled_messages SET due=?,occurrence=?,attempts=0 WHERE account=? AND id=?", params![next, next, owner, item.id])
            .map(drop)
    }
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Scheduled> {
    Ok(Scheduled { id: r.get(0)?, peer: r.get(1)?, body: r.get(2)?, formatting: r.get(3)?, due: r.get(4)?, occurrence: r.get(5)?, repeat: r.get(6)?, attempts: r.get(7)? })
}

fn now() -> i64 {
    glib::real_time() / 1_000_000
}

thread_local! {
    /// Set while a due message is queued, so the composer text and reply are left alone.
    static DISPATCHING: Cell<bool> = const { Cell::new(false) };
    static TICKING: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn dispatching() -> bool {
    DISPATCHING.with(Cell::get)
}

impl Ui {
    /// Starts the due-message check; it also runs once right away to catch up after a restart.
    pub(crate) fn start_scheduled_timer(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local(5, move || {
            let Some(ui) = weak.upgrade() else { return glib::ControlFlow::Break };
            ui.dispatch_scheduled();
            glib::ControlFlow::Continue
        });
    }

    fn dispatch_scheduled(self: &Rc<Self>) {
        let owner = self.state.borrow().account.clone();
        if owner.is_empty() || TICKING.with(|t| t.replace(true)) {
            return;
        }
        let ui = self.clone();
        glib::spawn_future_local(async move {
            let claim_owner = owner.clone();
            let due = Store::run(move |store| store.claim_due_scheduled(&claim_owner, now())).await.unwrap_or_default();
            for item in due {
                // Another account may have been opened while the claim was running.
                if ui.state.borrow().account != owner {
                    break;
                }
                if ui.queue_scheduled(&item) {
                    let (done_owner, done) = (owner.clone(), item.clone());
                    let _ = Store::run(move |store| store.complete_scheduled(&done_owner, &done, now())).await;
                }
            }
            TICKING.with(|t| t.set(false));
        });
    }

    /// Queues one due message in its own conversation without touching what is being typed.
    fn queue_scheduled(self: &Rc<Self>, item: &Scheduled) -> bool {
        let (previous, found) = {
            let state = self.state.borrow();
            (state.active.clone(), state.chats.iter().find(|chat| chat.jid == item.peer).map(|chat| chat.id.clone()))
        };
        let Some(target) = found else { return false };
        let formatting = serde_json::from_str::<crate::formatting::Markup>(&item.formatting).ok();
        self.state.borrow_mut().active = target;
        let reply = self.replying.replace(None);
        DISPATCHING.with(|d| d.set(true));
        let queued = self.queue_formatted_text(&item.body, formatting).is_some();
        DISPATCHING.with(|d| d.set(false));
        *self.replying.borrow_mut() = reply;
        if self.state.borrow().chats.iter().any(|chat| chat.id == previous) {
            self.state.borrow_mut().active = previous;
        }
        self.render_messages(true);
        queued
    }

    /// Right-click or long-press on the send button: schedule the text, or review what is waiting.
    pub(crate) fn install_send_menu(self: &Rc<Self>) {
        let popover = gtk::Popover::new();
        popover.set_parent(&self.send_button);
        popover.set_has_arrow(false);
        let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for (label, schedule) in [("Schedule Send…", true), ("Scheduled Messages", false)] {
            let button = gtk::Button::with_label(label);
            button.add_css_class("flat");
            let (weak, popover) = (Rc::downgrade(self), popover.clone());
            button.connect_clicked(move |_| {
                popover.popdown();
                if let Some(ui) = weak.upgrade() {
                    if schedule { ui.schedule_composer() } else { ui.show_scheduled() }
                }
            });
            column.append(&button);
        }
        popover.set_child(Some(&column));
        // A popover parented to the button must be released with it, or GTK warns on teardown.
        let held = popover.clone();
        self.send_button.connect_destroy(move |_| held.unparent());
        for gesture in [gtk::GestureClick::builder().button(3).build().upcast::<gtk::EventController>(), gtk::GestureLongPress::new().upcast()] {
            let popover = popover.clone();
            if let Some(click) = gesture.downcast_ref::<gtk::GestureClick>() {
                click.connect_pressed(move |_, _, _, _| popover.popup());
            } else if let Some(press) = gesture.downcast_ref::<gtk::GestureLongPress>() {
                press.connect_pressed(move |_, _, _| popover.popup());
            }
            self.send_button.add_controller(gesture);
        }
    }

    /// "Schedule send…": asks when, then keeps the composer text in the journal.
    pub(crate) fn schedule_composer(self: &Rc<Self>) {
        let value = self.composer_text();
        let owner = self.state.borrow().account.clone();
        if owner.is_empty() {
            self.notice("Sign in to an account to schedule messages");
            return;
        }
        if !self.attachments.borrow().is_empty() {
            self.notice("Scheduled messages can only contain text");
            return;
        }
        if value.trim().is_empty() {
            self.notice("Type a message to schedule");
            return;
        }
        if value.len() > MAX_BODY {
            self.notice("Message is too long");
            return;
        }
        let formatting = serde_json::to_string(&self.composer_formatting().trim().styled()).unwrap_or_default();
        let peer = self.state.borrow().current().jid.clone();
        let calendar = gtk::Calendar::new();
        let hour = gtk::SpinButton::with_range(0., 23., 1.);
        let minute = gtk::SpinButton::with_range(0., 59., 1.);
        for spin in [&hour, &minute] {
            spin.set_orientation(gtk::Orientation::Vertical);
            spin.set_wrap(true);
            spin.set_valign(gtk::Align::Center);
        }
        let soon = glib::DateTime::now_local().and_then(|t| t.add_minutes(10)).ok();
        if let Some(soon) = &soon {
            calendar.select_day(soon);
            hour.set_value(soon.hour() as f64);
            minute.set_value(soon.minute() as f64);
        }
        let repeat = adw::ComboRow::builder().title("Repeat").model(&gtk::StringList::new(&["Never", "Daily", "Weekly"])).build();
        let clock = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        clock.set_halign(gtk::Align::Center);
        let colon = gtk::Label::new(Some(":"));
        for widget in [hour.upcast_ref::<gtk::Widget>(), colon.upcast_ref(), minute.upcast_ref()] {
            clock.append(widget);
        }
        let group = adw::PreferencesGroup::new();
        group.add(&repeat);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        for margin in [page.clone().upcast::<gtk::Widget>()] {
            margin.set_margin_top(12);
            margin.set_margin_bottom(18);
            margin.set_margin_start(18);
            margin.set_margin_end(18);
        }
        page.append(&calendar);
        page.append(&clock);
        page.append(&group);
        let accept = gtk::Button::with_label("Schedule");
        accept.add_css_class("suggested-action");
        let header = adw::HeaderBar::new();
        header.set_show_end_title_buttons(false);
        header.pack_end(&accept);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&page));
        let dialog = adw::Dialog::builder().title("Schedule Message").child(&view).content_width(360).build();
        let ui = self.clone();
        let weak = dialog.downgrade();
        accept.connect_clicked(move |_| {
            let day = calendar.date();
            let Ok(at) = glib::DateTime::from_local(day.year(), day.month(), day.day_of_month(), hour.value() as i32, minute.value() as i32, 0.) else {
                return;
            };
            let due = at.to_unix();
            if due <= now() {
                ui.notice("Choose a time in the future");
                return;
            }
            let period = [0, 86_400, 7 * 86_400][repeat.selected().min(2) as usize];
            let (owner, peer, value, formatting) = (owner.clone(), peer.clone(), value.trim().to_owned(), formatting.clone());
            let ui = ui.clone();
            let weak = weak.clone();
            glib::spawn_future_local(async move {
                match Store::run(move |store| store.schedule_message(&owner, &peer, &value, &formatting, due, period)).await {
                    Ok(_) => {
                        ui.loading.set(true);
                        ui.composer.buffer().set_text("");
                        ui.loading.set(false);
                        ui.save_draft();
                        ui.notice("Message scheduled");
                        if let Some(dialog) = weak.upgrade() {
                            dialog.close();
                        }
                    }
                    Err(_) => ui.notice("The message could not be scheduled. Try again."),
                }
            });
        });
        dialog.present(Some(&self.window));
    }

    /// The journal for the open account, with "Send now" and "Cancel" on every row.
    pub(crate) fn show_scheduled(self: &Rc<Self>) {
        let owner = self.state.borrow().account.clone();
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        let empty = adw::StatusPage::builder().icon_name("alarm-symbolic").title("No Scheduled Messages").build();
        let stack = gtk::Stack::new();
        stack.add_named(&empty, Some("empty"));
        let scroll = gtk::ScrolledWindow::builder().child(&list).propagate_natural_height(true).max_content_height(420).build();
        list.set_margin_top(12);
        list.set_margin_bottom(12);
        list.set_margin_start(12);
        list.set_margin_end(12);
        stack.add_named(&scroll, Some("list"));
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&stack));
        let dialog = adw::Dialog::builder().title("Scheduled Messages").child(&view).content_width(420).build();
        refill(self.clone(), owner, list, stack);
        dialog.present(Some(&self.window));
    }
}

fn refill(ui: Rc<Ui>, owner: String, list: gtk::ListBox, stack: gtk::Stack) {
    glib::spawn_future_local(async move {
        let load = owner.clone();
        let items = Store::run(move |store| store.scheduled_messages(&load)).await.unwrap_or_default();
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }
        for item in &items {
            let when = glib::DateTime::from_unix_local(item.due.min(item.occurrence)).ok().and_then(|t| t.format("%c").ok()).map(|s| s.to_string()).unwrap_or_default();
            let repeat = match item.repeat {
                86_400 => " · daily",
                604_800 => " · weekly",
                _ => "",
            };
            let row = adw::ActionRow::builder().title(glib::markup_escape_text(item.body.lines().next().unwrap_or(""))).subtitle(glib::markup_escape_text(&format!("{} · {when}{repeat}", item.peer))).build();
            row.set_title_lines(1);
            let now_button = gtk::Button::from_icon_name("mail-send-symbolic");
            now_button.set_tooltip_text(Some("Send now"));
            let cancel = gtk::Button::from_icon_name("user-trash-symbolic");
            cancel.set_tooltip_text(Some("Cancel"));
            for button in [&now_button, &cancel] {
                button.add_css_class("flat");
                button.set_valign(gtk::Align::Center);
                row.add_suffix(button);
            }
            for (button, send) in [(now_button, true), (cancel, false)] {
                let (ui, owner, list, stack, id) = (ui.clone(), owner.clone(), list.clone(), stack.clone(), item.id);
                button.connect_clicked(move |_| {
                    let (ui, owner, list, stack) = (ui.clone(), owner.clone(), list.clone(), stack.clone());
                    glib::spawn_future_local(async move {
                        let change = owner.clone();
                        let _ = Store::run(move |store| if send { store.send_scheduled_now(&change, id, now()) } else { store.cancel_scheduled(&change, id) }).await;
                        if send {
                            ui.dispatch_scheduled();
                        }
                        refill(ui, owner, list, stack);
                    });
                });
            }
            list.append(&row);
        }
        stack.set_visible_child_name(if items.is_empty() { "empty" } else { "list" });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delay_doubles_and_stops_at_five_minutes() {
        assert_eq!([backoff(0), backoff(1), backoff(2)], [5, 10, 20]);
        assert_eq!(backoff(50), 300);
    }

    #[test]
    fn repeats_skip_the_occurrences_missed_while_closed() {
        assert_eq!(next_due(1000, 100, 1050), 1100);
        assert_eq!(next_due(1000, 100, 1450), 1500);
        assert_eq!(next_due(1000, 100, 1100), 1200);
    }

    #[test]
    fn a_due_message_is_claimed_once_then_retried_later_and_completed() {
        let store = Store::open(true).unwrap();
        store.db.execute("INSERT INTO accounts VALUES('me@x','{}')", []).unwrap();
        let id = store.schedule_message("me@x", "you@x", "hi", "", 100, 0).unwrap();
        assert!(store.claim_due_scheduled("me@x", 99).unwrap().is_empty());
        assert_eq!(store.claim_due_scheduled("me@x", 100).unwrap().len(), 1);
        assert!(store.claim_due_scheduled("me@x", 101).unwrap().is_empty(), "claimed rows wait for the back-off");
        let again = store.claim_due_scheduled("me@x", 105).unwrap();
        assert_eq!((again.len(), again[0].attempts), (1, 1));
        store.complete_scheduled("me@x", &again[0], 105).unwrap();
        assert!(store.scheduled_messages("me@x").unwrap().is_empty());
        assert_eq!(id, 1);
    }

    #[test]
    fn a_repeating_message_moves_to_its_next_occurrence_and_can_be_cancelled() {
        let store = Store::open(true).unwrap();
        store.schedule_message("me@x", "you@x", "daily", "", 1000, 86_400).unwrap();
        let item = store.claim_due_scheduled("me@x", 1000).unwrap().remove(0);
        store.complete_scheduled("me@x", &item, 1000).unwrap();
        let kept = store.scheduled_messages("me@x").unwrap();
        assert_eq!((kept[0].due, kept[0].attempts), (87_400, 0));
        store.cancel_scheduled("me@x", kept[0].id).unwrap();
        assert!(store.scheduled_messages("me@x").unwrap().is_empty());
    }
}
