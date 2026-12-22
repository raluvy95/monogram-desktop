use crate::{components::{overlay_meta, BubbleKind, FileCard, ForwardedBanner, MessageBubble, ReplyQuote}, model::*, ui::Ui, widgets::*};
#[path = "reactions_ui.rs"]
pub(crate) mod reactions_ui;
use adw::prelude::*;
use gtk::{gdk, glib};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};
const EDIT_MIN_CONTENT_HEIGHT: i32 = 24;
#[derive(Default)]
pub(crate) struct RenderedRows {
    scope: (String, String),
    rows: HashMap<String, RenderedRow>,
    dates: HashMap<String, gtk::ListBoxRow>,
    big_emoji: bool,
    group: bool,
    render_request: Option<ScrollTarget>,
    /// The serial whose rows are being prepared on a worker thread.
    preparing: Option<u64>,
    serial: u64,
    rendering: bool,
}
/// Three inactive, bounded viewports; detached media stops mapping/playback.
pub(crate) struct CachedTimeline {
    rendered: RenderedRows,
    order: Vec<gtk::ListBoxRow>,
    messages: Vec<Message>,
}

struct PreparedMessages {
    messages: Vec<Message>,
    days: Vec<String>,
    emoji_only: Vec<bool>,
    formatting:Vec<(crate::formatting::Display,crate::markdown::RichText,Option<crate::markdown::Document>)>,
    scope: (String, String),
    group: bool,
    serial: u64,
    generation: u64,
}
struct RenderedRow {
    message: Message,
    row: gtk::ListBoxRow,
    bubble: MessageBubble,
    status: gtk::Box,
    heading: gtk::Box,
    hats: crate::components::HatStrip,
    author: gtk::Label,
    avatar: Option<adw::Avatar>,
    reactions: reactions_ui::MessageReactions,
}
/// Show an author's hats next to their name. The name stops taking the spare width while hats
/// are there, so the hats sit beside it instead of at the far edge.
fn show_hats(strip: &crate::components::HatStrip, author: &gtk::Label, hats: &[crate::rooms::hats::Hat]) {
    strip.set_hats(hats);
    author.set_hexpand(hats.is_empty());
    strip.set_hexpand(!hats.is_empty());
}
impl Ui {
    /// The hats the room gives this message's author, if the room supports them and they are
    /// in it right now.
    pub(crate) fn hats_of(&self, m: &Message) -> Vec<crate::rooms::hats::Hat> {
        if !self.shows_hats() {
            return Vec::new();
        }
        let room = self.state.borrow().current().jid.clone();
        let rosters = self.room_rosters.borrow();
        let Some(people) = rosters.get(&room) else {
            return Vec::new();
        };
        people
            .iter()
            .find(|person| match (m.sender.is_empty(), person.jid.as_deref()) {
                // Both addresses are known: they have to be the same person. A nickname alone
                // proves nothing here, an old message may be from someone who used it before.
                (false, Some(jid)) => jid == m.sender,
                _ => crate::text_safety::display_nick(&person.nick, person.own) == m.author,
            })
            .map(|person| person.hats.clone())
            .unwrap_or_default()
    }
    /// The room's people changed: update the hats on the messages already on screen.
    pub(crate) fn refresh_message_hats(&self, room: &str) {
        if self.state.borrow().current().jid != room {
            return;
        }
        let rendered = self.rendered_rows.borrow();
        for row in rendered.rows.values() {
            show_hats(&row.hats, &row.author, &self.hats_of(&row.message));
        }
    }
}
fn message_focus(root: &gtk::Widget, emoji: Option<&str>) -> Option<gtk::Widget> {
    if let Some(emoji) = emoji {
        if root.has_css_class("reaction")
            && root
                .first_child()
                .and_then(|child| child.first_child())
                .and_downcast::<gtk::Label>()
                .is_some_and(|label| label.text() == emoji)
        {
            return Some(root.clone());
        }
    } else if root.has_css_class("message-text") && root.is_focusable() {
        return Some(root.clone());
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        if let Some(target) = message_focus(&widget, emoji) {
            return Some(target);
        }
    }
    None
}
fn same_content(a: &Message, b: &Message) -> bool {
    a.text == b.text
        && a.kind == b.kind
        && a.author == b.author
        && a.sender == b.sender
        && a.own == b.own
        && a.reply == b.reply
        && a.reply_id == b.reply_id
        && a.reply_to == b.reply_to
        && a.attachment == b.attachment
        && a.forwarded == b.forwarded
        && a.poll == b.poll
        && a.poll_tally == b.poll_tally
        && a.poll_closed_at == b.poll_closed_at
        && a.formatting == b.formatting
        && a.preview_spoilers == b.preview_spoilers
        && a.inline_emoji == b.inline_emoji
        && a.link_metadata == b.link_metadata
        && a.unavailable == b.unavailable
        && a.pinned == b.pinned
        && a.options == b.options
        && a.gif_index == b.gif_index
        && a.upload.as_ref().map(|u| (&u.uri, &u.name, &u.error))
            == b.upload.as_ref().map(|u| (&u.uri, &u.name, &u.error))
}
fn clustered(a: &Message, b: &Message, group: bool) -> bool {
    if action_body(a).is_some()
        || action_body(b).is_some()
        || a.own != b.own
        || group && a.sender != b.sender
        || a.unavailable != b.unavailable
        || a.forwarded != b.forwarded
        || !a.unread && b.unread
    {
        return false;
    }
    match (
        chrono::DateTime::parse_from_rfc3339(&a.timestamp),
        chrono::DateTime::parse_from_rfc3339(&b.timestamp),
    ) {
        (Ok(a), Ok(b)) => {
            let (a, b) = (
                a.with_timezone(&chrono::Local),
                b.with_timezone(&chrono::Local),
            );
            a.date_naive() == b.date_naive() && (b - a).num_seconds().abs() <= 300
        }
        _ => a.timestamp.is_empty() && b.timestamp.is_empty() && a.time == b.time,
    }
}
fn cluster_style(row: &RenderedRow, previous: bool, next: bool, group: bool) {
    if row.bubble.has_css_class("action-pill") {
        row.heading.set_visible(false);
        return;
    }
    for (class, enabled) in [("cluster-previous", previous), ("cluster-next", next)] {
        if enabled {
            row.bubble.add_css_class(class);
        } else {
            row.bubble.remove_css_class(class);
        }
    }
    if next {
        row.row.add_css_class("cluster-next");
    } else {
        row.row.remove_css_class("cluster-next");
    }
    row.heading
        .set_visible(group && !row.message.own && !previous
            && !row.bubble.has_css_class("media-bubble") && !row.bubble.has_css_class("sticker-bubble")
            || row.message.pinned);
    if let Some(avatar) = row.avatar.as_ref() {
        avatar.set_visible(!next);
    }
}
// Action commands change presentation only; original bodies remain copyable and encrypted as sent.
fn action_body(message: &Message) -> Option<&str> {
    if message.kind != "text"
        || message.unavailable
        || message.attachment.is_some()
        || message.upload.is_some()
        || message.forwarded.is_some()
    {
        return None;
    }
    ["/me ", "/you ", "/nar "]
        .iter()
        .find_map(|prefix| message.text.strip_prefix(prefix))
}

fn action_presentation(message: &Message, chat: &Chat, owner: &str) -> Option<String> {
    let body = action_body(message)?;
    Some(if message.text.starts_with("/nar ") {
        body.to_owned()
    } else if message.text.starts_with("/you ") {
        format!("* you {body}")
    } else {
        format!("* {} {body}", action_actor(message, chat, owner))
    })
}

fn action_actor(message: &Message, chat: &Chat, owner: &str) -> String {
    let actor = if message.own && chat.group {
        chat.room_nick.as_deref().unwrap_or(&message.author)
    } else if message.own {
        owner
            .split_once('@')
            .map(|(name, _)| name)
            .unwrap_or(&message.author)
    } else if chat.group {
        &message.author
    } else {
        &chat.name
    };
    actor.replace(['\n', '\r'], " ")
}
/// The ordinary lock of an encrypted message that was sent without some room members, in the
/// theme's accent colour (blue by default) so it stands out.
fn partial_lock(m: &Message) -> gtk::Image {
    let lock = gtk::Image::from_icon_name("channel-secure-symbolic");
    lock.set_pixel_size(11);
    lock.add_css_class("message-partial-lock");
    lock.add_css_class("accent");
    let tooltip = format!("{} with problems. See Message Details", m.mode().name());
    lock.set_tooltip_text(Some(&tooltip));
    lock.update_property(&[gtk::accessible::Property::Label(&tooltip)]);
    lock
}
fn message_status(meta: &gtk::Box, m: &Message) {
    clear(meta);
    if m.own && m.encrypted && !m.skipped_members.is_empty() {
        meta.append(&partial_lock(m));
    } else if m.encrypted
        && (!m.own
            || !matches!(
                m.delivery.as_str(),
                "uploading"
                    | "sending"
                    | "waiting-upload"
                    | "preparing-encryption"
                    | "queued"
                    | "failed"
                    | "uncertain"
            ))
    {
        let image = gtk::Image::from_icon_name("channel-secure-symbolic");
        image.set_pixel_size(11);
        image.set_tooltip_text(Some(m.mode().name()));
        meta.append(&image);
    }
    if m.edited {
        meta.append(&label("edited", ""));
    }
    meta.append(&label(&m.time, ""));
    if m.own {
        match m.delivery.as_str() {
            "uploading" | "sending" | "waiting-upload" | "preparing-encryption" | "queued" => {
                let spinner = gtk::Spinner::new();
                spinner.add_css_class("message-status-spinner");
                spinner.set_spinning(true);
                spinner.set_tooltip_text(Some(match m.delivery.as_str() {
                    "uploading" | "waiting-upload" => "Uploading",
                    "preparing-encryption" => "Preparing encryption",
                    "queued" => "Queued",
                    _ => "Sending",
                }));
                meta.append(&spinner);
            }
            "failed" | "uncertain" => {
                let image = gtk::Image::from_icon_name("dialog-warning-symbolic");
                image.set_pixel_size(12);
                let see_details = !m.failure_reason.is_empty();
                image.set_tooltip_text(Some(match (m.delivery == "failed", see_details) {
                    (true, true) => "Send failed. See Message Details",
                    (true, false) => "Send failed",
                    (false, true) => "Delivery uncertain. See Message Details",
                    (false, false) => "Delivery uncertain",
                }));
                meta.append(&image);
            }
            status => {
                let read = status == "read";
                let title = if read {
                    "Read"
                } else if status == "delivered" {
                    "Delivered"
                } else {
                    "Sent"
                };
                if read {
                    let checks = gtk::Overlay::new();
                    checks.add_css_class("message-status-check");
                    checks.add_css_class("read");
                    let first = gtk::Image::from_icon_name("object-select-symbolic");
                    first.set_pixel_size(12);
                    first.set_halign(gtk::Align::Start);
                    checks.set_child(Some(&first));
                    let second = gtk::Image::from_icon_name("object-select-symbolic");
                    second.set_pixel_size(12);
                    second.set_halign(gtk::Align::Start);
                    second.set_margin_start(8);
                    checks.add_overlay(&second);
                    checks.set_tooltip_text(Some(title));
                    checks.update_property(&[gtk::accessible::Property::Label(title)]);
                    meta.append(&checks);
                } else {
                    let check = gtk::Image::from_icon_name("object-select-symbolic");
                    check.set_pixel_size(12);
                    check.add_css_class("message-status-check");
                    check.add_css_class("sent");
                    check.set_tooltip_text(Some(title));
                    check.update_property(&[gtk::accessible::Property::Label(title)]);
                    meta.append(&check);
                }
            }
        }
    }
    if let Some(parent) = meta.parent() {
        if let Some(text) = parent.parent().and_downcast::<MessageText>() {
            text.refresh_shape();
        }
        parent.queue_resize();
    }
}
fn local_day(message: &Message) -> String {
    chrono::DateTime::parse_from_rfc3339(&message.timestamp)
        .map(|date| {
            date.with_timezone(&chrono::Local)
                .format("%Y-%m-%d")
                .to_string()
        })
        .unwrap_or_else(|_| "Today".into())
}
#[derive(Clone, Debug)]
pub enum ScrollTarget {
    Bottom,
    Message(String),
    Position {
        value: f64,
        anchor: Option<(String, f64)>,
    },
}
impl Ui {
    pub(crate) fn rendering_messages(&self) -> bool {
        self.rendered_rows.borrow().rendering
    }
    fn update_cached_row(
        self: &Rc<Self>,
        row: &mut RenderedRow,
        message: &Message,
        previous: bool,
        next: bool,
        group: bool,
    ) {
        if row.message.delivery != message.delivery
            || row.message.time != message.time
            || row.message.edited != message.edited
            || row.message.encrypted != message.encrypted
            || row.message.encryption_mode != message.encryption_mode
            || row.message.skipped_members != message.skipped_members
            || row.message.failure_reason != message.failure_reason
        {
            message_status(&row.status, message);
        }
        if row.message.reactions != message.reactions
            || row.message.my_reactions != message.my_reactions
        {
            row.reactions.update(self, message);
        }
        row.message = message.clone();
        cluster_style(row, previous, next, group);
        if self
            .history_window
            .highlighted
            .borrow()
            .as_ref()
            .is_some_and(|(id, _)| id == &message.id)
        {
            row.bubble.add_css_class("reply-target");
        } else {
            row.bubble.remove_css_class("reply-target");
        }
    }
    // Reaction/count/status changes reuse the allocated body and never start a history render.
    fn update_cached_rows(self: &Rc<Self>) -> bool {
        let (messages, group) = {
            let state = self.state.borrow();
            let chat = state.current();
            let rows = self.rendered_rows.borrow();
            if rows.rendering
                || rows.render_request.is_some()
                || rows.rows.is_empty()
                || rows.scope != (state.account.clone(), chat.jid.clone())
                || rows.group != chat.group
                || rows.big_emoji != self.big_emoji.get()
            {
                return false;
            }
            (
                crate::media_caption::display_messages(&chat.messages)
                    .into_iter()
                    .filter(|message| !message.retracted)
                    .collect::<Vec<_>>(),
                chat.group,
            )
        };
        let mut rendered = self.rendered_rows.borrow_mut();
        let mut previous_index = -1;
        if messages.len() != rendered.rows.len()
            || messages.iter().any(|message| {
                let Some(row) = rendered.rows.get(&message.id) else {
                    return true;
                };
                let index = row.row.index();
                let changed = index <= previous_index
                    || !same_content(&row.message, message)
                    || row.message.timestamp != message.timestamp
                    || row.message.action != message.action
                    || row.message.poll_source != message.poll_source
                    || row.message.poll_fallback != message.poll_fallback;
                previous_index = index;
                changed
            })
        {
            return false;
        }
        let position = self.capture_scroll_position();
        for (index, message) in messages.iter().enumerate() {
            let previous = index > 0 && clustered(&messages[index - 1], message, group);
            let next = messages
                .get(index + 1)
                .is_some_and(|next| clustered(message, next, group));
            self.update_cached_row(
                rendered.rows.get_mut(&message.id).unwrap(),
                message,
                previous,
                next,
                group,
            );
        }
        drop(rendered);
        self.update_selection();
        self.queue_message_scroll(position);
        true
    }
    pub(crate) fn invalidate_link_preview_rows(self: &Rc<Self>) {
        self.recent_timelines.borrow_mut().clear();
        self.rendered_rows.borrow_mut().rows.clear();
        self.render_messages(false);
    }

