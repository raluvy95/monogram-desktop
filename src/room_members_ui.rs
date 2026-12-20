//! Participants panel for rooms: a right-hand utility pane with an invite button, a search field
//! and the occupants grouped into Owners, Administrators and Participants.
use crate::{protocol::Command, rooms::members::Participant, ui::Ui, widgets::*};
use adw::prelude::*;
use gtk::{gio, glib};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Heading(String),
    Person(Participant),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Owners,
    Administrators,
    Participants,
}
impl Section {
    fn of(person: &Participant) -> Self {
        match person.affiliation.as_str() {
            "owner" => Self::Owners,
            "admin" => Self::Administrators,
            _ => Self::Participants,
        }
    }
    fn title(self) -> &'static str {
        match self {
            Self::Owners => "Owners",
            Self::Administrators => "Administrators",
            Self::Participants => "Participants",
        }
    }
}

/// Rows for the list: sections in a fixed order, people sorted by name with the user first,
/// each heading showing "visible/total" so a search shows how much of the room it covers.
#[cfg(test)]
fn rows(all: &[Participant], query: &str) -> Vec<Row> {
    rows_named(all,query,|person|crate::text_safety::display_nick(&person.nick,person.own))
}
fn rows_named(all: &[Participant], query: &str, name:impl Fn(&Participant)->String) -> Vec<Row> {
    let query = query.trim().to_lowercase();
    let matches = |person: &Participant| {
        query.is_empty()
            || name(person).to_lowercase().contains(&query)
            || person
                .jid
                .as_ref()
                .is_some_and(|jid| jid.to_lowercase().contains(&query))
    };
    let mut rows = Vec::new();
    for section in [Section::Owners, Section::Administrators, Section::Participants] {
        let mut people: Vec<&Participant> = all
            .iter()
            .filter(|person| Section::of(person) == section && matches(person))
            .collect();
        if people.is_empty() {
            continue;
        }
        people.sort_by_cached_key(|person| (person.is_offline(), !person.own, name(person).to_lowercase()));
        rows.push(Row::Heading(format!(
            "{} ({}/{})",
            section.title(),
            people.len(),
            all.len()
        )));
        rows.extend(people.into_iter().cloned().map(Row::Person));
    }
    rows
}

/// Addresses typed into the invite dialog: split on spaces and commas, anything without a
/// local and a domain part is ignored, duplicates collapse.
fn parse_addresses(text: &str) -> Vec<String> {
    let mut members: Vec<String> = text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|part| {
            part.split_once('@')
                .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty())
        })
        .map(str::to_owned)
        .collect();
    members.sort();
    members.dedup();
    members
}

fn presence_label(person: &Participant) -> &'static str {
    if person.is_offline() {
        return "Offline";
    }
    match person.show.as_str() {
        "away" | "xa" => "Away",
        "dnd" => "Busy",
        _ => "Online",
    }
}
fn can_remove_room_members(people:&[Participant])->bool {
    people.iter().find(|person|person.own)
        .is_some_and(|person|matches!(person.affiliation.as_str(),"owner"|"admin"))
}
fn remove_member_address(value:&str,owner:&str)->Result<String,&'static str> {
    let address=crate::protocol::bare(value.trim()).map_err(|_|"Enter a full XMPP address without a resource.")?;
    if crate::protocol::bare(owner).ok().as_deref()==Some(address.as_str()) {return Err("You cannot remove yourself from the room.")}
    Ok(address)
}
pub(crate) fn room_removal_error(error:&crate::rooms::Error)->String {
    let message:String=match error {
        crate::rooms::Error::Forbidden=>"You do not have permission to remove this room member.".into(),
        crate::rooms::Error::NotJoined=>"Join this room before removing a member.".into(),
        _=>error.to_string(),
    };
    crate::text_safety::visible(&message,256)
}

pub struct ParticipantsView {
    pub room: String,
    ui: Weak<Ui>,
    model: gio::ListStore,
    search: gtk::SearchEntry,
    stack: gtk::Stack,
    empty: adw::StatusPage,
    remove_member: gtk::Button,
    all: RefCell<Vec<Participant>>,
    pending: Cell<bool>,
}
impl ParticipantsView {
    pub fn update(self: &Rc<Self>, people: Vec<Participant>) {
        self.all.replace(people);
        // A join burst sends many updates; rebuild at most once per frame.
        if self.pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(view) = weak.upgrade() {
                view.pending.set(false);
                view.rebuild();
            }
        });
    }
    fn rebuild(&self) {
        let query = self.search.text();
        let owner=self.ui.upgrade();
        let locals=owner.as_ref().map(|ui|ui.local_contacts.borrow());
        let rows = rows_named(&self.all.borrow(), &query, |person| {
            let local=person.jid.as_ref().and_then(|jid|locals.as_ref()?.get(jid))
                .map(|record|record.nickname.as_str()).filter(|name|!name.is_empty());
            crate::text_safety::display_nick(local.unwrap_or(&person.nick),person.own)
        });
        self.remove_member.set_visible(can_remove_room_members(&self.all.borrow()));
        let items: Vec<glib::BoxedAnyObject> =
            rows.iter().cloned().map(glib::BoxedAnyObject::new).collect();
        self.model.splice(0, self.model.n_items(), &items);
        if rows.is_empty() {
            if self.all.borrow().is_empty() {
                self.empty.set_title("No Participants");
                self.empty
                    .set_description(Some("People in this room appear here once you have joined."));
                self.empty.set_icon_name(Some("system-users-symbolic"));
            } else {
                self.empty.set_title("No Results");
                self.empty.set_description(Some("No participant matches your search."));
                self.empty.set_icon_name(Some("system-search-symbolic"));
            }
            self.stack.set_visible_child_name("empty");
        } else {
            self.stack.set_visible_child_name("list");
        }
    }
}