    pub(crate) fn refresh_link_preview_rows(self: &Rc<Self>, url: &str) {
        let ids: Vec<_> = self
            .state
            .borrow()
            .current()
            .messages
            .iter()
            .filter(|message| crate::link_previews::candidate(message).as_deref() == Some(url))
            .map(|message| message.id.clone())
            .collect();
        if ids.is_empty() {
            return;
        }
        for id in ids {
            self.rendered_rows.borrow_mut().rows.remove(&id);
        }
        self.render_messages(false);
    }

    pub(crate) fn switch_cached_timeline(self: &Rc<Self>, id: &str, newest: bool) {
        let state = self.state.borrow();
        let scope = (state.account.clone(), state.chats.iter().find(|chat| chat.id == id).unwrap().jid.clone());
        let mut cache = self.recent_timelines.borrow_mut();
        cache.retain(|view| view.rendered.scope.0 == scope.0);
        let next = cache.iter().position(|view| view.rendered.scope == scope).and_then(|index| cache.remove(index));
        let serial = self.rendered_rows.borrow().serial.wrapping_add(1);
        let previous = std::mem::take(&mut *self.rendered_rows.borrow_mut());
        let mut order = Vec::new();
        while let Some(child) = self.timeline.first_child() {
            self.timeline.remove(&child);
            if let Ok(row) = child.downcast::<gtk::ListBoxRow>() { order.push(row); }
        }
        if previous.scope == (state.account.clone(), state.current().jid.clone())
            && previous.scope != scope && !previous.rendering && !previous.rows.is_empty()
            && previous.rows.len() <= crate::history_window::PAGE as usize * 2
            && newest && state.current().messages.len() <= crate::history_window::PAGE as usize * 2
        {
            cache.push_front(CachedTimeline { rendered: previous, order, messages: state.current().messages.clone() });
            cache.truncate(3);
        }
        drop(state);
        self.bubbles.borrow_mut().clear();
        if let Some(mut view) = next {
            view.rendered.serial = serial;
            view.rendered.render_request = None;
            for row in &view.order { self.timeline.append(row); }
            for (id, row) in &view.rendered.rows {
                self.bubbles.borrow_mut().insert(id.clone(), row.bubble.clone().upcast());
            }
            let mut state = self.state.borrow_mut();
            let chat = state.chats.iter_mut().find(|chat| chat.id == id).unwrap();
            // Keep newer updates received while this viewport was inactive.
            for message in std::mem::take(&mut chat.messages) {
                if let Some(old) = view.messages.iter_mut().find(|old| old.id == message.id) { *old = message; }
                else { view.messages.push(message); }
            }
            view.messages.sort_by(|a, b| a.order_key().cmp(&b.order_key()));
            chat.messages = view.messages;
            self.rendered_rows.replace(view.rendered);
            self.timeline.set_opacity(1.);
            self.queue_message_scroll(ScrollTarget::Bottom);
        } else {
            self.rendered_rows.borrow_mut().serial = serial;
            // Allocate in frame-sized batches, but expose only the final positioned viewport.
            self.timeline.set_opacity(0.);
        }
    }