fn factory(ui: Weak<Ui>, room:String) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let profile_ui=ui.clone();
    let bind_room=room.clone();
    factory.connect_setup(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        item.set_activatable(false);
        item.set_selectable(false);
        let root = bx(true, 0);
        let heading = label("", "heading");
        heading.set_xalign(0.);
        heading.set_margin_top(18);
        heading.set_margin_bottom(6);
        heading.set_margin_start(12);
        heading.set_margin_end(12);
        let person = bx(false, 12);
        person.set_margin_top(6);
        person.set_margin_bottom(6);
        person.set_margin_start(12);
        person.set_margin_end(12);
        person.append(&crate::components::PresenceAvatar::new(&adw::Avatar::new(40, None, true)));
        let name = label("", "");
        name.set_xalign(0.);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        // The name, and under it the hats the room gave this person (hidden while there are none).
        let words = bx(true, 4);
        words.set_hexpand(true);
        words.set_valign(gtk::Align::Center);
        words.append(&name);
        words.append(&crate::components::HatStrip::new());
        person.append(&words);
        root.append(&heading);
        let button=gtk::Button::builder().child(&person).css_classes(["flat","profile-target"]).build();
        let weak_item=item.downgrade();let weak_ui=profile_ui.clone();let room=room.clone();
        button.connect_clicked(move|button|{
            let (Some(item),Some(ui))=(weak_item.upgrade(),weak_ui.upgrade())else{return;};
            if let Some(object)=item.item().and_downcast::<glib::BoxedAnyObject>() {
                if let Row::Person(person)=object.borrow::<Row>().clone(){ui.participant_profile_card(button,&room,&person);}
            }
        });
        root.append(&button);
        item.set_child(Some(&root));
    });
    factory.connect_bind(move |_, item| {
        let item = item.downcast_ref::<gtk::ListItem>().unwrap();
        let Some(row) = item
            .item()
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|object| object.borrow::<Row>().clone())
        else {
            return;
        };
        let root = item.child().and_downcast::<gtk::Box>().unwrap();
        let heading = root.first_child().and_downcast::<gtk::Label>().unwrap();
        let profile=root.last_child().and_downcast::<gtk::Button>().unwrap();
        let person = profile.child().and_downcast::<gtk::Box>().unwrap();
        match row {
            Row::Heading(text) => {
                heading.set_label(&text);
                heading.set_visible(true);
                profile.set_visible(false);
                person.set_visible(false);
            }
            Row::Person(participant) => {
                heading.set_visible(false);
                profile.set_visible(true);
                person.set_visible(true);
                let overlay = person.first_child().and_downcast::<crate::components::PresenceAvatar>().unwrap();
                let Some(owner)=ui.upgrade() else{return};
                let chat=owner.participant_chat(&bind_room,&participant);
                overlay.set_avatar(&owner.chat_avatar(&chat,40));
                let status = presence_label(&participant);
                overlay.set_presence(crate::components::Presence::from_status(status));
                let words = person.last_child().and_downcast::<gtk::Box>().unwrap();
                let name = words.first_child().and_downcast::<gtk::Label>().unwrap();
                words.last_child().and_downcast::<crate::components::HatStrip>().unwrap().set_hats(if owner.shows_hats() { &participant.hats } else { &[] });
                // The "(You)" mark is added here, for the user's own entry only; other people's
                // names are cleaned so they cannot imitate it or hide characters.
                let nick = crate::text_safety::display_nick(chat.display_name(), participant.own);
                let shown = if participant.own { format!("{nick} (You)") } else { nick };
                name.set_label(&shown);
                person.set_tooltip_text(Some(&match &participant.jid {
                    Some(jid) => format!("{shown} · {jid}"),
                    None => shown.clone(),
                }));
                // The coloured dot alone is not accessible; say the state too.
                person.update_property(&[gtk::accessible::Property::Label(&format!(
                    "{shown}, {status}"
                ))]);
            }
        }
    });
    factory
}

/// What the automatic participants pane should do given the window and chat state.
#[derive(Debug, PartialEq, Eq)]
enum Auto {
    Open,
    Close,
    Keep,
}
#[derive(Default)]
struct AutoState {
    /// The utility pane is pinned beside the chat (window wide enough), not an overlay.
    wide: bool,
    group: bool,
    joined: bool,
    live: bool,
    /// The user has not closed the panel; they can bring it back from the menu.
    enabled: bool,
    sidebar_shown: bool,
    showing_participants: bool,
    showing_auto: bool,
    /// The pane lists a different room than the one in view.
    other_room: bool,
}
fn auto_action(state: &AutoState) -> Auto {
    if !state.wide || !state.group {
        return if state.showing_participants && state.showing_auto {
            Auto::Close
        } else {
            Auto::Keep
        };
    }
    if !state.live || !state.joined || !state.enabled {
        return Auto::Keep;
    }
    // Never replace Conversation Info, Shared Media or the media pickers.
    if !state.sidebar_shown || (state.showing_participants && state.other_room) {
        Auto::Open
    } else {
        Auto::Keep
    }
}

impl Ui {
    /// Shared presentation for a room occupant's row and profile card. Direct
    /// roster presence cannot override the presence observed inside this room.
    pub(crate) fn participant_chat(&self,room:&str,person:&Participant)->crate::model::Chat {
        let peer=if person.own {self.state.borrow().account.clone()} else {
            person.jid.clone().unwrap_or_else(||format!("{room}/{}",person.nick))
        };
        let mut chat=self.state.borrow().chats.iter().find(|chat|chat.jid==peer).cloned()
            .unwrap_or_else(||crate::model::Chat{jid:peer.clone(),group:person.jid.is_none(),..Default::default()});
        // A room occupant is a person, even when their account also backs the
        // Saved Messages conversation. Its synthetic icon must stay in that chat.
        if chat.id=="saved" {chat.id=peer.clone();}
        if person.own {chat.group=false;}
        chat.name=person.nick.clone();
        chat.subtitle=presence_label(person).into();
        if let Some(local)=self.local_contacts.borrow().get(&peer) {chat.local_name=local.nickname.clone();}
        chat
    }

    fn participants_auto_enabled(&self) -> bool {
        self.participants_pref.get().unwrap_or_else(|| {
            let on = self.store.pref("participants-auto", "true") != "false";
            self.participants_pref.set(Some(on));
            on
        })
    }
    fn set_participants_auto(&self, on: bool) {
        self.participants_pref.set(Some(on));
        let _ = self.store.set_pref("participants-auto", if on { "true" } else { "false" });
    }

    /// Show the participants beside a joined room when the window is wide enough, and hide the
    /// automatic pane again when it is not or the chat is not a room.
    pub fn sync_participants(self: &Rc<Self>) {
        let state = self.state.borrow();
        let chat = state.current();
        let showing_participants =
            self.utility.shows_sidebar() && self.media_mode.borrow().as_str() == "participants";
        let current = AutoState {
            wide: !self.utility.is_collapsed(),
            group: chat.group,
            joined: chat.room_joined,
            live: !state.account.is_empty() && !self.on_welcome(),
            enabled: self.participants_auto_enabled(),
            sidebar_shown: self.utility.shows_sidebar(),
            showing_participants,
            showing_auto: self.participants_auto.get(),
            other_room: self
                .participants
                .borrow()
                .as_ref()
                .is_some_and(|view| view.room != chat.jid),
        };
        drop(state);
        match auto_action(&current) {
            Auto::Open => self.open_participants(true),
            Auto::Close => {
                self.participants_auto.set(false);
                self.utility.set_show_sidebar(false);
            }
            Auto::Keep => {}
        }
    }

    /// Opened by the user (menu): it also turns automatic showing back on.
    pub fn show_participants(self: &Rc<Self>) {
        self.set_participants_auto(true);
        self.open_participants(false);
    }