    pub fn render_messages(self: &Rc<Self>, bottom: bool) {
        if !bottom && self.update_cached_rows() {
            return;
        }
        if bottom && !self.history_window.newest() && !self.state.borrow().account.is_empty() {
            self.load_timeline(None);
            return;
        }
        let position = if bottom {
            ScrollTarget::Bottom
        } else {
            self.capture_scroll_position()
        };
        let mut rows = self.rendered_rows.borrow_mut();
        // Superseding a preparation that is still running would throw it away. During a history
        // sync the next request always arrives first, so no rows would ever be shown.
        if rows.preparing != Some(rows.serial) {
            rows.serial = rows.serial.wrapping_add(1);
        }
        rows.rendering = true;
        let scheduled = rows.render_request.is_some();
        if !scheduled || bottom {
            rows.render_request = Some(position);
        }
        drop(rows);
        if !scheduled {
            let weak = Rc::downgrade(self);
            self.scroll.add_tick_callback(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    let target = {
                        let mut rows = ui.rendered_rows.borrow_mut();
                        if rows.render_request.is_some() && rows.preparing == Some(rows.serial) {
                            return glib::ControlFlow::Continue;
                        }
                        rows.render_request.take()
                    };
                    if let Some(target) = target {
                        ui.render_messages_at(target);
                    }
                }
                glib::ControlFlow::Break
            });
        }
    }
    pub fn render_messages_at(self: &Rc<Self>, position: ScrollTarget) {
        let serial = {
            let mut rendered = self.rendered_rows.borrow_mut();
            rendered.render_request.take();
            rendered.serial = rendered.serial.wrapping_add(1);
            rendered.rendering = true;
            rendered.preparing = Some(rendered.serial);
            rendered.serial
        };
        if let ScrollTarget::Message(id) = &position {
            self.history_window.jump.replace(Some(id.clone()));
        }
        self.update_history_spinner();
        let state = self.state.borrow();
        let messages = state.current().messages.clone();
        let group = state.current().group;
        let scope = (state.account.clone(), state.current().jid.clone());
        drop(state);
        let generation = self.generation.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let planned = gtk::gio::spawn_blocking(move || {
                let messages: Vec<_> = crate::media_caption::display_messages(&messages)
                    .into_iter()
                    .filter(|message| !message.retracted)
                    .collect();
                let days = messages.iter().map(local_day).collect();
                let emoji_only = messages
                    .iter()
                    .map(|message| {
                        message.kind == "text"
                            && !message.unavailable
                            && message.attachment.is_none()
                            && crate::emoji_completion::only_emojis(&message.text)
                    })
                    .collect();
                let formatting:Vec<_>=messages.iter().map(|m|{let(d,r)=crate::formatting_ui::display(m);(d,r,crate::formatting_ui::article(m))}).collect();
                PreparedMessages {
                    messages,
                    days,
                    emoji_only,
                    formatting,
                    scope,
                    group,
                    serial,
                    generation,
                }
            })
            .await;
            if let Some(ui) = weak.upgrade() {
                {
                    let mut rendered = ui.rendered_rows.borrow_mut();
                    if rendered.preparing == Some(serial) {
                        rendered.preparing = None;
                    }
                }
                if let Ok(planned) = planned {
                    ui.apply_message_batch(Rc::new(planned), position);
                } else if ui.rendered_rows.borrow().serial == serial {
                    ui.rendered_rows.borrow_mut().rendering = false;
                    ui.update_history_spinner();
                    ui.notice("Messages could not be prepared");
                }
            }
        });
    }
    fn apply_message_batch(self: &Rc<Self>, planned: Rc<PreparedMessages>, position: ScrollTarget) {
        if self.generation.get() != planned.generation
            || self.rendered_rows.borrow().serial != planned.serial
        {
            return;
        }
        let state = self.state.borrow();
        if state.account != planned.scope.0 || state.current().jid != planned.scope.1 {
            return;
        }
        drop(state);
        let started = std::time::Instant::now();
        let messages = &planned.messages;
        let group = planned.group;
        let scope = planned.scope.clone();
        if self.rendered_rows.borrow().scope != scope {
            self.timeline.set_opacity(0.);
            self.recent_timelines.borrow_mut().retain(|view| view.rendered.scope.0 == scope.0);
        }
        self.bubbles.borrow_mut().clear();
        let mut rendered = self.rendered_rows.borrow_mut();
        let big_emoji = self.big_emoji.get();
        if rendered.scope != scope || rendered.big_emoji != big_emoji || rendered.group != group {
            *rendered = RenderedRows {
                scope,
                big_emoji,
                group,
                serial: planned.serial,
                rendering: true,
                render_request: rendered.render_request.take(),
                ..Default::default()
            };
        }
        let ids: HashSet<_> = messages.iter().map(|message| message.id.as_str()).collect();
        rendered.rows.retain(|id, _| ids.contains(id.as_str()));
        let mut order = Vec::new();
        let mut days = HashSet::new();
        let mut last = String::new();
        let mut created = 0;
        let mut pending = false;
        for (index, m) in messages.iter().enumerate() {
            let day = planned.days[index].clone();
            if day != last {
                let row = rendered.dates.entry(day.clone()).or_insert_with(|| {
                    let pill = label(&day, "date-pill");
                    pill.set_halign(gtk::Align::Center);
                    pill.set_hexpand(false);
                    gtk::ListBoxRow::builder()
                        .selectable(false)
                        .activatable(false)
                        .child(&pill)
                        .build()
                });
                order.push(row.clone());
                days.insert(day.clone());
                last = day;
            }
            let previous = index > 0 && clustered(&messages[index - 1], m, group);
            let next = messages
                .get(index + 1)
                .is_some_and(|next| clustered(m, next, group));
            if let Some(row) = rendered
                .rows
                .get_mut(&m.id)
                .filter(|row| same_content(&row.message, m))
            {
                self.update_cached_row(row, m, previous, next, group);
                self.bubbles
                    .borrow_mut()
                    .insert(m.id.clone(), row.bubble.clone().upcast());
                order.push(row.row.clone());
                continue;
            }
            if created >= 2 || created > 0 && started.elapsed() >= Duration::from_millis(4) {
                pending = true;
                if let Some(row) = rendered.rows.get(&m.id) {
                    order.push(row.row.clone());
                    self.bubbles
                        .borrow_mut()
                        .insert(m.id.clone(), row.bubble.clone().upcast());
                }
                continue;
            }
            created += 1;
            let row_started = std::time::Instant::now();
            let displaced = rendered.rows.remove(&m.id);
            let focused = gtk::prelude::GtkWindowExt::focus(&self.window).filter(|focus| {
                displaced
                    .as_ref()
                    .is_some_and(|old| focus == &old.row || focus.is_ancestor(&old.row))
            });
            let focused_emoji = focused
                .as_ref()
                .filter(|focus| focus.has_css_class("reaction"))
                .and_then(|focus| focus.first_child())
                .and_then(|child| child.first_child())
                .and_downcast::<gtk::Label>()
                .map(|label| label.text().to_string());
            if focused.is_some() {
                // Detaching a focused row otherwise focuses the date separator and scrolls to it.
                gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
            }
            let action = {
                let state = self.state.borrow();
                action_presentation(m, state.current(), &state.account)
            };
            let outer = bx(false, 8);
            outer.set_valign(gtk::Align::Start);
            outer.set_vexpand(false);
            outer.set_halign(gtk::Align::Fill);
            outer.set_hexpand(true);
            let mut avatar = None;
            if group && !m.own && action.is_none() {
                let a = self.chat_avatar(
                    &Chat {
                        name: m.author.clone(),
                        jid: m.sender.clone(),
                        group: true,
                        color: "purple".into(),
                        ..Default::default()
                    },
                    26,
                );
                a.set_valign(gtk::Align::End);
                let slot = bx(false, 0);
                slot.set_width_request(26);
                slot.set_valign(gtk::Align::End);
                slot.append(&self.profile_button(&a,&m.sender,&m.author));
                outer.append(&slot);
                avatar = Some(a);
            }
            let sticker = m.attachment.as_ref().is_some_and(|file| file.sticker)||m.upload.as_ref().is_some_and(|draft|draft.sticker);
            let media = m
                .attachment
                .as_ref()
                .is_some_and(|file| file.media_candidate()) || crate::upload_ui::pending_media(&m).is_some();
            let bubble = MessageBubble::new(if action.is_some() {
                BubbleKind::Action
            } else if sticker {
                BubbleKind::Sticker
            } else if media {
                BubbleKind::Media
            } else {
                BubbleKind::Text
            });
            bubble.set_own(m.own);
            bubble.set_emoji_only(planned.emoji_only[index]);
            bubble.set_document((m.attachment.is_some() || m.upload.is_some()) && !media && !sticker);
            bubble.set_highlighted(
                self.history_window
                    .highlighted
                    .borrow()
                    .as_ref()
                    .is_some_and(|(id, _)| id == &m.id),
            );
            let heading = bx(false, 6);
            heading.set_margin_bottom(6);
            let author = text(&m.author, "message-author");
            author.set_visible(!media && !sticker);
            author.set_hexpand(true);
            author.set_valign(gtk::Align::Center);
            author.set_ellipsize(gtk::pango::EllipsizeMode::End);
            if m.pinned {
                heading.append(&gtk::Image::from_icon_name("view-pin-symbolic"))
            }
            if !m.sender.is_empty() {
                let profile = self.profile_button(&author, &m.sender, &m.author);
                profile.add_css_class("message-author-target");
                let name = author.downgrade();
                profile.connect_state_flags_changed(move |button, _| {
                    if let Some(name) = name.upgrade() {
                        let attrs = name.attributes().and_then(|attrs| attrs.copy()).unwrap_or_default();
                        let underline = if button.state_flags().intersects(gtk::StateFlags::PRELIGHT | gtk::StateFlags::FOCUS_VISIBLE) {
                            gtk::pango::Underline::Single
                        } else { gtk::pango::Underline::None };
                        attrs.change(gtk::pango::AttrInt::new_underline(underline));
                        name.set_attributes(Some(&attrs));
                    }
                });
                heading.append(&profile);
            } else {
                heading.append(&author);
            }
            let hats = crate::components::HatStrip::new();
            hats.set_halign(gtk::Align::Start);
            hats.set_valign(gtk::Align::Center);
            heading.append(&hats);
            show_hats(&hats, &author, &self.hats_of(m));
            let meta = bx(false, 4);
            meta.add_css_class("message-meta");
            meta.set_valign(gtk::Align::Center);
            message_status(&meta, m);
            bubble.append(&heading);
            if let Some(attribution) = m.forwarded.clone() {
                let weak = Rc::downgrade(self);
                let name = attribution.name.clone();
                bubble.append(&ForwardedBanner::new(&name, move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.forwarded_details(&attribution);
                    }
                }));
            }
            if !m.reply.is_empty() || !m.reply_id.is_empty() {
                let (reply_author, quote) = m.reply.split_once(" · ").unwrap_or((
                    if m.reply_to == self.state.borrow().account {
                        "You"
                    } else {
                        "Reply"
                    },
                    &m.reply,
                ));
                let reply = ReplyQuote::new(reply_author, quote);
                // Measure the quote at the width left by its thumbnail.
                crate::reply_preview_ui::attach(self, m, reply.grid());
                let weak = Rc::downgrade(self);
                let target = m.reply_id.clone();
                let author = m.reply_to.clone();
                let snippet = m
                    .reply
                    .split_once(" · ")
                    .map(|(_, v)| v)
                    .unwrap_or("")
                    .to_string();
                reply.connect_clicked(move |_| {
                    if let Some(ui) = weak.upgrade() {
                        let state = ui.state.borrow();
                        let chat = state.current();
                        let id = if !state.account.is_empty() {
                            ui.store
                                .resolve_reply(&state.account, &chat.jid, &author, &target)
                                .filter(|m| !m.retracted)
                                .map(|m| m.id)
                        } else {
                            chat.messages
                                .iter()
                                .find(|m| {
                                    !target.is_empty() && m.id == target
                                        || target.is_empty()
                                            && !snippet.is_empty()
                                            && m.text.starts_with(&snippet)
                                })
                                .map(|m| m.id.clone())
                        };
                        drop(state);
                        if let Some(id) = id {
                            ui.highlight(&id)
                        } else {
                            ui.notice("Original message is unavailable")
                        }
                    }
                });
                bubble.append(&reply)
            }
            if m.kind == "photo" {
                let picture = AspectImage::new(&asset("landscape.svg"));
                picture.set_margin_bottom(9);
                picture.set_widget_name(&m.id);
                let click = gtk::GestureClick::new();
                let weak = Rc::downgrade(self);
                let source = picture.downgrade();
                click.connect_released(move |_, _, _, _| {
                    if let (Some(ui), Some(source)) = (weak.upgrade(), source.upgrade()) {
                        ui.media_viewer(Some(source.upcast()))
                    }
                });
                picture.add_controller(click);
                bubble.append(&picture)
            }
            match m.kind.as_str() {
                _ if action.is_some() => {
                    let presented=action.as_ref().unwrap();
                    let body=action_body(m).unwrap();
                    let original=crate::formatting_ui::model(m);
                    let rich=original.slice(m.text.chars().count()-body.chars().count(),m.text.chars().count()).and_then(|content|content.in_body(presented,presented.chars().count()-body.chars().count())).map(|formatting|crate::formatting_ui::display(&Message{text:presented.clone(),formatting:Some(formatting),..Default::default()}).1).unwrap_or_else(||crate::markdown::RichText::plain(presented));
                    let label = wrap(&rich.text, "message-text");
                    crate::formatting_ui::FormattedLabel::new(&label,rich);
                    label.set_justify(gtk::Justification::Center);
                    label.set_selectable(true);
                    bubble.append(&label);
                    bubble.set_tooltip_text(Some(&format!("{} · {}", m.time, m.delivery)));
                }
                "poll" if m.poll.is_some() => {
                    bubble.append(&self.poll_content(&m));
                }
                "poll" => {
                    bubble.append(&wrap(&m.text, "heading"));
                    bubble.append(&text("Public poll · choose one", "caption dim-label"));
                    let options = if m.options.is_empty() {
                        vec![
                            ("The café by the park".into(), 5),
                            ("Somewhere with a view".into(), 3),
                            ("Let's stay in".into(), 1),
                        ]
                    } else {
                        m.options.clone()
                    };
                    let mut first: Option<gtk::ToggleButton> = None;
                    let count = options.iter().map(|(_, n)| *n).sum::<u32>();
                    for (title, count) in options {
                        let b = gtk::ToggleButton::new();
                        b.add_css_class("poll-answer");
                        b.set_margin_top(6);
                        let answer = bx(false, 16);
                        let l = wrap(&title, "");
                        l.set_hexpand(true);
                        answer.append(&l);
                        answer.append(&label(&count.to_string(), ""));
                        b.set_child(Some(&answer));
                        if let Some(ref first) = first {
                            b.set_group(Some(first))
                        } else {
                            first = Some(b.clone())
                        }
                        let weak = Rc::downgrade(self);
                        b.connect_toggled(move |b| {
                            if b.is_active() {
                                if let Some(ui) = weak.upgrade() {
                                    ui.notice("Vote updated locally")
                                }
                            }
                        });
                        bubble.append(&b)
                    }
                    let l = text(&format!("{count} votes"), "caption dim-label");
                    l.set_margin_top(6);
                    bubble.append(&l)
                }
                "file" if m.upload.is_some() && media => {
                    let content=self.media_upload_content(&m);
                    if sticker || m.text.is_empty() {
                        bubble.append(&overlay_meta(&content, &meta));
                    } else {
                        bubble.append(&content);
                        let body=wrap(&m.text,"message-text");
                        body.set_max_width_chars(1);
                        let caption=MessageText::with_rich(&body,&meta,planned.formatting[index].1.clone());
                        caption.add_css_class("media-caption");
                        caption.set_orientation(gtk::Orientation::Vertical);
                        caption.set_margin_start(11); caption.set_margin_end(11);
                        caption.set_margin_top(8); caption.set_margin_bottom(5);
                        bubble.append(&caption);
                    }
                }
                "file" if m.upload.is_some() || m.attachment.is_some() => {
                    let (attachment,spoiler_button) = if m.upload.is_some() {
                        (self.upload_content(&m).upcast::<gtk::Widget>(), None)
                    } else {
                        crate::formatting_ui::hidden_media(&self.attachment_content(&m),crate::formatting_ui::model(&m).spoiler)
                    };
                    if sticker || media && m.text.is_empty() && m.upload.is_none() {
                        bubble.append(&overlay_meta(&attachment, &meta));
                    } else {
                        bubble.append(&attachment);
                    }
                    if !m.text.is_empty() {
                        let body = wrap(&m.text, "message-text");
                        if media {
                            // Let the media set the bubble width; wrap to its allocation.
                            body.set_max_width_chars(1);
                        }
                        let caption = MessageText::with_rich(&body, &meta,planned.formatting[index].1.clone());
                        if let (Some(button),Some(state))=(spoiler_button.as_ref(),caption.formatted_state()){
                            let weak=Rc::downgrade(&state);button.connect_clicked(move|_|{if let Some(state)=weak.upgrade(){state.reveal_all();}});
                            let button=button.downgrade();state.on_reveal(move||{if let Some(button)=button.upgrade(){if button.is_visible(){button.emit_clicked();}}});
                        }
                        caption.add_css_class("media-caption");
                        if media {
                            caption.set_orientation(gtk::Orientation::Vertical);
                        }
                        caption.set_margin_start(if media { 11 } else { 9 });
                        caption.set_margin_end(if media { 11 } else { 9 });
                        caption.set_margin_top(if media { 8 } else { 5 });
                        caption.set_margin_bottom(if media { 5 } else { 4 });
                        bubble.append(&caption);
                    }
                }
                "file" => {
                    let file = FileCard::new(
                        "application-pdf-symbolic",
                        if m.own { &m.text } else { "Desktop notes.pdf" },
                        "Local file preview",
                    );
                    bubble.append(&file);
                    if !m.own {
                        bubble.append(&wrap(&m.text, ""))
                    }
                }
                "gif" => {
                    let gif = AnimatedImage::new(m.gif_index);
                    gif.constrain_width(220);
                    bubble.append(&gif)
                }
                "sticker" => bubble.append(&label(&m.text, "large-emoji")),
                "payment" => {
                    let card = bx(true, 5);
                    card.add_css_class("payment-card");
                    card.append(&label("MONERO REQUEST", "caption"));
                    card.append(&label(&m.text, "title-1"));
                    card.append(&label("Payment preview · no funds involved", "caption"));
                    bubble.append(&card)
                }
                "location" => {
                    let tile = bx(true, 8);
                    margins(&tile, 16);
                    let image = gtk::Image::from_icon_name("mark-location-symbolic");
                    image.set_pixel_size(40);
                    tile.append(&image);
                    tile.append(&label("Riverside Park", "heading"));
                    tile.append(&label("Location preview", "caption dim-label"));
                    bubble.append(&tile)
                }
                _ if !m.text.is_empty() => {
                    let css = if self.big_emoji.get()
                        && planned.emoji_only[index]
                        && m.text.chars().count() < 5
                    {
                        // Exactly one emoji is drawn at the size of its animation, bundled or not.
                        if crate::emoji_completion::catalog_entry(m.text.trim()).is_some() {
                            "single-emoji"
                        } else {
                            "large-emoji"
                        }
                    } else {
                        "message-text"
                    };
                    let (display,rich,article)=&planned.formatting[index];
                    if let Some(document)=article {
                        bubble.append(&crate::formatting_ui::article_widget(&document,&meta));
                    } else {
                        let preview=self.link_preview_for_message(&m);
                        // Exactly one bundled emoji and nothing else: play its Noto animation.
                        // Anything else (more emoji, text, links, formatting, custom emoji,
                        // emoji outside the packs) keeps the ordinary rendering below.
                        let animation=(css=="single-emoji"
                            && preview.is_none()
                            && m.inline_emoji.is_none()
                            // Sent messages always carry a formatting record; only styled text opts out.
                            && m.formatting.as_ref().is_none_or(|markup|markup.ranges.is_empty())
                            && display.removed.is_empty())
                            .then(||crate::noto_emoji::animation_for(&display.body))
                            .flatten();
                        if let Some(animation)=animation {
                            bubble.append(&crate::animated_emoji_ui::widget(display.body.trim(),animation));
                        } else {
                        let links=crate::link_previews::clickable_urls(&display.body,None);
                        let inline=m.inline_emoji.as_ref().and_then(|emoji|emoji.without(&display.removed).ok()).filter(|emoji|emoji.body==display.body).map(|emoji|self.inline_message_text_formatted(&display.body,&emoji,preview.is_none().then_some(&meta),&links,Some(&rich)));
                        let l=wrap(&display.body,css);
                        l.set_max_width_chars(-1);
                        if let Some(preview)=preview {
                            // A message that is only a GIF or picture link shows just the media.
                            let bare_gif=crate::link_preview_ui::is_bare_preview(&preview)&&crate::link_previews::is_only_a_link(&display.body);
                            if bare_gif {
                                // No bubble either: the GIF stands alone, the time sits on it.
                                bubble.set_kind(BubbleKind::Sticker);
                                let overlay=overlay_meta(&crate::preview_video::card(self, &preview),&meta);
                                overlay.set_halign(gtk::Align::Start);
                                bubble.append(&overlay);
                            } else {
                                if let Some(inline)=inline.as_ref(){bubble.append(inline);}else{crate::formatting_ui::FormattedLabel::new(&l,rich.clone());bubble.append(&l);}
                                bubble.append(&crate::preview_video::card(self, &preview));
                            }
                        }else{
                            if let Some(inline)=inline{bubble.append(&inline);}else{bubble.append(&MessageText::with_rich(&l,&meta,rich.clone()));}
                            if let Some(prompt)=self.link_preview_consent_prompt(&m){bubble.append(&prompt);}
                        }
                        }
                    }
                }
                _ => {}
            }
            if meta.parent().is_none() && action.is_none() {
                meta.set_halign(gtk::Align::End);
                meta.set_margin_top(3);
                bubble.append(&meta);
            }
            let reactions = reactions_ui::MessageReactions::new(self, &m, bubble.as_box(), media, &meta);
            let presentation=self.send_animation.wrap(&m.id,&bubble);
            if action.is_some() {
                outer.set_halign(gtk::Align::Center);
                outer.set_hexpand(false);
                outer.append(&presentation);
            } else {
                outer.append(&MessageBubbleLimit::new(&presentation, m.own));
            }
            self.bubbles
                .borrow_mut()
                .insert(m.id.clone(), bubble.clone().upcast());
            let reused = displaced.is_some();
            let row = displaced.map(|old| old.row).unwrap_or_else(|| {
                gtk::ListBoxRow::builder()
                    .activatable(false)
                    .valign(gtk::Align::Start)
                    .vexpand(false)
                    .build()
            });
            row.set_child(Some(&outer));
            row.add_css_class("message-row");
            row.set_widget_name(&m.id);
            if self.selected.borrow().contains(&m.id) {
                row.add_css_class("selected-message")
            }
            if !reused {
                let click = gtk::GestureClick::new();
                click.set_button(1);
                click.set_propagation_phase(gtk::PropagationPhase::Capture);
                let id = m.id.clone();
                let weak = Rc::downgrade(self);
                let handled = Cell::new(false);
                click.connect_pressed(move |g, presses, x, y| {
                    if presses == 1 { handled.set(false); }
                    if let Some(ui) = weak.upgrade() {
                        let flags = g.current_event_state();
                        if presses>=2 && !flags.intersects(gdk::ModifierType::CONTROL_MASK|gdk::ModifierType::SHIFT_MASK|gdk::ModifierType::ALT_MASK) {
                            let interactive=g.widget().and_then(|row|row.pick(x,y,gtk::PickFlags::DEFAULT)).is_some_and(|mut widget|{loop{if widget.is::<gtk::Button>()||widget.is::<gtk::TextView>()||widget.is::<gtk::Scale>(){return true;}let Some(parent)=widget.parent()else{return false;};if parent.has_css_class("message-row"){return false;}widget=parent;}});
                            if !interactive {
                                // GTK keeps counting beyond two; do not hand later clicks to text selection.
                                if handled.get() {
                                    g.set_state(gtk::EventSequenceState::Claimed);
                                    if presses % 2 == 0 { ui.double_click_message(&id); }
                                    return;
                                }
                                if presses % 2 == 0 && ui.double_click_message(&id) {
                                    handled.set(true);
                                    g.set_state(gtk::EventSequenceState::Claimed);
                                    return;
                                }
                            }
                        }
                        if flags.intersects(
                            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                        ) || !ui.selected.borrow().is_empty()
                        {
                            g.set_state(gtk::EventSequenceState::Claimed);
                            ui.select_message(&id, flags.contains(gdk::ModifierType::SHIFT_MASK));
                        }
                    }
                });
                row.add_controller(click);
            }
            let right = gtk::GestureClick::new();
            right.set_button(3);
            right.set_propagation_phase(gtk::PropagationPhase::Capture);
            let id = m.id.clone();
            let weak = Rc::downgrade(self);
            let parent = bubble.as_box().downgrade();
            right.connect_pressed(move |g, _, x, y| {
                g.set_state(gtk::EventSequenceState::Claimed);
                if let (Some(ui), Some(parent)) = (weak.upgrade(), parent.upgrade()) {
                    ui.message_menu(&parent, &id, x, y)
                }
            });
            bubble.add_controller(right);
            let press = gtk::GestureLongPress::new();
            press.set_touch_only(true);
            press.set_propagation_phase(gtk::PropagationPhase::Capture);
            let id = m.id.clone();
            let weak = Rc::downgrade(self);
            let parent = bubble.as_box().downgrade();
            press.connect_pressed(move |g, x, y| {
                g.set_state(gtk::EventSequenceState::Claimed);
                if let (Some(ui), Some(parent)) = (weak.upgrade(), parent.upgrade()) {
                    ui.message_menu(&parent, &id, x, y)
                }
            });
            bubble.add_controller(press);
            let keys = gtk::EventControllerKey::new();
            let id = m.id.clone();
            let weak = Rc::downgrade(self);
            let parent = bubble.as_box().downgrade();
            keys.connect_key_pressed(move |_, key, _, state| {
                if !crate::context_menu::is_menu_key(key, state) {
                    return glib::Propagation::Proceed;
                }
                if let (Some(ui), Some(parent)) = (weak.upgrade(), parent.upgrade()) {
                    ui.message_menu(&parent, &id, f64::from(parent.width() / 2), f64::from(parent.height() / 2));
                }
                glib::Propagation::Stop
            });
            bubble.add_controller(keys);
            let entry = RenderedRow {
                message: m.clone(),
                row: row.clone(),
                bubble,
                status: meta,
                heading,
                hats,
                author,
                avatar,
                reactions,
            };
            cluster_style(&entry, previous, next, group);
            if focused.is_some() {
                message_focus(entry.bubble.upcast_ref(), focused_emoji.as_deref())
                    .or_else(|| message_focus(entry.bubble.upcast_ref(), None))
                    .unwrap_or_else(|| row.clone().upcast())
                    .grab_focus();
            }
            rendered.rows.insert(m.id.clone(), entry);
            order.push(row);
            if row_started.elapsed() >= Duration::from_millis(50) {
                eprintln!(
                    "Monogram slow message widget: {} ms, kind={}, text_bytes={}",
                    row_started.elapsed().as_millis(),
                    m.kind,
                    m.text.len()
                );
            }
        }
        rendered.dates.retain(|day, _| days.contains(day));
        let retained: HashSet<gtk::Widget> = order.iter().map(|row| row.clone().upcast()).collect();
        let mut child = self.timeline.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            if !retained.contains(&widget) {
                self.timeline.remove(&widget);
            }
        }
        for (index, row) in order.iter().enumerate() {
            if row.parent().is_none() {
                self.timeline.insert(row, index as i32);
            } else if row.index() != index as i32 {
                self.timeline.remove(row);
                self.timeline.insert(row, index as i32);
            }
        }
        rendered.rendering = pending;
        drop(rendered);
        self.update_history_spinner();
        self.update_selection();
        self.queue_message_scroll(position.clone());
        if started.elapsed() >= Duration::from_millis(50) {
            eprintln!(
                "Monogram slow message batch: {} ms, created={created}",
                started.elapsed().as_millis()
            );
        }
        if pending {
            let weak = Rc::downgrade(self);
            self.scroll.add_tick_callback(move |_, _| {
                if let Some(ui) = weak.upgrade() {
                    let position = match &position {
                        ScrollTarget::Position { .. } => ui.capture_scroll_position(),
                        _ => position.clone(),
                    };
                    ui.apply_message_batch(planned.clone(), position);
                }
                glib::ControlFlow::Break
            });
        } else {
            self.schedule_history_maintenance();
        }
    }
    fn capture_scroll_position(&self) -> ScrollTarget {
        self.capture_scroll_position_excluding(&[])
    }
    fn capture_scroll_position_excluding(&self, removed: &[String]) -> ScrollTarget {
        let value = self.scroll.vadjustment().value();
        let mut row = self
            .timeline
            .row_at_y(value as i32)
            .map(|row| row.upcast::<gtk::Widget>());
        let mut anchor = None;
        while let Some(widget) = row {
            let id = widget.widget_name();
            if !removed.iter().any(|removed| removed == id.as_str())
                && let Some(bubble) = self.bubbles.borrow().get(id.as_str()) {
                if let Some(bounds) = bubble.compute_bounds(&self.timeline) {
                    anchor = Some((id.to_string(), f64::from(bounds.y()) - value));
                    break;
                }
            }
            row = widget.next_sibling();
        }
        ScrollTarget::Position { value, anchor }
    }
    pub fn at_message_end(&self) -> bool {
        let adjustment = self.scroll.vadjustment();
        (self.state.borrow().account.is_empty() || self.history_window.newest())
            && self.history_window.jump.borrow().is_none()
            && adjustment.upper() - adjustment.page_size() - adjustment.value() < 24.
    }
    pub(crate) fn deletion_scroll_target(&self, removed: &[String]) -> ScrollTarget {
        if self.at_message_end() { ScrollTarget::Bottom }
        else { self.capture_scroll_position_excluding(removed) }
    }
    pub fn queue_message_scroll(self: &Rc<Self>, mut target: ScrollTarget) {
        // An archive replay re-renders while a jump is still being laid out. Keeping the current
        // position then would strand the view at the top, where it pages older history forever.
        match &target {
            ScrollTarget::Message(id) => {
                self.history_window.jump.replace(Some(id.clone()));
            }
            ScrollTarget::Bottom => {
                self.history_window.jump.take();
            }
            ScrollTarget::Position { .. } => {
                if let Some(id) = self.history_window.jump.borrow().clone() {
                    target = ScrollTarget::Message(id);
                }
            }
        }
        let pending = self.message_scroll.borrow().is_some();
        // A receipt or an archive response may rebuild the rows in the same frame.
        if !pending || matches!(target, ScrollTarget::Bottom | ScrollTarget::Message(_)) {
            self.message_scroll.replace(Some(target));
        }
        if pending {
            return;
        }
        let weak = Rc::downgrade(self);
        let install = move |clock: &gdk::FrameClock| {
            let weak = weak.clone();
            let handler = Rc::new(Cell::new(None));
            let signal = handler.clone();
            handler.set(Some(clock.connect_local("layout", true, move |values| {
                let clock = values[0].get::<gdk::FrameClock>().unwrap();
                clock.disconnect(signal.take().unwrap());
                if let Some(ui) = weak.upgrade() {
                    if let Some(target) = ui.message_scroll.take() {
                        let adjustment = ui.scroll.vadjustment();
                        ui.cancel_reply_scroll();
                        ui.history_window.moving.set(true);
                        if let ScrollTarget::Message(id)=target {
                            if !ui.rendering_messages() && !ui.history_window.busy() { ui.timeline.set_opacity(1.); }
                            if let Some(value)=ui.highlight_position(id){ui.animate_reply_scroll(value);}
                            else {
                                ui.history_window.moving.set(false);
                                // The target has no row, even though every row is built.
                                if !ui.rendering_messages() { ui.history_window.jump.take(); }
                                ui.schedule_history_maintenance();
                            }
                            return None;
                        }
                        adjustment.set_value(match target {
                            ScrollTarget::Bottom => adjustment.upper() - adjustment.page_size(),
                            ScrollTarget::Message(id) => ui
                                .highlight_position(id)
                                .unwrap_or_else(|| adjustment.value()),
                            ScrollTarget::Position { value, anchor } => {
                                let maximum = (adjustment.upper() - adjustment.page_size()).max(0.);
                                let continued_scroll = adjustment.value() - value.min(maximum);
                                anchor
                                    .and_then(|(id, delta)| {
                                        let bubbles = ui.bubbles.borrow();
                                        let bounds =
                                            bubbles.get(&id)?.compute_bounds(&ui.timeline)?;
                                        Some(f64::from(bounds.y()) - delta + continued_scroll)
                                    })
                                    .unwrap_or(adjustment.value())
                            }
                        });
                        ui.history_window.moving.set(false);
                    }
                    if !ui.rendering_messages() && !ui.history_window.busy() { ui.timeline.set_opacity(1.); }
                    ui.schedule_history_maintenance();
                }
                None
            })));
            clock.request_phase(gdk::FrameClockPhase::LAYOUT);
        };
        if let Some(clock) = self.scroll.frame_clock() {
            install(&clock);
        } else {
            self.scroll.add_tick_callback(move |_, clock| {
                install(clock);
                glib::ControlFlow::Break
            });
        }
    }
    fn highlight_position(self: &Rc<Self>, id: String) -> Option<f64> {
        let bubble = self.bubbles.borrow().get(&id)?.clone();
        let bounds = bubble.compute_bounds(&self.timeline)?;
        let marker = (id, std::time::Instant::now());
        if let Some((previous, _)) = self
            .history_window
            .highlighted
            .replace(Some(marker.clone()))
        {
            if let Some(previous) = self.bubbles.borrow().get(&previous) {
                previous.remove_css_class("reply-target");
            }
        }
        bubble.add_css_class("reply-target");
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_millis(1200), move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.history_window.highlighted.borrow().as_ref() == Some(&marker) {
                ui.history_window.highlighted.borrow_mut().take();
                if let Some(bubble) = ui.bubbles.borrow().get(&marker.0) {
                    bubble.remove_css_class("reply-target");
                }
            }
        });
        let adjustment=self.scroll.vadjustment();
        Some(crate::navigation_ui::destination(f64::from(bounds.y()),f64::from(bounds.height()),adjustment.value(),adjustment.page_size()))
    }
    pub fn highlight(self: &Rc<Self>, id: &str) {
        if self.bubbles.borrow().contains_key(id) && !self.history_window.busy() {
            self.queue_message_scroll(ScrollTarget::Message(id.into()));
        } else if !self.state.borrow().account.is_empty() {
            self.load_timeline(Some(id.into()));
        }
    }
    pub fn select_message(self: &Rc<Self>, id: &str, extend: bool) {
        let ids: Vec<_> = self
            .state
            .borrow()
            .current()
            .messages
            .iter()
            .map(|m| m.id.clone())
            .collect();
        let mut selected = self.selected.borrow_mut();
        if extend {
            let anchor = self.anchor.borrow().clone();
            if let (Some(a), Some(b)) = (
                anchor
                    .as_ref()
                    .and_then(|a| ids.iter().position(|i| i == a)),
                ids.iter().position(|i| i == id),
            ) {
                for value in &ids[a.min(b)..=a.max(b)] {
                    selected.insert(value.clone());
                }
            } else if let Some(anchor) = anchor {
                drop(selected);
                self.select_history_span(anchor, id.into());
                return;
            }
        } else {
            if !selected.remove(id) {
                selected.insert(id.into());
            }
            self.anchor.replace(Some(id.into()));
        }
        drop(selected);
        self.update_selection();
    }
    pub fn update_selection(&self) {
        let selected = self.selected.borrow();
        self.selection.set_revealed(!selected.is_empty());
        self.selection_count
            .set_text(&format!("{} selected", selected.len()));
        let mut child = self.timeline.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            if selected.contains(c.widget_name().as_str()) {
                c.add_css_class("selected-message")
            } else {
                c.remove_css_class("selected-message")
            }
        }
    }
    pub fn clear_selection(&self) {
        self.selected.borrow_mut().clear();
        self.anchor.borrow_mut().take();
        self.update_selection();
    }
    pub fn selection_action(self: &Rc<Self>, action: &str) {
        if matches!(action, "select-day" | "select-all") {
            self.select_message_day();
            return;
        }
        if action == "delete" {
            self.delete_confirmation(self.selected.borrow().iter().cloned().collect());
            return;
        }
        if matches!(action, "copy" | "forward") {
            self.resolve_selected_messages(action == "forward");
        }
    }
    pub(crate) fn apply_selection(self: &Rc<Self>, messages: Vec<Message>, forward: bool) {
        if forward {
            self.forward(messages);
        } else {
            self.window.clipboard().set_text(
                &messages
                    .iter()
                    .map(|m| format!("{} · {}\n{}", m.author, m.time, m.content_text()))
                    .collect::<Vec<_>>()
                    .join("\n\n"),
            );
        }
    }
    pub fn delete_confirmation(self: &Rc<Self>, ids: Vec<String>) {
        let owner = self.state.borrow().account.clone();
        let chat = self.state.borrow().active.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let prepared = match ui.prepare_deletion(ids).await {
                Ok(prepared) => prepared,
                Err(message) => {
                    ui.notice(message);
                    return;
                }
            };
            if ui.state.borrow().account != owner || ui.state.borrow().active != chat {
                return;
            }
            if prepared.local_count == 0 {
                ui.notice("No messages are available to delete");
                return;
            }

            let request = gtk::CheckButton::builder()
                .active(false)
                .valign(gtk::Align::Center)
                .build();
            let d = adw::AlertDialog::builder()
                .heading(format!(
                    "Delete {} {}?",
                    prepared.local_count,
                    if prepared.local_count == 1 {
                        "message"
                    } else {
                        "messages"
                    }
                ))
                .body("Delete the selected messages from this device?")
                .build();
            if prepared.own_count > 0 {
                let subtitle = match (prepared.eligible_own_count, prepared.ineligible_own_count) {
                    (0, _) => "These messages have not been sent or do not support deletion requests.",
                    (_, 0) => "",
                    _ => "Unsent or unsupported messages will only be deleted from this device.",
                };
                let mut row = adw::ActionRow::builder()
                    .title("Also request deletion of my messages")
                    .activatable_widget(&request);
                if !subtitle.is_empty() {
                    row = row.subtitle(subtitle);
                }
                let row = row.build();
                row.add_suffix(&request);
                row.set_sensitive(prepared.eligible_own_count > 0);
                let group = adw::PreferencesGroup::new();
                group.add(&row);
                d.set_extra_child(Some(&group));
            }
            d.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
            d.set_default_response(Some("cancel"));
            d.set_close_response("cancel");
            d.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
            let prepared = Rc::new(std::cell::RefCell::new(Some(prepared)));
            let weak = Rc::downgrade(&ui);
            d.connect_response(None, move |_, response| {
                if response != "delete" {
                    return;
                }
                if let Some(ui) = weak.upgrade() {
                    if ui.state.borrow().account != owner || ui.state.borrow().active != chat {
                        return;
                    }
                    if let Some(prepared) = prepared.borrow_mut().take() {
                        ui.apply_deletion(prepared, request.is_active());
                    }
                }
            });
            d.present(Some(&ui.window));
        });
    }
    pub fn delete_messages(self: &Rc<Self>, ids: &[String]) {
        let position = self.deletion_scroll_target(ids);
        let mut s = self.state.borrow_mut();
        let peer = s.current().jid.clone();
        let Ok(ids) = self.store.deletion_targets(&s.account, &peer, ids) else {
            drop(s);
            self.notice("Message deletion could not be prepared");
            return;
        };
        if !s.account.is_empty() {
            for id in &ids {
                let message = self.store.message(&s.account, &peer, id);
                if self.store.delete(&s.account, &peer, id).is_err() {
                    drop(s);
                    self.notice("Local deletion failed");
                    return;
                }
                self.uploads.borrow_mut().cancel(id);
                // Deleting a picture that was still waiting to upload also deletes its edited copy.
                if let Some(draft) = message.as_ref().and_then(|m| m.upload.as_ref()) {
                    crate::picture_editor_ui::discard_edited_uri(&draft.uri);
                }
                if message.as_ref().is_some_and(|m| m.upload.is_some()) {
                    let (account, id) = (s.account.clone(), id.clone());
                    gtk::gio::spawn_blocking(move || {
                        let _guard = crate::downloads::CACHE_IO.lock().unwrap();
                        if let Ok(path) = crate::uploads::snapshot_path(&account, &id) {
                            let _ = std::fs::remove_file(path);
                        }
                    });
                }
                if let Some(file) = message.as_ref().and_then(|m| m.attachment.as_ref()) {
                    self.downloads.borrow_mut().cancel(&s.account, file);
                    self.images.borrow_mut().invalidate(file);
                }
            }
        }
        s.current_mut().messages.retain(|m| {
            !ids.contains(&m.id)
                && !(m.own
                    && m.mode() == crate::encryption_policy::Mode::Legacy
                    && m.delivery == "waiting-upload"
                    && ids.contains(&m.upload_caption_for))
        });
        let owner = s.account.clone();
        drop(s);
        if !owner.is_empty() {
            self.history_window.content_changed();
            self.sync_latest_preview(&owner, &peer);
        }
        self.clear_selection();
        self.persist();
        self.render_messages_at(position);
        self.refresh_chats(None);
    }
    pub fn react(self: &Rc<Self>, id: &str, emoji: &str) {
        if self.public_reaction_consent_required(id) {
            self.confirm_public_reaction(id, emoji);
            return;
        }
        if !self.state.borrow().account.is_empty() {
            let state = self.state.borrow();
            let peer = state.current().jid.clone();
            let owner = state.account.clone();
            drop(state);
            let Ok(message) = self.store.action_target(&owner, &peer, id, "react") else {
                self.notice("This message cannot be reacted to");
                return;
            };
            let Some(emoji) = crate::message_actions::canonical_emoji(emoji) else {
                return;
            };
            let Some(target) = crate::message_actions::reaction_reference(&message) else {
                return;
            };
            let mut emojis = message.my_reactions;
            if !emojis.remove(&emoji) {
                if emojis.len() >= 32 {
                    self.notice("Use at most 32 reactions");
                    return;
                }
                emojis.insert(emoji.clone());
                let weak=Rc::downgrade(self);
                gtk::glib::spawn_future_local(async move {
                    if let Some(ui)=weak.upgrade() {
                        let _=ui.store.write_snapshot(move |store| store.record_reaction_recent(&emoji)).await;
                    }
                });
            }
            self.send_action(
                id,
                crate::message_actions::Action::React { target, emojis },
                "",
            );
            return;
        }
        let mut s = self.state.borrow_mut();
        if let Some(m) = s.current_mut().messages.iter_mut().find(|m| m.id == id) {
            let mine = m.my_reactions.remove(emoji);
            if !mine {
                m.my_reactions.insert(emoji.into());
            }
            let index = m
                .reactions
                .iter()
                .position(|r| r.rsplit_once(' ').is_some_and(|(e, _)| e == emoji));
            if let Some(index) = index {
                let n = m.reactions[index]
                    .rsplit_once(' ')
                    .and_then(|(_, n)| n.parse::<i32>().ok())
                    .unwrap_or(0)
                    + if mine { -1 } else { 1 };
                if n <= 0 {
                    m.reactions.remove(index);
                } else {
                    m.reactions[index] = format!("{emoji} {n}")
                }
            } else {
                m.reactions.push(format!("{emoji} 1"))
            }
        }
        drop(s);
        self.render_messages(false);
    }
    pub fn message_menu(self: &Rc<Self>, parent: &gtk::Box, id: &str, x: f64, y: f64) {
        let Some(message) = self.state.borrow().message(id).cloned() else {
            return;
        };
        let live = !self.state.borrow().account.is_empty();
        // Restoring focus from the search field must not select the message.
        let mut selections = Vec::new();
        let mut selected_text: Option<String> = None;
        let mut pending = vec![parent.clone().upcast::<gtk::Widget>()];
        while let Some(widget) = pending.pop() {
            if let Some(label) = widget
                .downcast_ref::<gtk::Label>()
                .filter(|label| label.is_selectable())
            {
                let bounds = label.selection_bounds().unwrap_or((0, 0));
                if bounds.0 != bounds.1 && selected_text.is_none() {
                    let (start, end) = (bounds.0.min(bounds.1).max(0) as usize, bounds.0.max(bounds.1).max(0) as usize);
                    selected_text = Some(label.text().chars().skip(start).take(end - start).collect());
                }
                selections.push((label.downgrade(), bounds));
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                child = widget.next_sibling();
                pending.push(widget);
            }
        }
        let pop = gtk::Popover::builder().has_arrow(false).build();
        pop.set_parent(parent);
        pop.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        pop.add_css_class("message-menu");
        let content = bx(true, 8);
        content.set_width_request(260);
        let reactions = (!message.unavailable && !message.retracted)
            .then(|| self.message_reaction_picker(&pop, &message));
        if let Some(reactions) = &reactions {
            content.append(&reactions.root)
        }
        let action_menu = bx(true, 8);
        if let Some(reactions) = &reactions {
            reactions.attach_actions(&action_menu);
        }
        let items = bx(true, 2);
        items.set_halign(gtk::Align::Center);
        items.set_width_request(208);
        items.add_css_class("message-menu-panel");
        let mut choices = vec![];
        if message.own
            && !message.unavailable
            && message.kind == "text"
            && (!live
                || self
                    .store
                    .action_target(
                        &self.state.borrow().account,
                        &self.state.borrow().current().jid,
                        id,
                        "correct",
                    )
                    .is_ok())
        {
            choices.push(("document-edit-symbolic", "Edit", "edit"))
        }
        if message.own && message.poll.as_ref().is_some_and(|p| !p.closed) {
            choices.push(("process-stop-symbolic", "Close Poll", "close-poll"));
        }
        if message.own && matches!(message.delivery.as_str(), "failed" | "uncertain") {
            choices.push(("view-refresh-symbolic", "Retry", "retry"))
        }
        choices.push((
            "view-pin-symbolic",
            if message.pinned {
                "Unpin Locally"
            } else {
                "Pin Locally"
            },
            "pin",
        ));
        if message.attachment.as_ref().is_some_and(|f| !f.sticker && !f.voice && (f.mime.starts_with("image/") || f.mime.starts_with("video/"))) {
            choices.push(("document-open-symbolic", "Open in App", "open-app"));
        }
        choices.push(("object-select-symbolic", "Select", "select"));
        if !message.own && !live {
            choices.push(("dialog-warning-symbolic", "Report", "report"))
        }
        if selected_text.as_deref().is_some_and(|text| !text.trim().is_empty())
            || !message.content_text().trim().is_empty()
        {
            choices.push(("find-location-symbolic", "Translate", "translate"));
        }
        choices.push(("info-outline-symbolic", "Message Details", "details"));
        for (icon, title, action) in choices {
            let b = gtk::Button::new();
            b.add_css_class("flat");
            let line = bx(false, 12);
            line.append(&gtk::Image::from_icon_name(icon));
            let l = text(title, "");
            l.set_hexpand(true);
            line.append(&l);
            b.set_child(Some(&line));
            self.menu_callback(&b, &pop, id, action, selected_text.clone());
            items.append(&b)
        }
        action_menu.append(&items);
        let tools = bx(false, 0);
        tools.set_homogeneous(true);
        tools.set_halign(gtk::Align::Center);
        tools.set_width_request(208);
        tools.add_css_class("message-menu-panel");
        for (icon, title, action) in [
            ("mail-reply-sender-symbolic", "Reply", "reply"),
            ("user-trash-symbolic", "Delete Locally", "delete"),
            ("edit-copy-symbolic", "Copy", "copy"),
            ("mail-forward-symbolic", "Forward", "forward"),
        ] {
            let b = icon_button(icon, title);
            self.menu_callback(&b, &pop, id, action, selected_text.clone());
            tools.append(&b)
        }
        action_menu.append(&tools);
        if reactions.is_none() {
            content.append(&action_menu);
        }
        pop.set_child(Some(&content));
        pop.connect_closed(move |p| {
            if p.parent().is_some() {
                p.unparent()
            }
            let selections = selections.clone();
            // GTK restores focus after closed; restore the range before painting.
            glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
                for (label, (start, end)) in &selections {
                    if let Some(label) = label.upgrade() {
                        label.select_region(*start, *end);
                    }
                }
                glib::ControlFlow::Break
            });
        });
        pop.popup();
    }
    fn menu_callback(
        self: &Rc<Self>,
        button: &gtk::Button,
        pop: &gtk::Popover,
        id: &str,
        action: &'static str,
        selected_text: Option<String>,
    ) {
        let weak = Rc::downgrade(self);
        let p = pop.downgrade();
        let id = id.to_string();
        let owner = self.state.borrow().account.clone();
        let chat = self.state.borrow().active.clone();
        button.connect_clicked(move |_| {
            if let Some(p) = p.upgrade() {
                p.popdown();
                if p.parent().is_some() {
                    p.unparent()
                }
            }
            if let Some(ui) = weak.upgrade() {
                if ui.state.borrow().account != owner || ui.state.borrow().active != chat {
                    return;
                }
                let Some(m) = ui.state.borrow().message(&id).cloned() else {
                    return;
                };
                match action {
                    "reply" => {
                        ui.replying.replace(Some(id.clone()));
                        ui.update_reply();
                        ui.composer.grab_focus();
                        ui.save_draft()
                    }
                    "select" => ui.select_message(&id, false),
                    "pin" => {
                        let mut s = ui.state.borrow_mut();
                        if let Some(m) = s.current_mut().messages.iter_mut().find(|m| m.id == id) {
                            m.pinned = !m.pinned
                        }
                        drop(s);
                        ui.persist();
                        ui.render_messages(false)
                    }
                    "copy" if m.attachment.is_some() => ui.copy_attachment(&id),
                    "copy" => ui.window.clipboard().set_text(&m.content_text()),
                    "delete" => ui.delete_confirmation(vec![id.clone()]),
                    "open-app" => ui.open_in_app(&id),
                    "forward" => ui.forward(vec![m]),
                    "edit" => ui.edit_message(&id),
                    "close-poll" => ui.close_poll(&id),
                    "retry" => ui.retry(&id),
                    "details" => ui.message_details(&m),
                    "report" => ui.notice("Local preview — no report was sent"),
                    "translate" => {
                        let text = selected_text.clone().unwrap_or_else(|| m.content_text());
                        let provider = crate::translation::Provider::from_pref(
                            &ui.store.pref(crate::translation::PREF_KEY, "libretranslate"),
                        );
                        if let Err(error) = crate::translation::launch(provider, &text) {
                            ui.notice(error);
                        }
                    }
                    _ => {}
                }
            }
        });
    }
    pub fn edit_message(self: &Rc<Self>, id: &str) {
        let live = !self.state.borrow().account.is_empty();
        let owner = self.state.borrow().account.clone();
        let peer = self.state.borrow().current().jid.clone();
        let chat = self.state.borrow().active.clone();
        let generation = self.generation.get();
        if live
            && self
                .store
                .action_target(&owner, &peer, id, "correct")
                .is_err()
        {
            self.notice("This message cannot be edited");
            return;
        }
        let Some(m) = self.state.borrow().message(id).cloned() else {
            return;
        };
        let Some(bubble) = self
            .bubbles
            .borrow()
            .get(id)
            .cloned()
            .and_downcast::<gtk::Box>()
        else {
            return;
        };
        let editing_size = (bubble.width(), bubble.height());
        bubble
            .parent()
            .and_downcast::<MessageBubbleLimit>()
            .map(|limit| limit.set_editing_size(editing_size.0, editing_size.1));
        clear(&bubble);bubble.add_css_class("message-editing");bubble.remove_css_class("emoji-only");
        let editor = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .build();
        let draft = if live {
            self.store
                .failed_edit(&owner, &peer, &m.wire_id)
                .unwrap_or_else(|| m.text.clone())
        } else {
            m.text.clone()
        };
        let edit_spoiler=gtk::gio::SimpleAction::new_stateful("spoiler-all",None,&false.to_variant());
        crate::formatting_ui::install_editor(self,&editor,&edit_spoiler);
        let original=crate::formatting_ui::model(&m);
        let projected=original.display();
        let initial=if draft==m.text && !original.markdown {crate::formatting::Markup{body:projected.body,ranges:projected.ranges,unstyled:true,spoiler:original.spoiler,..Default::default()}}else{crate::formatting::Markup{body:draft.clone(),markdown:original.markdown,spoiler:original.spoiler,..Default::default()}};
        editor.buffer().set_text(&initial.body);
        crate::formatting_ui::restore_editor_formatting(&editor,&edit_spoiler,Some(&initial));
        let scroll = scroll(&editor);
        scroll.set_min_content_height(EDIT_MIN_CONTENT_HEIGHT);
        bubble.append(&scroll);
        let actions = bx(false, 6);
        actions.set_halign(gtk::Align::End);
        let cancel = gtk::Button::with_label("Cancel");
        let weak=Rc::downgrade(self);let cancel_id=id.to_string();
        cancel.connect_clicked(move |_|{if let Some(ui)=weak.upgrade(){
            // The editor holds the focus and its row is rebuilt below. Dropping the cache entry hides that row from the
            // focus guard in apply_message_batch, and GTK then focuses the first row and scrolls the timeline there.
            ui.composer.grab_focus();
            ui.rendered_rows.borrow_mut().rows.remove(&cancel_id);ui.render_messages(false);}});
        actions.append(&cancel);
        let save = gtk::Button::with_label("Save");
        save.add_css_class("suggested-action");
        let weak = Rc::downgrade(self);
        let id = id.to_string();
        let edit_view=editor.clone();
        save.connect_clicked(move |_| {
            if let Some(ui) = weak.upgrade() {
                if ui.generation.get() != generation
                    || ui.state.borrow().account != owner
                    || ui.state.borrow().active != chat
                {
                    return;
                }
                let b = edit_view.buffer();
                let value = b.text(&b.start_iter(), &b.end_iter(), true);
                if value.trim().is_empty() {
                    return;
                }
                if live {
                    if value.len() > 64 * 1024 {
                        ui.notice("Edited message is too long");
                        return;
                    }
                    let Some(target) = crate::message_actions::original_wire(&m) else {
                        return;
                    };
                    let mut formatting=crate::formatting_ui::editor_formatting(&edit_view,&edit_spoiler);
                    formatting.markdown=original.markdown;
                    if formatting.markdown{formatting.unstyled=true;}
                    ui.send_formatted_action(&id,crate::message_actions::Action::Correct { target },formatting.styled());
                    return;
                }
                if let Some(m) = ui
                    .state
                    .borrow_mut()
                    .current_mut()
                    .messages
                    .iter_mut()
                    .find(|m| m.id == id)
                {
                    let formatting=crate::formatting_ui::editor_formatting(&edit_view,&edit_spoiler).styled();
                    m.text = formatting.body.clone();m.preview_spoilers=Some(formatting.spoiler_context());m.formatting=Some(formatting);
                }
                ui.render_messages(false);
                ui.refresh_chats(None);
            }
        });
        actions.append(&save);
        bubble.append(&actions);
        let completion=crate::emoji_completion::attach_for_chat(&editor,self);
        let keys=gtk::EventControllerKey::new();keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let confirm=save.downgrade();let dismiss=cancel.downgrade();
        keys.connect_key_pressed(move|_,key,_,modifiers|{
            if matches!(key,gdk::Key::Return|gdk::Key::KP_Enter)&&!modifiers.contains(gdk::ModifierType::SHIFT_MASK){
                if let Some(save)=confirm.upgrade(){save.emit_clicked();}return glib::Propagation::Stop;
            }
            if completion.key(key,modifiers){return glib::Propagation::Stop;}
            if key==gdk::Key::Escape {if let Some(cancel)=dismiss.upgrade(){cancel.emit_clicked();}return glib::Propagation::Stop;}
            glib::Propagation::Proceed
        });editor.add_controller(keys);
        let b=editor.buffer();b.place_cursor(&b.end_iter());editor.grab_focus();bubble.queue_resize();
    }
}