    pub(crate) fn open_participants(self: &Rc<Self>, auto: bool) {
        let chat = self.state.borrow().current().clone();
        if !chat.group || chat.jid.is_empty() {
            return;
        }
        let model = gio::ListStore::new::<glib::BoxedAnyObject>();
        let list = gtk::ListView::new(
            Some(gtk::NoSelection::new(Some(model.clone()))),
            Some(factory(Rc::downgrade(self),chat.jid.clone())),
        );
        list.add_css_class("navigation-sidebar");
        list.set_can_focus(true);
        let search = gtk::SearchEntry::builder()
            .placeholder_text("Search Participants…")
            .margin_start(12)
            .margin_end(12)
            .build();
        search.update_property(&[gtk::accessible::Property::Label("Search participants")]);
        let invite = gtk::Button::new();
        let content = adw::ButtonContent::builder()
            .icon_name("contact-new-symbolic")
            .label("Invite to This Chat")
            .build();
        invite.set_child(Some(&content));
        invite.set_halign(gtk::Align::Center);
        invite.set_sensitive(chat.room_joined && self.online.get());
        let peer = chat.jid.clone();
        self.weak_button(&invite, move |ui| ui.invite_to_room(&peer));
        let remove_member=gtk::Button::new();
        remove_member.set_child(Some(&adw::ButtonContent::builder().icon_name("user-trash-symbolic").label("Remove Member…").build()));
        remove_member.add_css_class("destructive-action");
        remove_member.set_sensitive(chat.room_joined&&self.online.get());
        remove_member.set_visible(self.room_rosters.borrow().get(&chat.jid).is_some_and(|people|can_remove_room_members(people)));
        let peer=chat.jid.clone();self.weak_button(&remove_member,move|ui|ui.remove_room_member_dialog(&peer));
        let actions=bx(false,6);actions.set_halign(gtk::Align::Center);actions.set_margin_top(12);actions.append(&invite);actions.append(&remove_member);
        let empty = adw::StatusPage::new();
        empty.add_css_class("compact");
        let stack = gtk::Stack::new();
        stack.add_named(&scroll(&list), Some("list"));
        stack.add_named(&empty, Some("empty"));
        stack.set_vexpand(true);
        let body = bx(true, 12);
        body.append(&actions);
        body.append(&search);
        body.append(&stack);

        let chrome = crate::components::UtilityPane::new(Some("Participants"));
        let weak = Rc::downgrade(self);
        chrome.close("Close participants", false, move || {
            if let Some(ui) = weak.upgrade() {
                // Closing is a choice: do not reopen by itself until asked from the menu.
                ui.set_participants_auto(false);
                ui.participants_auto.set(false);
                ui.utility.set_show_sidebar(false);
            }
        });
        let pane = chrome.view;
        pane.set_content(Some(&body));

        let view = Rc::new(ParticipantsView {
            room: chat.jid.clone(),
            ui: Rc::downgrade(self),
            model,
            search: search.clone(),
            stack,
            empty,
            remove_member,
            all: RefCell::new(
                self.room_rosters
                    .borrow()
                    .get(&chat.jid)
                    .cloned()
                    .unwrap_or_default(),
            ),
            pending: Cell::new(false),
        });
        let weak = Rc::downgrade(&view);
        search.connect_search_changed(move |_| {
            if let Some(view) = weak.upgrade() {
                view.rebuild();
            }
        });
        view.rebuild();
        self.participants.replace(Some(view));
        self.participants_auto.set(auto);

        self.track_sidebar(&pane);
        self.utility.set_sidebar(gtk::Widget::NONE);
        self.utility.set_sidebar(Some(&pane));
        pane.set_visible(true);
        self.media_mode.replace("participants".into());
        self.utility.set_show_sidebar(true);
    }

    pub fn room_roster_changed(self: &Rc<Self>, room: &str, people: Vec<Participant>) {
        if people.is_empty() {
            self.room_rosters.borrow_mut().remove(room);
        } else {
            self.room_rosters
                .borrow_mut()
                .insert(room.into(), people.clone());
        }
        self.refresh_profile_card();
        self.refresh_message_hats(room);
        let view = self.participants.borrow().clone();
        if let Some(view) = view.filter(|view| view.room == room) {
            view.update(people);
        }
    }