#[cfg(test)]
mod action_command_tests {
    use super::*;

    #[test]
    fn edit_editor_uses_single_line_minimum_height() {
        assert_eq!(EDIT_MIN_CONTENT_HEIGHT, 24);
    }

    #[test]
    fn action_commands_preserve_body_and_match_exact_prefixes() {
        let chat = Chat {
            name: "Alex".into(),
            ..Default::default()
        };
        for own in [false, true] {
            for (body, expected) in [
                (
                    "/me waves",
                    if own { "* Sam waves" } else { "* Alex waves" },
                ),
                ("/you waves 👋", "* you waves 👋"),
                (
                    "/nar The room falls silent.\nThen a bell rings.",
                    "The room falls silent.\nThen a bell rings.",
                ),
            ] {
                let mut message = Message {
                    text: body.into(),
                    own,
                    ..Default::default()
                };
                assert_eq!(
                    action_presentation(&message, &chat, "Sam@example.invalid").as_deref(),
                    Some(expected)
                );
                assert_eq!(message.text, body);
                message.unavailable = true;
                assert!(action_presentation(&message, &chat, "Sam").is_none());
            }
        }
        for body in [
            "/you",
            "/nar",
            "/YOU waves",
            " /nar text",
            "/narrator text",
            "/you\twaves",
            "hello /nar text",
        ] {
            assert!(
                action_body(&Message {
                    text: body.into(),
                    ..Default::default()
                })
                .is_none()
            );
        }
    }
}

#[cfg(test)]
#[path = "../tests/reaction_scroll_native.rs"]
mod reaction_scroll_native;

#[cfg(test)]
#[path = "../tests/reaction_media_native.rs"]
mod reaction_media_native;

#[cfg(test)]
mod editor_native_tests {
    use super::*;
    fn wait(mut ready:impl FnMut()->bool) {
        let context=glib::MainContext::default();let end=std::time::Instant::now()+Duration::from_secs(6);
        while std::time::Instant::now()<end {for _ in 0..50{if !context.pending(){break;}context.iteration(false);}if ready(){return;}std::thread::sleep(Duration::from_millis(3));}assert!(ready(),"Editor did not settle");
    }
    fn text_view(widget:&gtk::Widget)->Option<gtk::TextView>{if let Some(view)=widget.downcast_ref::<gtk::TextView>(){return Some(view.clone());}let mut child=widget.first_child();while let Some(current)=child{child=current.next_sibling();if let Some(view)=text_view(&current){return Some(view);}}None}
    fn key(widget:&impl IsA<gtk::Widget>,value:&str){
        assert!(widget.grab_focus());let output=crate::native_input::command().args(["search","--onlyvisible","--pid",&std::process::id().to_string(),"--name","Monogram"]).output().unwrap();let id=String::from_utf8(output.stdout).unwrap().lines().next().unwrap().to_owned();let value=value.to_owned();let task=std::thread::spawn(move||assert!(crate::native_input::command().args(["key","--window",&id,&value]).status().unwrap().success()));wait(||task.is_finished());task.join().unwrap();
    }
    #[test]
    #[ignore="requires private KWin Wayland and Secret Service"]
    fn editing_uses_composer_completion_and_native_keyboard_rules(){
        let app=adw::Application::builder().application_id("com.negzero.MonogramDesktop.EditFixture").flags(gtk::gio::ApplicationFlags::NON_UNIQUE).build();app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let ui=Ui::new(&app,true);ui.window.set_default_size(1200,800);ui.window.present();
        {let mut state=ui.state.borrow_mut();state.account.clear();state.current_mut().messages=vec![Message{id:"own-edit-fixture".into(),text:"Original".into(),own:true,kind:"text".into(),time:"12:00".into(),..Default::default()},Message{id:"incoming-edit-fixture".into(),text:"Incoming".into(),kind:"text".into(),time:"12:01".into(),..Default::default()}];}
        ui.composer.buffer().set_text("");ui.render_messages(true);wait(||ui.bubbles.borrow().contains_key("own-edit-fixture"));
        key(&ui.composer,"Up");wait(||ui.bubbles.borrow().get("own-edit-fixture").and_then(text_view).is_some());
        let bubble=ui.bubbles.borrow()["own-edit-fixture"].clone();let editor=text_view(&bubble).unwrap();wait(||editor.width()>100);
        let limit=bubble.parent().unwrap();assert!(bubble.width()>limit.width()*2/5-32,"Editing bubble did not use maximum width: {}/{}",bubble.width(),limit.width());
        let buffer=editor.buffer();buffer.set_text(":sku");buffer.place_cursor(&buffer.end_iter());
        wait(||{let mut child=editor.first_child();while let Some(current)=child{child=current.next_sibling();if current.is::<gtk::Popover>()&&current.is_mapped(){return true;}}false});
        key(&editor,"Tab");wait(||!buffer.text(&buffer.start_iter(),&buffer.end_iter(),true).starts_with(':'));
        buffer.set_text("Edited");buffer.place_cursor(&buffer.end_iter());key(&editor,"shift+Return");wait(||buffer.text(&buffer.start_iter(),&buffer.end_iter(),true).ends_with('\n'));
        key(&editor,"Return");wait(||ui.state.borrow().message("own-edit-fixture").is_some_and(|m|m.text=="Edited\n"));wait(||ui.bubbles.borrow().get("own-edit-fixture").and_then(text_view).is_none());
        key(&ui.composer,"Up");wait(||ui.bubbles.borrow().get("own-edit-fixture").and_then(text_view).is_some());
        let editor=text_view(&ui.bubbles.borrow()["own-edit-fixture"]).unwrap();key(&editor,"Escape");wait(||ui.bubbles.borrow().get("own-edit-fixture").and_then(text_view).is_none());ui.window.close();
    }
}