    fn remove_room_member_dialog(self:&Rc<Self>,room:&str) {
        let owner=self.state.borrow().account.clone();let generation=self.generation.get();
        let entry=adw::EntryRow::builder().title("Member address").build();
        let group=gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();group.append(&entry);
        let feedback=wrap("","caption dim-label");feedback.set_xalign(0.);feedback.set_visible(false);
        let content=bx(true,6);content.append(&group);content.append(&feedback);
        let alert=adw::AlertDialog::builder().heading("Remove Room Member").body("Enter the full XMPP address of a member, including someone who is currently offline.").extra_child(&content).build();
        alert.add_responses(&[("cancel","Cancel"),("continue","Continue")]);alert.set_default_response(Some("continue"));alert.set_close_response("cancel");alert.set_response_enabled("continue",false);alert.set_response_appearance("continue",adw::ResponseAppearance::Suggested);
        let alert_weak=alert.downgrade();let owner_for_entry=owner.clone();
        entry.connect_changed(move|entry|if let Some(alert)=alert_weak.upgrade(){
            match remove_member_address(&entry.text(),&owner_for_entry) {
                Ok(_)=>{feedback.set_visible(false);alert.set_response_enabled("continue",true);}
                Err(error)=>{feedback.set_label(error);feedback.set_visible(!entry.text().trim().is_empty());alert.set_response_enabled("continue",false);}
            }
        });
        let weak=Rc::downgrade(self);let room=room.to_owned();let response_entry=entry.clone();
        alert.connect_response(Some("continue"),move|_,_|{
            let Some(ui)=weak.upgrade().filter(|ui|ui.generation.get()==generation&&ui.state.borrow().account==owner)else{return};
            if let Ok(address)=remove_member_address(&response_entry.text(),&owner){ui.confirm_remove_room_member(&room,&address);}
        });
        alert.present(Some(&self.window));entry.grab_focus();
    }
    fn confirm_remove_room_member(self:&Rc<Self>,room:&str,address:&str) {
        let shown=crate::text_safety::visible(address,256);let room_label=crate::text_safety::visible(room,256);
        let alert=adw::AlertDialog::builder().heading(format!("Remove {shown} from This Room?")).body(format!("{shown} will lose membership in {room_label}, including while offline.")).build();
        alert.add_responses(&[("cancel","Cancel"),("remove","Remove")]);alert.set_default_response(Some("cancel"));alert.set_close_response("cancel");alert.set_response_appearance("remove",adw::ResponseAppearance::Destructive);
        let weak=Rc::downgrade(self);let room=room.to_owned();let address=address.to_owned();let generation=self.generation.get();let owner=self.state.borrow().account.clone();
        alert.connect_response(Some("remove"),move|_,_|{
            let Some(ui)=weak.upgrade().filter(|ui|ui.generation.get()==generation&&ui.state.borrow().account==owner)else{return};
            let (reply,receive)=tokio::sync::oneshot::channel();
            if !ui.command(Command::RemoveRoomMember{peer:room.clone(),address:address.clone(),reply}) {ui.notice("Reconnect before removing a room member.");return;}
            let shown=crate::text_safety::visible(&address,256);let pending=adw::Toast::new(&format!("Removing {shown} from this room…"));pending.set_timeout(0);ui.show_toast(pending.clone());
            let weak=Rc::downgrade(&ui);let owner=owner.clone();
            glib::spawn_future_local(async move {
                let result=receive.await;pending.dismiss();
                let Some(ui)=weak.upgrade().filter(|ui|ui.generation.get()==generation&&ui.state.borrow().account==owner)else{return};
                match result {
                    Ok(Ok(()))=>ui.notice("Room membership removed."),
                    Ok(Err(error))=>ui.notice(&format!("Could not remove {shown}: {}",room_removal_error(&error))),
                    Err(_)=>ui.notice(&format!("Could not remove {shown}: the request was interrupted.")),
                }
            });
        });
        alert.present(Some(&self.window));
    }