#[cfg(test)]
mod chat_switch_tests {
    use super::*;
    use gtk::gio;
    fn pump() {
        let context=glib::MainContext::default();
        for _ in 0..30 {if !context.pending(){break;}context.iteration(false);}
        std::thread::sleep(Duration::from_millis(2));
    }
    fn settled(ui:&Rc<Ui>) -> bool {
        !ui.rendering_messages() && !ui.history_window.busy() && ui.message_scroll.borrow().is_none() && ui.timeline.opacity()>0.99 && ui.at_message_end()
    }
    fn wait(ui:&Rc<Ui>) {
        let start=std::time::Instant::now();
        while start.elapsed()<Duration::from_secs(8) {pump();if settled(ui){return;}}
        panic!("chat did not settle");
    }
    #[test]
    #[ignore="requires a private GTK display and D-Bus"]
    fn switching_chats_reuses_bounded_views_and_never_exposes_partial_cold_rows() {
        let application=adw::Application::builder().application_id("com.negzero.MonogramDesktop.ChatCacheFixture").flags(gio::ApplicationFlags::NON_UNIQUE).build();application.register(None::<&gio::Cancellable>).unwrap();
        let ui=Ui::new(&application,true);
        let owner="owner@fixture.invalid";
        ui.store.save_account(&Account{jid:owner.into(),host:String::new(),port:5222,direct_tls:false}).unwrap();
        let mut fixture=State::live(owner,vec![]);
        for n in 0..6 {
            let peer=format!("chat{n}@fixture.invalid");let chat=fixture.chat_for(&peer);
            for i in 0..36 {
                chat.messages.push(Message{id:format!("{n}-{i:02}"),wire_id:format!("{n}-{i:02}"),sender:peer.clone(),text:format!("Message {i}\nAnother line of content\nThird line of content"),timestamp:format!("2026-11-20T12:{i:02}:00Z"),..Default::default()});
            }
        }
        fixture.active=fixture.chats[0].id.clone();ui.store.save(&fixture).unwrap();ui.activate_state(ui.store.load_windowed(owner));ui.window.set_default_size(900,520);ui.window.present();wait(&ui);
        let start=std::time::Instant::now();ui.select_chat("chat1@fixture.invalid");
        let mut visible_partial=0;let mut first_feedback=None;
        while start.elapsed()<Duration::from_secs(8) {
            pump();
            if ui.history.is_visible()||ui.timeline.opacity()>0.99 {first_feedback.get_or_insert(start.elapsed());}
            if ui.timeline.opacity()>0.99 && ui.rendering_messages() {visible_partial+=1;}
            if settled(&ui){break;}
        }
        assert!(settled(&ui));
        eprintln!("Cold switch: {:?}, first feedback={:?}, partial viewport observations={visible_partial}",start.elapsed(),first_feedback);
        assert!(first_feedback.unwrap()<Duration::from_millis(400));
        if std::env::var_os("MONOGRAM_CACHE_BASELINE").is_none() {assert_eq!(visible_partial,0);}
        let original=ui.rendered_rows.borrow().rows["1-35"].row.clone();
        ui.select_chat("chat2@fixture.invalid");wait(&ui);
        let start=std::time::Instant::now();ui.select_chat("chat1@fixture.invalid");
        let immediate=ui.timeline.last_child().is_some();wait(&ui);
        let reused=ui.rendered_rows.borrow().rows["1-35"].row==original;
        eprintln!("Warm switch: {:?}, immediately attached={immediate}, reused same widget={reused}",start.elapsed());
        if std::env::var_os("MONOGRAM_CACHE_BASELINE").is_none() {assert!(immediate&&reused);assert!(start.elapsed()<Duration::from_millis(400));}
        for n in 2..6 {ui.select_chat(&format!("chat{n}@fixture.invalid"));wait(&ui);}
        assert!(ui.recent_timelines.borrow().len()<=3);
        assert!(ui.recent_timelines.borrow().iter().all(|view|view.rendered.rows.len()<=72));
        ui.select_chat("chat1@fixture.invalid");wait(&ui);
        eprintln!("Evicted viewport rebuilt correctly");
        assert!(ui.bubbles.borrow().contains_key("1-35"));
        let mut other=State::live("another@fixture.invalid",vec![]);
        other.active=other.chat_for("chat1@fixture.invalid").id.clone();
        ui.activate_state(other);
        assert!(ui.recent_timelines.borrow().is_empty());
        assert!(ui.timeline.first_child().is_none());
        wait(&ui);
        assert!(!ui.bubbles.borrow().contains_key("1-35"));
        ui.window.close();
    }
}

#[cfg(test)]
mod hats_tests {
    use super::*;
    use crate::rooms::{hats::Hat, members::Participant};
    use gtk::gio;

    const ROOM: &str = "room@conference.example.org";

    fn ui() -> Rc<Ui> {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.MessageHatsFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        Ui::new(&app, true)
    }
    fn person(nick: &str, jid: Option<&str>, own: bool, hats: Vec<Hat>) -> Participant {
        Participant {
            nick: nick.into(),
            jid: jid.map(Into::into),
            affiliation: "member".into(),
            role: "participant".into(),
            show: String::new(),
            own,
            hats,
        }
    }
    fn host() -> Vec<Hat> {
        vec![Hat::new("Host", "urn:h", Some(120.0)).unwrap()]
    }
    fn message(author: &str, sender: &str) -> Message {
        Message { id: format!("m-{author}"), author: author.into(), sender: sender.into(), text: "hi".into(), ..Default::default() }
    }
    fn open_room(ui: &Rc<Ui>) {
        let mut state = ui.state.borrow_mut();
        let chat = state.chat_for(ROOM);
        chat.group = true;
        let id = chat.id.clone();
        state.active = id;
    }

    #[gtk::test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn an_authors_hats_are_found_by_address_then_by_cleaned_nickname() {
        let ui = ui();
        open_room(&ui);
        ui.room_rosters.borrow_mut().insert(
            ROOM.into(),
            vec![
                person("amy", Some("amy@example.org"), false, host()),
                person("bob", None, false, vec![]),
                person("me", None, true, host()),
                person("evil\u{202e}", None, false, host()),
            ],
        );
        let titles = |m: Message| ui.hats_of(&m).into_iter().map(|h| h.title).collect::<Vec<_>>();
        assert_eq!(titles(message("amy", "amy@example.org")), ["Host"], "by real address");
        assert_eq!(titles(message("Someone Else", "amy@example.org")), ["Host"], "even under another display name");
        assert_eq!(titles(message("amy", "")), ["Host"], "by nickname when no address is known");
        assert!(titles(message("bob", "")).is_empty(), "no hats, none shown");
        assert_eq!(titles(message("me", "")), ["Host"], "your own hats too");
        assert_eq!(titles(message("evil", "")), ["Host"], "compared after the same cleaning the list uses");
        assert!(titles(message("nobody", "")).is_empty(), "someone who left shows none");
        assert!(
            titles(message("amy", "amy@elsewhere.org")).is_empty(),
            "the same nickname from a different address is a different person"
        );
        assert_eq!(titles(message("bob", "bob@example.org")), Vec::<String>::new(), "known address, roster has none");
    }

    #[gtk::test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn without_a_roster_or_in_another_chat_no_hats_are_shown() {
        let ui = ui();
        open_room(&ui);
        assert!(ui.hats_of(&message("amy", "")).is_empty(), "no roster yet");
        ui.room_rosters.borrow_mut().insert("other@conference.example.org".into(), vec![person("amy", None, false, host())]);
        assert!(ui.hats_of(&message("amy", "")).is_empty(), "another room's hats do not leak in");
        ui.room_rosters.borrow_mut().insert(ROOM.into(), vec![]);
        assert!(ui.hats_of(&message("amy", "")).is_empty(), "an empty roster");
    }

    #[gtk::test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn the_author_name_gives_up_spare_width_only_while_hats_are_shown() {
        adw::init().unwrap();
        let strip = crate::components::HatStrip::new();
        let author = gtk::Label::new(Some("amy"));
        show_hats(&strip, &author, &[]);
        assert!(author.hexpands() && !strip.hexpands() && !strip.is_visible(), "unchanged without hats");
        show_hats(&strip, &author, &host());
        assert!(!author.hexpands() && strip.hexpands() && strip.is_visible());
        assert_eq!(strip.chips().len(), 1);
        show_hats(&strip, &author, &[]);
        assert!(author.hexpands() && !strip.hexpands() && !strip.is_visible(), "and back again");
    }
}