    fn invite_to_room(self: &Rc<Self>, peer: &str) {
        let entry = adw::EntryRow::builder()
            .title("Addresses, separated by spaces")
            .build();
        let group = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        group.append(&entry);
        let alert = adw::AlertDialog::builder()
            .heading("Invite to This Chat")
            .body("Enter the addresses of the people to invite.")
            .extra_child(&group)
            .build();
        alert.add_response("cancel", "Cancel");
        alert.add_response("invite", "Invite");
        alert.set_response_appearance("invite", adw::ResponseAppearance::Suggested);
        alert.set_default_response(Some("invite"));
        alert.set_close_response("cancel");
        alert.set_response_enabled("invite", false);
        let alert_weak = alert.downgrade();
        entry.connect_changed(move |entry| {
            if let Some(alert) = alert_weak.upgrade() {
                alert.set_response_enabled("invite", !parse_addresses(&entry.text()).is_empty());
            }
        });
        let weak = Rc::downgrade(self);
        let peer = peer.to_owned();
        alert.connect_response(Some("invite"), move |_, _| {
            if let Some(ui) = weak.upgrade() {
                let members = parse_addresses(&entry.text());
                ui.invite_room_people(&peer, members, "Invitations Incomplete", true);
            }
        });
        alert.present(Some(&self.window));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(nick: &str, affiliation: &str, own: bool) -> Participant {
        Participant {
            nick: nick.into(),
            jid: None,
            affiliation: affiliation.into(),
            role: "participant".into(),
            show: String::new(),
            own,
            hats: Vec::new(),
        }
    }

    #[test]
    fn offline_member_removal_requires_admin_or_owner_and_a_bare_nonself_address() {
        assert!(can_remove_room_members(&[person("self","owner",true)]));
        assert!(can_remove_room_members(&[person("self","admin",true)]));
        let mut moderator=person("self","member",true);moderator.role="moderator".into();
        assert!(!can_remove_room_members(&[moderator]),"a moderator can kick occupants but cannot revoke offline membership");
        assert!(!can_remove_room_members(&[person("self","member",true)]));
        assert_eq!(remove_member_address(" member@example.org ","owner@example.org"),Ok("member@example.org".into()));
        assert!(remove_member_address("member@example.org/phone","owner@example.org").is_err());
        assert!(remove_member_address("not-an-address","owner@example.org").is_err());
        assert_eq!(remove_member_address("owner@example.org","owner@example.org"),Err("You cannot remove yourself from the room."));
    }

    #[test]
    fn removal_failures_describe_moderation_not_message_sending() {
        assert_eq!(room_removal_error(&crate::rooms::Error::Forbidden),"You do not have permission to remove this room member.");
        assert_eq!(room_removal_error(&crate::rooms::Error::NotJoined),"Join this room before removing a member.");
    }

    #[test]
    fn sections_are_ordered_counted_against_the_room_and_sorted_with_the_user_first() {
        let all = vec![
            person("zed", "none", false),
            person("Romeo", "member", true),
            person("bot", "admin", false),
            person("asterix", "owner", false),
            person("amy", "member", false),
        ];
        let rows = rows(&all, "");
        let text: Vec<String> = rows
            .iter()
            .map(|row| match row {
                Row::Heading(title) => title.clone(),
                Row::Person(person) => person.nick.clone(),
            })
            .collect();
        assert_eq!(
            text,
            [
                "Owners (1/5)",
                "asterix",
                "Administrators (1/5)",
                "bot",
                "Participants (3/5)",
                "Romeo",
                "amy",
                "zed"
            ]
        );
    }

    fn ready() -> AutoState {
        AutoState { wide: true, group: true, joined: true, live: true, enabled: true, ..Default::default() }
    }

    #[test]
    fn the_pane_opens_by_itself_for_a_joined_room_on_a_wide_window() {
        assert_eq!(auto_action(&ready()), Auto::Open);
        for (name, state) in [
            ("narrow window", AutoState { wide: false, ..ready() }),
            ("not a room", AutoState { group: false, ..ready() }),
            ("not joined yet", AutoState { joined: false, ..ready() }),
            ("signed out", AutoState { live: false, ..ready() }),
            ("closed by the user", AutoState { enabled: false, ..ready() }),
        ] {
            assert_eq!(auto_action(&state), Auto::Keep, "{name}");
        }
    }

    #[test]
    fn other_panes_are_never_replaced_but_a_stale_room_list_is_refreshed() {
        let busy = AutoState { sidebar_shown: true, ..ready() };
        assert_eq!(auto_action(&busy), Auto::Keep, "Conversation Info or Shared Media stays open");
        let same_room = AutoState { showing_participants: true, ..busy };
        assert_eq!(auto_action(&same_room), Auto::Keep);
        let other_room = AutoState { sidebar_shown: true, showing_participants: true, other_room: true, ..ready() };
        assert_eq!(auto_action(&other_room), Auto::Open, "follow the chat to the new room");
    }

    #[test]
    fn only_an_automatic_pane_hides_when_the_window_narrows_or_the_chat_is_not_a_room() {
        let shown = |auto| AutoState { sidebar_shown: true, showing_participants: true, showing_auto: auto, ..ready() };
        assert_eq!(auto_action(&AutoState { wide: false, ..shown(true) }), Auto::Close);
        assert_eq!(auto_action(&AutoState { group: false, ..shown(true) }), Auto::Close);
        assert_eq!(auto_action(&AutoState { wide: false, ..shown(false) }), Auto::Keep, "the user opened it");
        let other = AutoState { wide: false, sidebar_shown: true, showing_auto: true, ..ready() };
        assert_eq!(auto_action(&other), Auto::Keep, "a different pane is not ours to close");
    }

    #[test]
    fn hostile_names_cannot_hide_reorder_or_pose_as_the_user() {
        let mut own = person("Romeo", "member", true);
        own.nick = "Romeo".into();
        let all = vec![person("Mallory (You)", "member", false), person("zed\u{202e}", "member", false), own];
        let rows = rows(&all, "");
        let names: Vec<String> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Person(p) => Some(crate::text_safety::display_nick(&p.nick, p.own)),
                _ => None,
            })
            .collect();
        assert_eq!(names, ["Romeo", "Mallory [You]", "zed"], "the user first, lookalikes neutralised, direction marks gone");
        // Searching for "you" does not surface the lookalike as if it were the user's own row.
        assert!(super::rows(&all, "(you)").is_empty());
        assert_eq!(super::rows(&all, "[you]").len(), 2, "heading and the one person who really has that name");
    }

    #[test]
    fn invite_addresses_are_split_validated_and_deduplicated() {
        assert_eq!(
            parse_addresses("b@example.org, a@example.org  b@example.org\n@bad nodomain c@"),
            ["a@example.org", "b@example.org"]
        );
        assert!(parse_addresses("  ,  ").is_empty());
    }

    #[test]
    fn availability_is_named_for_assistive_technology() {
        let with = |show: &str| Participant { show: show.into(), ..person("x", "member", false) };
        assert_eq!(presence_label(&with("")), "Online");
        assert_eq!(presence_label(&with("away")), "Away");
        assert_eq!(presence_label(&with("xa")), "Away");
        assert_eq!(presence_label(&with("dnd")), "Busy");
        let offline = Participant { role: crate::rooms::members::OFFLINE_ROLE.into(), ..person("x", "member", false) };
        assert_eq!(presence_label(&offline), "Offline");
        assert_eq!(crate::components::Presence::from_status("Offline"), crate::components::Presence::Unknown);
    }

    #[test]
    fn offline_members_come_last_in_their_section_and_count_toward_the_total() {
        let gone = |nick: &str, aff: &str| Participant { role: crate::rooms::members::OFFLINE_ROLE.into(), jid: Some(format!("{nick}@example.org")), ..person(nick, aff, false) };
        let all = vec![gone("aaa", "member"), person("zed", "member", false), gone("bob", "admin"), person("me", "owner", true)];
        let list = rows(&all, "");
        let names: Vec<String> = list.iter().map(|r| match r { Row::Heading(h) => h.clone(), Row::Person(p) => p.nick.clone() }).collect();
        assert_eq!(names, ["Owners (1/4)", "me", "Administrators (1/4)", "bob", "Participants (2/4)", "zed", "aaa"]);
        let searched = rows(&all, "AAA@example");
        assert_eq!(searched.len(), 2, "offline members are found by address");
    }
    #[test]
    fn search_matches_a_disclosed_address_too() {
        let mut who = person("amy", "member", false);
        who.jid = Some("amy.smith@example.org".into());
        let all = vec![who, person("bob", "member", false)];
        assert_eq!(rows(&all, "smith").len(), 2);
        assert!(rows(&all, "smith").iter().any(|row| matches!(row, Row::Person(p) if p.nick == "amy")));
    }

    #[test]
    fn search_hides_empty_sections_but_keeps_the_room_total() {
        let all = vec![person("asterix", "owner", false), person("amy", "member", false)];
        let rows = rows(&all, " AM ");
        assert_eq!(
            rows,
            vec![
                Row::Heading("Participants (1/2)".into()),
                Row::Person(person("amy", "member", false))
            ]
        );
        assert!(super::rows(&all, "nobody").is_empty());
    }

    fn settle(milliseconds: u64) {
        let context = glib::MainContext::default();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(milliseconds);
        while std::time::Instant::now() < until {
            while context.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
    fn find_menu_button(widget: &gtk::Widget) -> Option<gtk::MenuButton> {
        if let Some(button) = widget.downcast_ref::<gtk::MenuButton>() {
            if button.icon_name().as_deref() == Some("view-more-symbolic") {
                return Some(button.clone());
            }
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = find_menu_button(&current) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }

    /// The header bar has a people-icon button next to the three-dot menu that opens the room's
    /// participants. It exists in group chats only.
    #[gtk::test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn the_header_has_a_participants_button_in_group_chats_only() {
        const ROOM: &str = "team@conference.example.org";
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.ParticipantsButtonFixture")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gtk::gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.set_default_size(1100, 700);
        ui.window.present();
        settle(300);
        let (room, direct) = {
            let mut state = ui.state.borrow_mut();
            let room = {
                let chat = state.chat_for(ROOM);
                chat.group = true;
                chat.id.clone()
            };
            (room, state.chat_for("bob@example.org").id.clone())
        };
        let button = ui.participants_button.clone();

        ui.select_chat(&direct);
        settle(300);
        assert!(!button.is_visible(), "no participants button in a one-to-one chat");

        ui.select_chat(&room);
        settle(300);
        assert!(button.is_visible(), "participants button in a group chat");
        assert_eq!(button.icon_name().as_deref(), Some("system-users-symbolic"), "a people icon");
        assert!(
            gtk::IconTheme::for_display(&button.display()).has_icon("system-users-symbolic"),
            "the icon exists in the theme, so it is not drawn as a missing image"
        );
        assert_eq!(button.tooltip_text().as_deref(), Some("Participants"));
        assert_eq!(button.action_name().as_deref(), Some("win.participants"));

        // Right next to the three-dot menu: same header bar, directly to its left.
        let menu = find_menu_button(ui.window.upcast_ref()).expect("the three-dot menu button");
        let (here, there) = (
            button.compute_bounds(&ui.window).expect("button bounds"),
            menu.compute_bounds(&ui.window).expect("menu bounds"),
        );
        assert!(here.x() + here.width() <= there.x() + 0.5, "left of the menu: {here:?} vs {there:?}");
        assert!(there.x() - (here.x() + here.width()) < 24.0, "adjacent to the menu, not across the header");
        assert!(
            ((here.y() + here.height() / 2.0) - (there.y() + there.height() / 2.0)).abs() < 2.0,
            "on the same row: {here:?} vs {there:?}"
        );
        assert_eq!(button.parent(), menu.parent(), "packed in the same header bar section");

        // Hidden while searching, back afterwards.
        ui.search_toggle.set_active(true);
        settle(300);
        assert!(!button.is_visible(), "hidden in search");
        ui.search_toggle.set_active(false);
        settle(300);
        assert!(button.is_visible(), "back after search");

        // It opens that room's participants.
        assert!(ui.participants.borrow().is_none());
        button.emit_clicked();
        settle(300);
        assert_eq!(ui.participants.borrow().as_ref().map(|view| view.room.clone()).as_deref(), Some(ROOM));
        ui.window.close();
    }
}

#[cfg(test)]
mod alias_tests {
    use super::*;
    #[test]
    fn local_display_names_are_searchable_without_changing_room_identity() {
        let person=Participant{nick:"Room Nick".into(),jid:Some("person@example.invalid".into()),affiliation:"member".into(),role:"participant".into(),show:String::new(),own:false,hats:vec![]};
        let found=rows_named(&[person.clone()],"local",|_|"Local Nick".into());
        assert!(matches!(found.last(),Some(Row::Person(actual)) if actual==&person));
    }

    #[test]
    fn only_a_person_gets_a_status_circle_not_a_room_and_not_saved_messages() {
        use crate::model::Chat;
        assert!(Chat { id: "friend".into(), jid: "bob@example.invalid".into(), ..Default::default() }.has_status_circle());
        assert!(!Chat { id: "room".into(), jid: "room@conference.example.invalid".into(), group: true, ..Default::default() }.has_status_circle());
        assert!(!Chat { id: "saved".into(), jid: "alice@example.invalid".into(), ..Default::default() }.has_status_circle());
    }

    fn descendants(root: &gtk::Widget, found: &mut Vec<gtk::Widget>) {
        let mut child = root.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            found.push(widget.clone());
            descendants(&widget, found);
        }
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn saved_messages_has_no_status_circle_and_your_own_participant_entry_is_you_not_the_star() {
        use crate::model::{Account, State};
        use std::time::{Duration, Instant};
        let app = adw::Application::builder().application_id("com.negzero.MonogramSavedCircle").flags(gio::ApplicationFlags::NON_UNIQUE).build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        let (owner, friend, room) = ("alice@example.invalid", "bob@example.invalid", "room@conference.example.invalid");
        ui.store.save_account(&Account { jid: owner.into(), host: String::new(), port: 5222, direct_tls: false }).unwrap();
        let mut state = State::live(owner, vec![]);
        state.chat_for(friend);
        let group = state.chat_for(room);
        group.group = true;
        group.room_joined = true;
        ui.activate_state(state);
        ui.window.set_default_size(1000, 600);
        ui.window.present();
        let settle = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                glib::MainContext::default().iteration(false);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        settle(300);
        // The sidebar: a contact's avatar has the circle, Saved Messages does not.
        let list = ui.chat_stack.visible_child().and_downcast::<gtk::ListBox>().expect("the chat list");
        let mut all = Vec::new();
        descendants(list.upcast_ref(), &mut all);
        let circle_in = |id: &str| {
            let row = all.iter().find(|w| w.is::<crate::components::ChatRow>() && w.widget_name() == id).unwrap_or_else(|| panic!("no row {id}"));
            let mut inside = Vec::new();
            descendants(row, &mut inside);
            inside.iter().any(|w| w.is::<crate::components::PresenceAvatar>())
        };
        let friend_id = ui.state.borrow().chats.iter().find(|c| c.jid == friend).unwrap().id.clone();
        assert!(circle_in(&friend_id), "a contact keeps its status circle");
        assert!(!circle_in("saved"), "Saved Messages has none");
        // Your own entry in a room shares your address with Saved Messages; it must not become it.
        let me = Participant { nick: "Alice".into(), jid: Some(owner.into()), affiliation: "member".into(), role: "participant".into(), show: String::new(), own: true, hats: vec![] };
        let chat = ui.participant_chat(room, &me);
        assert_ne!(chat.id, "saved", "your entry is not the Saved Messages chat");
        assert_eq!(chat.display_name(), "Alice");
        let plain = ui.chat_avatar(&chat, 40);
        assert!(plain.icon_name().is_none(), "no bookmark star: {:?}", plain.icon_name());
        // And it gets your picture the way any other person does.
        let image: gtk::gdk::Texture = gtk::gdk::MemoryTexture::new(1, 1, gtk::gdk::MemoryFormat::R8g8b8a8, &glib::Bytes::from_owned(vec![255, 0, 0, 255]), 4).upcast();
        ui.avatars.borrow_mut().cache.insert(owner.into(), (Instant::now() + Duration::from_secs(300), Some(image.clone())));
        assert_eq!(ui.chat_avatar(&chat, 40).custom_image().unwrap(), image.upcast::<gtk::gdk::Paintable>());
        ui.window.close();
    }
}