#[cfg(test)]
mod edit_scroll_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn settle(milliseconds: u64) {
        let context = glib::MainContext::default();
        let until = Instant::now() + Duration::from_millis(milliseconds);
        while Instant::now() < until {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Leaving the inline editor, with Cancel or Esc, must leave the timeline where it was.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn cancelling_an_edit_keeps_the_timeline_in_place() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.EditScrollFixture")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.set_default_size(1100, 700);
        ui.window.present();
        settle(300);
        for i in 0..80 {
            let id = format!("fixture-{i:03}");
            ui.state.borrow_mut().current_mut().messages.push(Message {
                id: id.clone(),
                wire_id: id,
                text: format!("message number {i} with a little text so rows have some height"),
                own: i % 3 == 0,
                kind: "text".into(),
                time: format!("12:{:02}", i % 60),
                ..Default::default()
            });
        }
        ui.render_messages(true);
        settle(2500);
        let adjustment = ui.scroll.vadjustment();
        for (label, back) in [("at the bottom", 0usize), ("scrolled up", 25)] {
            if back == 0 {
                adjustment.set_value(adjustment.upper());
            } else {
                adjustment.set_value(adjustment.upper() - adjustment.page_size() - 25. * 60.);
            }
            settle(600);
            // The own message nearest the bottom of what is visible.
            let (target, _) = {
                let state = ui.state.borrow();
                let visible = state
                    .current()
                    .messages
                    .iter()
                    .filter(|m| m.own)
                    .filter_map(|m| {
                        let bubble = ui.bubbles.borrow().get(&m.id).cloned()?;
                        let y = bubble.compute_bounds(&ui.timeline)?.y() as f64 - adjustment.value();
                        (y >= 0. && y < adjustment.page_size() - 80.).then(|| (m.id.clone(), y))
                    })
                    .last()
                    .expect("an own message is visible");
                visible
            };
            let top = |ui: &Rc<Ui>| ui.capture_scroll_position();
            let before = match top(&ui) {
                ScrollTarget::Position { anchor: Some((id, offset)), .. } => (id, offset),
                other => panic!("no anchor {other:?}"),
            };
            let value_before = adjustment.value();
            ui.edit_message(&target);
            settle(400);
            let bubble = ui.bubbles.borrow()[&target].clone();
            crate::smoke::button(&bubble, "Cancel").expect("Cancel").emit_clicked();
            settle(1500);
            let after = match top(&ui) {
                ScrollTarget::Position { anchor: Some((id, offset)), .. } => (id, offset),
                other => panic!("no anchor {other:?}"),
            };
            eprintln!(
                "{label}: top message {} @ {:.0} px -> {} @ {:.0} px; scroll {:.0} -> {:.0}",
                before.0, before.1, after.0, after.1, value_before, adjustment.value()
            );
            assert_eq!(before.0, after.0, "{label}: the timeline jumped after cancelling the edit");
        }
        ui.window.close();
    }
}
