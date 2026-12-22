//! Complete XEP-0045 recipient lists, including members who are currently offline.
use super::*;
use std::collections::BTreeMap;

const ADMIN: &str = "http://jabber.org/protocol/muc#admin";
const DISCO: &str = "http://jabber.org/protocol/disco#info";
pub(super) const MAX_MEMBERS: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Affiliation {
    Member,
    Admin,
    Owner,
}
impl Affiliation {
    fn name(self) -> &'static str {
        match self {
            Self::Member => "member",
            Self::Admin => "admin",
            Self::Owner => "owner",
        }
    }
}

/// A complete server response, not proof that membership is still current.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MemberSnapshot {
    pub room: String,
    pub affiliations: BTreeMap<String, Affiliation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoomRecipients {
    pub room: String,
    pub revision: u64,
    pub members: BTreeMap<String, Affiliation>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RoomSender {
    pub room: String,
    pub occupant: String,
    pub author: String,
}

/// Only the values XEP-0045 and XEP-0045's presence rules define are kept; anything else (from a
/// hostile or buggy occupant or service) becomes the default, so a stanza cannot make the roster
/// store arbitrary text.
fn known(value: Option<&str>, allowed: &[&str], default: &str) -> String {
    value
        .map(str::trim)
        .filter(|value| allowed.contains(value))
        .unwrap_or(default)
        .to_owned()
}
const AFFILIATIONS: [&str; 5] = ["owner", "admin", "member", "none", "outcast"];
const ROLES: [&str; 4] = ["moderator", "participant", "visitor", "none"];
const SHOWS: [&str; 4] = ["chat", "away", "xa", "dnd"];

/// The `role` of a member who is in the room's member list but not in the room. XEP-0045 never
/// sends it, and [`known`] turns any unknown role into a default, so a stanza cannot fake it.
pub const OFFLINE_ROLE: &str = "offline";

/// One room occupant as shown in the participants list. Built from presence only, so it is
/// available in public rooms too; `jid` is set only when the room discloses real addresses.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Participant {
    pub nick: String,
    pub jid: Option<String>,
    pub affiliation: String,
    pub role: String,
    /// XMPP `show` value: empty (available), away, xa or dnd.
    pub show: String,
    pub own: bool,
    /// XEP-0317 hats. Empty unless the room advertises hats support (see [`Registry::set_hats`]).
    pub hats: Vec<super::hats::Hat>,
}

impl Participant {
    /// A member of the room who is not in it at the moment (known from the member list).
    pub fn is_offline(&self) -> bool {
        self.role == OFFLINE_ROLE
    }
}

/// The member list's people who are not among `online`, as offline participants. Matching is by
/// bare address, so someone in the room under any nickname is listed once, as online. Sorted by
/// address, so the result is stable.
fn offline_members(snapshot: Option<&MemberSnapshot>, online: &[&Participant]) -> Vec<Participant> {
    let Some(snapshot) = snapshot else { return Vec::new() };
    let present: std::collections::BTreeSet<&str> = online.iter().filter_map(|person| person.jid.as_deref()).collect();
    snapshot
        .affiliations
        .iter()
        .filter(|(jid, _)| !present.contains(jid.as_str()))
        .filter_map(|(jid, affiliation)| {
            let node = jid.parse::<Jid>().ok()?.node()?.to_string();
            Some(Participant {
                nick: node,
                jid: Some(jid.clone()),
                affiliation: affiliation.name().into(),
                role: OFFLINE_ROLE.into(),
                show: String::new(),
                own: false,
                hats: Vec::new(),
            })
        })
        .collect()
}

#[derive(Default)]
pub(super) struct Registry {
    serial: u64,
    rooms: BTreeMap<String, Identities>,
    /// Rooms whose roster was cleared and not yet reported.
    gone: std::collections::BTreeSet<String>,
    /// Rooms that advertise XEP-0317. Kept apart from the per-join state so the answer survives
    /// the roster being reset, whichever of the two arrives first.
    hats: std::collections::BTreeSet<String>,
}
#[derive(Default)]
struct Identities {
    revision: u64,
    occupants: BTreeMap<String, (Option<String>, String)>,
    roster: BTreeMap<String, Participant>,
    roster_dirty: bool,
    invalid: bool,
    pending: Option<u64>,
    attempted: Option<u64>,
    snapshot: Option<MemberSnapshot>,
}
impl Registry {
    pub fn member_removal_targets(&self, room: &str, address: &str) -> Result<Vec<Participant>> {
        let state=self.rooms.get(room).filter(|state|!state.invalid).ok_or(Error::NotJoined)?;
        let actor=state.roster.values().find(|person|person.own).ok_or(Error::Forbidden)?;
        if !matches!(actor.affiliation.as_str(),"owner"|"admin") {return Err(Error::Forbidden);}
        Ok(state.roster.values().filter(|person|!person.own && person.jid.as_deref()==Some(address)).cloned().collect())
    }
    pub fn kick_target(&self, room: &str, selected: &Participant) -> Result<Participant> {
        let state = self.rooms.get(room).filter(|state| !state.invalid).ok_or(Error::NotJoined)?;
        let actor = state.roster.values().find(|person| person.own).ok_or(Error::Forbidden)?;
        if actor.role != "moderator" && !matches!(actor.affiliation.as_str(), "owner" | "admin") {
            return Err(Error::Forbidden);
        }
        let current = state.roster.get(&format!("{room}/{}", selected.nick)).ok_or(Error::Invalid)?;
        if current.own || current != selected { return Err(Error::Invalid); }
        Ok(current.clone())
    }
    pub fn revision(&self, room: &str) -> Option<u64> {
        self.rooms
            .get(room)
            .filter(|state| !state.invalid)
            .map(|state| state.revision)
    }
    pub fn install(&mut self, room: &str, revision: u64, snapshot: MemberSnapshot) -> Result<()> {
        let state = self.rooms.get_mut(room).ok_or(Error::NotJoined)?;
        if state.invalid || state.revision != revision || snapshot.room != room {
            return Err(Error::RecipientsUnavailable);
        }
        if state.snapshot.as_ref().is_some_and(|old| old != &snapshot) {
            self.serial = self.serial.wrapping_add(1);
            state.revision = self.serial;
        }
        // The offline part of the participants list follows the member list.
        state.roster_dirty |= state.snapshot.as_ref() != Some(&snapshot);
        state.snapshot = Some(snapshot);
        state.pending = None;
        state.attempted = Some(state.revision);
        Ok(())
    }
    pub fn reset(&mut self, room: &str) {
        self.gone.insert(room.into());
        self.serial = self.serial.wrapping_add(1);
        self.rooms.insert(
            room.into(),
            Identities {
                revision: self.serial,
                ..Default::default()
            },
        );
    }
    pub fn remove(&mut self, room: &str) {
        self.hats.remove(room);
        if self.rooms.remove(room).is_some() {
            self.gone.insert(room.into());
        }
    }
    pub fn clear(&mut self) {
        self.hats.clear();
        let rooms = std::mem::take(&mut self.rooms);
        self.gone.extend(rooms.into_keys());
    }
    /// The room advertises (or stopped advertising) XEP-0317. Occupants already listed are
    /// reported again so their hats appear, or disappear, at once.
    pub fn set_hats(&mut self, room: &str, supported: bool) {
        let changed =
            if supported { self.hats.insert(room.into()) } else { self.hats.remove(room) };
        if changed && let Some(state) = self.rooms.get_mut(room) {
            state.roster_dirty = true;
        }
    }
    /// Rosters changed since the last call, as complete lists; a cleared room reports an empty one.
    pub fn take_roster_changes(&mut self) -> Vec<(String, Vec<Participant>)> {
        let mut changes = Vec::new();
        for (room, state) in self.rooms.iter_mut().filter(|(_, state)| state.roster_dirty) {
            state.roster_dirty = false;
            self.gone.remove(room);
            let shown = self.hats.contains(room);
            let online: Vec<&Participant> = state.roster.values().collect();
            let mut people: Vec<Participant> = online
                .iter()
                .map(|person| {
                    let mut person = (*person).clone();
                    if !shown {
                        person.hats.clear();
                    }
                    person
                })
                .collect();
            let offline = offline_members(state.snapshot.as_ref(), &online);
            let room_left = MAX_MEMBERS.saturating_sub(people.len());
            people.extend(offline.into_iter().take(room_left));
            changes.push((room.clone(), people));
        }
        for room in std::mem::take(&mut self.gone) {
            changes.push((room, Vec::new()));
        }
        changes
    }
    pub fn invalidate(&mut self, room: &str) {
        if let Some(state) = self.rooms.get_mut(room) {
            self.serial = self.serial.wrapping_add(1);
            state.revision = self.serial;
            state.roster_dirty |= state.snapshot.take().is_some();
        }
    }
    pub fn presence(&mut self, room: &str, address: &str, xml: &Element, user: &Element) {
        let Some(state) = self.rooms.get_mut(room) else {
            return;
        };
        let parsed = user_item(user);
        let item = parsed.as_ref().ok().and_then(|item| *item);
        let removed = xml.attr("type") == Some("unavailable");
        if let Some(item) = item {
            let nick = address
                .split_once('/')
                .map_or("", |(_, nick)| nick)
                .to_owned();
            if removed {
                state.roster_dirty |= state.roster.remove(address).is_some();
            } else if !nick.is_empty()
                && (state.roster.len() < MAX_MEMBERS || state.roster.contains_key(address))
            {
                let participant = Participant {
                    nick,
                    jid: item
                        .attr("jid")
                        .and_then(|real| real.parse::<Jid>().ok())
                        .filter(|jid| jid.node().is_some())
                        .map(|jid| jid.to_bare().to_string()),
                    affiliation: known(item.attr("affiliation"), &AFFILIATIONS, "none"),
                    role: known(item.attr("role"), &ROLES, "participant"),
                    show: known(
                        xml.children().find(|child| child.name() == "show").map(|show| show.text()).as_deref(),
                        &SHOWS,
                        "",
                    ),
                    own: user.children().any(|status| {
                        status.name() == "status" && status.attr("code") == Some("110")
                    }),
                    // Always read, only shown once the room is known to support hats.
                    hats: super::hats::parse(xml),
                };
                if state.roster.get(address) != Some(&participant) {
                    state.roster.insert(address.into(), participant);
                    state.roster_dirty = true;
                }
            }
        }
        let author = item.and_then(|item| item.attr("jid")).and_then(|real| {
            let jid = real.parse::<Jid>().ok()?;
            jid.node()?;
            Some(jid.to_bare().to_string())
        });
        let affiliation = known(item.and_then(|item| item.attr("affiliation")), &AFFILIATIONS, "");
        let valid = parsed.is_ok() && item.is_some() && bounded(xml).is_ok();
        let value = (author, affiliation);
        let changed = if !valid
            || (!removed
                && state.occupants.len() >= MAX_MEMBERS
                && !state.occupants.contains_key(address))
        {
            state.invalid = true;
            true
        } else if removed {
            state.occupants.remove(address).is_some()
        } else if state.occupants.get(address) != Some(&value) {
            state.occupants.insert(address.into(), value);
            true
        } else {
            false
        };
        if changed {
            self.invalidate(room);
        }
    }
    pub fn begin(&mut self, room: &str) -> Option<u64> {
        let state = self.rooms.get_mut(room)?;
        if state.invalid || state.pending.is_some() || state.attempted == Some(state.revision) {
            return None;
        }
        state.pending = Some(state.revision);
        state.attempted = Some(state.revision);
        Some(state.revision)
    }
    pub fn finish(&mut self, room: &str, revision: u64, result: Result<MemberSnapshot>) {
        let Some(state) = self.rooms.get_mut(room) else {
            return;
        };
        if state.pending != Some(revision) {
            return;
        }
        state.pending = None;
        if state.revision == revision && !state.invalid {
            state.snapshot = result.ok().filter(|snapshot| snapshot.room == room);
        }
    }
    pub fn recipients(&self, room: &str, owner: &str) -> Result<RoomRecipients> {
        let state = self.rooms.get(room).ok_or(Error::NotJoined)?;
        let snapshot = state
            .snapshot
            .as_ref()
            .ok_or(Error::RecipientsUnavailable)?;
        if state.invalid || !snapshot.affiliations.contains_key(owner) {
            return Err(Error::RecipientsUnavailable);
        }
        let unlisted = state.occupants.iter().find(|(_, (author, affiliation))| {
            author.as_ref().is_none_or(|jid| {
                snapshot
                    .affiliations
                    .get(jid)
                    .is_none_or(|_| !matches!(affiliation.as_str(), "member" | "admin" | "owner"))
            })
        });
        if let Some((address, _)) = unlisted {
            let nick = address.split_once('/').map_or(address.as_str(), |(_, nick)| nick);
            return Err(Error::OccupantNotListed(crate::text_safety::display_nick(nick, false)));
        }
        Ok(RoomRecipients {
            room: room.into(),
            revision: state.revision,
            members: snapshot.affiliations.clone(),
        })
    }
    pub fn author(&self, room: &str, occupant: &str) -> Option<String> {
        let state = self.rooms.get(room)?;
        if state.invalid {
            return None;
        }
        state.occupants.get(occupant)?.0.clone()
    }
}

async fn request(iq: &iq::Client, room: &str, payload: Element) -> Result<Element> {
    iq.request(room, iq::Kind::Get, payload)
        .await?
        .ok_or(Error::Invalid)
}

fn parse_list(xml: &Element, affiliation: Affiliation) -> Result<BTreeMap<String, Affiliation>> {
    bounded(xml)?;
    if !xml.is("query", ADMIN) {
        return Err(Error::Invalid);
    }
    let mut members = BTreeMap::new();
    for item in xml.children() {
        if !item.is("item", ADMIN) || item.attr("affiliation") != Some(affiliation.name()) {
            return Err(Error::Invalid);
        }
        let jid = bare(item.attr("jid").ok_or(Error::Invalid)?)?;
        if members.len() >= MAX_MEMBERS || members.insert(jid, affiliation).is_some() {
            return Err(Error::Invalid);
        }
    }
    Ok(members)
}

/// Only a members-only, non-anonymous room discloses a complete recipient list. Anything else
/// (a public or semi-anonymous room) can never be end-to-end encrypted, so report that from the
/// room's features alone, before asking for member lists a public room refuses to give.
fn require_private(info: &Element) -> Result<()> {
    bounded(info)?;
    if !info.is("query", DISCO) || info.attr("node").is_some() {
        return Err(Error::Invalid);
    }
    let has = |feature| {
        info.children()
            .any(|child| child.is("feature", DISCO) && child.attr("var") == Some(feature))
    };
    if !has("muc_nonanonymous")
        || !has("muc_membersonly")
        || has("muc_semianonymous")
        || has("muc_anonymous")
        || has("muc_open")
    {
        return Err(Error::NotPrivate);
    }
    Ok(())
}

fn complete(room: &str, info: Element, lists: [Element; 3]) -> Result<MemberSnapshot> {
    require_private(&info)?;
    let mut affiliations = BTreeMap::new();
    for (list, affiliation) in
        lists
            .into_iter()
            .zip([Affiliation::Member, Affiliation::Admin, Affiliation::Owner])
    {
        for (jid, affiliation) in parse_list(&list, affiliation)? {
            if affiliations.len() >= MAX_MEMBERS || affiliations.insert(jid, affiliation).is_some()
            {
                return Err(Error::Invalid);
            }
        }
    }
    Ok(MemberSnapshot {
        room: room.into(),
        affiliations,
    })
}

/// Every reply must succeed; visible occupants alone never form an encryption list.
pub async fn fetch(iq: &iq::Client, room: &str) -> Result<MemberSnapshot> {
    let room = bare(room)?;
    let list = |affiliation: Affiliation| {
        let mut query = el("query", ADMIN);
        query.append_child(attr(el("item", ADMIN), "affiliation", affiliation.name()));
        request(iq, &room, query)
    };
    let info = request(iq, &room, el("query", DISCO)).await?;
    require_private(&info)?;
    let (member, admin, owner) = tokio::try_join!(
        list(Affiliation::Member),
        list(Affiliation::Admin),
        list(Affiliation::Owner),
    )?;
    complete(&room, info, [member, admin, owner])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn membership_removal_requires_current_admin_and_allows_offline_targets() {
        let room="room@conference.example.org";
        let mut registry=Registry::default();
        let own=Participant { own:true, affiliation:"owner".into(), nick:"own".into(), jid:Some("owner@example.org".into()), role:"moderator".into(), show:String::new(), hats:vec![] };
        let mut state=Identities::default();state.roster.insert(format!("{room}/own"),own);
        registry.rooms.insert(room.into(),state);
        assert!(registry.member_removal_targets(room,"offline@example.org").unwrap().is_empty());
        let state=registry.rooms.get_mut(room).unwrap();
        state.roster.values_mut().next().unwrap().affiliation="member".into();
        assert_eq!(registry.member_removal_targets(room,"offline@example.org"),Err(Error::Forbidden));
        registry.rooms.get_mut(room).unwrap().invalid=true;
        assert_eq!(registry.member_removal_targets(room,"offline@example.org"),Err(Error::NotJoined));
    }
    fn online(nick: &str, jid: Option<&str>) -> Participant {
        Participant { nick: nick.into(), jid: jid.map(Into::into), affiliation: "member".into(), role: "participant".into(), show: String::new(), own: false, hats: vec![] }
    }
    fn listed(entries: &[(&str, Affiliation)]) -> MemberSnapshot {
        MemberSnapshot { room: "room@conference.example.org".into(), affiliations: entries.iter().map(|(jid, a)| ((*jid).to_owned(), *a)).collect() }
    }
    #[test]
    fn listed_members_who_are_not_in_the_room_are_offline_participants() {
        let snapshot = listed(&[("bob@example.org", Affiliation::Member), ("amy@example.org", Affiliation::Admin), ("zed@example.org", Affiliation::Owner)]);
        let here = online("Amy Online", Some("amy@example.org"));
        let found = offline_members(Some(&snapshot), &[&here]);
        let jids: Vec<_> = found.iter().map(|p| p.jid.clone().unwrap()).collect();
        assert_eq!(jids, ["bob@example.org", "zed@example.org"], "someone online under any nick is listed once, sorted by address");
        assert!(found.iter().all(|p| p.is_offline() && !p.own && p.show.is_empty() && p.hats.is_empty()));
        assert_eq!((found[0].affiliation.as_str(), found[1].affiliation.as_str()), ("member", "owner"));
        assert_eq!(found[0].nick, "bob");
    }
    #[test]
    fn no_member_list_or_an_empty_one_adds_nobody() {
        assert!(offline_members(None, &[]).is_empty());
        assert!(offline_members(Some(&listed(&[])), &[]).is_empty());
    }
    #[test]
    fn an_address_without_a_local_part_or_that_does_not_parse_is_skipped() {
        let snapshot = listed(&[("example.org", Affiliation::Member), ("not an address@@", Affiliation::Member), ("ok@example.org", Affiliation::Member)]);
        let found = offline_members(Some(&snapshot), &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].jid.as_deref(), Some("ok@example.org"));
    }
    #[test]
    fn occupants_who_hide_their_address_cannot_hide_a_listed_member() {
        // Without a disclosed address nobody can be matched, so the member is listed as offline.
        let snapshot = listed(&[("bob@example.org", Affiliation::Member)]);
        let hidden = online("bob", None);
        assert_eq!(offline_members(Some(&snapshot), &[&hidden]).len(), 1);
    }
    #[test]
    fn a_wire_role_can_never_pose_as_offline() {
        assert!(!ROLES.contains(&OFFLINE_ROLE));
        assert_eq!(known(Some(OFFLINE_ROLE), &ROLES, "participant"), "participant");
    }
    #[test]
    fn installing_or_dropping_the_member_list_updates_the_roster_once() {
        let room = "room@conference.example.org";
        let mut registry = Registry::default();
        registry.reset(room);
        registry.take_roster_changes();
        let revision = registry.revision(room).unwrap();
        let first = listed(&[("bob@example.org", Affiliation::Member)]);
        registry.install(room, revision, first.clone()).unwrap();
        let changes = registry.take_roster_changes();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].1.len(), 1);
        assert!(changes[0].1[0].is_offline());
        // The same list again changes nothing.
        let revision = registry.revision(room).unwrap();
        registry.install(room, revision, first).unwrap();
        assert!(registry.take_roster_changes().is_empty());
        // A different list is reported; losing the list removes the offline entries.
        let revision = registry.revision(room).unwrap();
        registry.install(room, revision, listed(&[("amy@example.org", Affiliation::Admin), ("bob@example.org", Affiliation::Member)])).unwrap();
        assert_eq!(registry.take_roster_changes()[0].1.len(), 2);
        registry.invalidate(room);
        assert!(registry.take_roster_changes()[0].1.is_empty());
        registry.invalidate(room);
        assert!(registry.take_roster_changes().is_empty(), "invalidating nothing reports nothing");
    }
    #[test]
    fn offline_entries_never_push_the_list_past_its_cap() {
        let many: Vec<(String, Affiliation)> = (0..MAX_MEMBERS + 10).map(|n| (format!("u{n}@example.org"), Affiliation::Member)).collect();
        let snapshot = MemberSnapshot { room: "r@c.example.org".into(), affiliations: many.into_iter().collect() };
        let room = "r@c.example.org";
        let mut registry = Registry::default();
        registry.reset(room);
        registry.take_roster_changes();
        let revision = registry.revision(room).unwrap();
        registry.install(room, revision, snapshot).unwrap();
        assert!(registry.take_roster_changes()[0].1.len() <= MAX_MEMBERS);
    }
    #[test]
    fn removing_an_offline_member_still_finds_no_occupant_to_kick() {
        let room = "room@conference.example.org";
        let mut registry = Registry::default();
        registry.reset(room);
        let own = Participant { own: true, affiliation: "owner".into(), role: "moderator".into(), jid: Some("owner@example.org".into()), ..online("own", None) };
        registry.rooms.get_mut(room).unwrap().roster.insert(format!("{room}/own"), own);
        let revision = registry.revision(room).unwrap();
        registry.install(room, revision, listed(&[("bob@example.org", Affiliation::Member)])).unwrap();
        assert!(registry.member_removal_targets(room, "bob@example.org").unwrap().is_empty(), "offline members are not occupants");
    }
    fn occupant_presence(room: &str, nick: &str, extra: &str, kind: &str, user: &str) -> (Element, Element) {
        let xml: Element = format!(
            "<presence xmlns='jabber:client' from='{room}/{nick}'{kind}>{extra}<x xmlns='http://jabber.org/protocol/muc#user'>{user}</x></presence>"
        )
        .parse()
        .unwrap();
        let user = xml.get_child("x", "http://jabber.org/protocol/muc#user").unwrap().clone();
        (xml, user)
    }

    #[test]
    fn roster_follows_occupant_presence_and_reports_each_change_once() {
        let room = "room@conference.example.org";
        let mut registry = Registry::default();
        registry.reset(room);
        registry.take_roster_changes();
        let item = |affiliation: &str, jid: &str| {
            format!("<item affiliation='{affiliation}' role='participant'{jid}/>")
        };
        let (xml, user) = occupant_presence(room, "amy", "<show>away</show>", "", &item("admin", " jid='amy@example.org/phone'"));
        registry.presence(room, &format!("{room}/amy"), &xml, &user);
        let (xml, user) = occupant_presence(room, "me", "", "", &format!("{}<status code='110'/>", item("owner", "")));
        registry.presence(room, &format!("{room}/me"), &xml, &user);
        let changes = registry.take_roster_changes();
        assert_eq!(changes.len(), 1);
        let people = &changes[0].1;
        let amy = people.iter().find(|p| p.nick == "amy").unwrap();
        assert_eq!(
            (amy.affiliation.as_str(), amy.show.as_str(), amy.jid.as_deref(), amy.own),
            ("admin", "away", Some("amy@example.org"), false)
        );
        let me = people.iter().find(|p| p.nick == "me").unwrap();
        assert!(me.own && me.jid.is_none(), "anonymous rooms show no address");
        assert!(registry.take_roster_changes().is_empty(), "nothing changed since the last report");

        // An identical presence is not a change; leaving is.
        let (xml, user) = occupant_presence(room, "amy", "<show>away</show>", "", &item("admin", " jid='amy@example.org/phone'"));
        registry.presence(room, &format!("{room}/amy"), &xml, &user);
        assert!(registry.take_roster_changes().is_empty());
        let (xml, user) = occupant_presence(room, "amy", "", " type='unavailable'", &item("admin", ""));
        registry.presence(room, &format!("{room}/amy"), &xml, &user);
        let changes = registry.take_roster_changes();
        assert_eq!(changes[0].1.iter().map(|p| p.nick.as_str()).collect::<Vec<_>>(), ["me"]);
    }

    #[test]
    fn roster_fields_only_ever_hold_known_values_however_large_the_stanza() {
        let room = "room@conference.example.org";
        let mut registry = Registry::default();
        registry.reset(room);
        registry.take_roster_changes();
        // The restricted XML parser already refuses large attribute values; element text such as
        // <show> is accepted up to the stanza limit, so that is where the large value arrives.
        let huge_text = "x".repeat(200_000);
        let long_attribute = "y".repeat(1_000);
        let (xml, user) = occupant_presence(
            room,
            "mallory",
            &format!("<show>{huge_text}</show>"),
            "",
            &format!("<item affiliation='{long_attribute}' role='{long_attribute}'/>"),
        );
        registry.presence(room, &format!("{room}/mallory"), &xml, &user);
        let people = registry.take_roster_changes().pop().unwrap().1;
        let mallory = &people[0];
        assert_eq!((mallory.affiliation.as_str(), mallory.role.as_str(), mallory.show.as_str()), ("none", "participant", ""));
        // The real values still come through unchanged.
        for (show, affiliation, role) in [("away", "owner", "moderator"), ("dnd", "outcast", "visitor"), ("chat", "member", "none"), ("xa", "admin", "participant")] {
            let (xml, user) = occupant_presence(room, "p", &format!("<show>{show}</show>"), "", &format!("<item affiliation='{affiliation}' role='{role}'/>"));
            registry.presence(room, &format!("{room}/p"), &xml, &user);
            let people = registry.take_roster_changes().pop().unwrap().1;
            let p = people.iter().find(|p| p.nick == "p").unwrap();
            assert_eq!((p.show.as_str(), p.affiliation.as_str(), p.role.as_str()), (show, affiliation, role));
        }
        // Unknown values never reach the encryption-recipient bookkeeping either.
        assert!(registry.rooms[room].occupants.values().all(|(_, a)| AFFILIATIONS.contains(&a.as_str()) || a.is_empty()));
    }

    #[test]
    fn leaving_a_room_reports_an_empty_roster() {
        let room = "room@conference.example.org";
        let mut registry = Registry::default();
        registry.reset(room);
        let (xml, user) = occupant_presence(room, "amy", "", "", "<item affiliation='member' role='participant'/>");
        registry.presence(room, &format!("{room}/amy"), &xml, &user);
        registry.take_roster_changes();
        registry.remove(room);
        assert_eq!(registry.take_roster_changes(), vec![(room.to_owned(), vec![])]);
        assert!(registry.take_roster_changes().is_empty());
    }

    #[test]
    fn public_rooms_are_rejected_from_their_features_before_member_lists_are_requested() {
        let info = |features: &[&str]| -> Element {
            let features: String = features
                .iter()
                .map(|feature| format!("<feature var='{feature}'/>"))
                .collect();
            format!("<query xmlns='{DISCO}'>{features}</query>").parse().unwrap()
        };
        assert!(matches!(
            require_private(&info(&["muc_open", "muc_semianonymous", "muc_unmoderated"])),
            Err(Error::NotPrivate)
        ));
        assert!(matches!(
            require_private(&info(&["muc_membersonly"])),
            Err(Error::NotPrivate)
        ));
        assert!(require_private(&info(&["muc_membersonly", "muc_nonanonymous"])).is_ok());
    }

    #[test]
    fn admitted_affiliation_changes_keep_complete_recipients_but_revocation_blocks() {
        let room = "room@conference.example.org";
        let owner = "owner@example.org";
        for presence_affiliation in ["member", "admin", "owner", "none", "outcast"] {
            for listed in [Affiliation::Member, Affiliation::Admin, Affiliation::Owner] {
                let mut rooms = Rooms::new(owner.into());
                rooms.join(room, Some("own")).unwrap();
                let own: Element = format!("<presence xmlns='jabber:client' from='{room}/own'><x xmlns='http://jabber.org/protocol/muc#user'><item jid='{owner}/desktop' affiliation='member' role='participant'/><status code='110'/></x></presence>").parse().unwrap();
                rooms.presence(&own);
                let other: Element = format!("<presence xmlns='jabber:client' from='{room}/buddy'><x xmlns='http://jabber.org/protocol/muc#user'><item jid='buddy@example.org/phone' affiliation='{presence_affiliation}' role='participant'/></x></presence>").parse().unwrap();
                rooms.presence(&other);
                let revision = rooms.begin_member_refresh(room).unwrap();
                rooms.member_refresh_finished(
                    room,
                    revision,
                    Ok(MemberSnapshot {
                        room: room.into(),
                        affiliations: [
                            (owner.into(), Affiliation::Member),
                            ("buddy@example.org".into(), listed),
                        ]
                        .into(),
                    }),
                );
                assert_eq!(
                    rooms.recipients(room).is_ok(),
                    matches!(presence_affiliation, "member" | "admin" | "owner")
                );
                // A complete list still has to contain each identified occupant.
                let revision = rooms.recipient_revision(room).unwrap();
                assert!(
                    rooms
                        .install_recipients(
                            room,
                            revision,
                            MemberSnapshot {
                                room: room.into(),
                                affiliations: [(owner.into(), Affiliation::Member)].into()
                            }
                        )
                        .is_err()
                );
            }
        }
    }

    #[test]
    fn multisession_presence_confirms_join_and_keeps_recipient_identity() {
        let room = "room@conference.example.org";
        let owner = "owner@example.org";
        let mut rooms = Rooms::new(owner.into());
        rooms.join(room, Some("own")).unwrap();
        let presence = |nick: &str, author: &str, own: bool| -> Element {
            format!("<presence xmlns='jabber:client' from='{room}/{nick}' to='{owner}/desktop'><x xmlns='http://jabber.org/protocol/muc#user'><status code='100'/><item jid='{author}/phone' affiliation='member' role='participant'/><item jid='{author}/desktop' affiliation='member' role='participant'/>{}</x></presence>",if own {"<status code='110'/>"} else {""}).parse().unwrap()
        };
        assert!(
            rooms
                .presence(&presence("buddy", "buddy@example.org", false))
                .is_none()
        );
        let mut jobs = manage::Pending::default();
        let (reply, mut answer) = tokio::sync::oneshot::channel();
        jobs.insert(room.into(), rooms.join_id(room).unwrap(), reply);
        let joined = rooms
            .presence(&presence("own", owner, true))
            .expect("accept consistent resource items");
        jobs.changed(&rooms, room);
        assert!(joined.joined && joined.can_send);
        assert_eq!(answer.try_recv().unwrap().unwrap().nick, "own");
        let revision = rooms
            .begin_member_refresh(room)
            .expect("multi-item presence must not invalidate identity");
        rooms.member_refresh_finished(
            room,
            revision,
            Ok(MemberSnapshot {
                room: room.into(),
                affiliations: [
                    (owner.into(), Affiliation::Member),
                    ("buddy@example.org".into(), Affiliation::Member),
                ]
                .into(),
            }),
        );
        assert_eq!(rooms.recipients(room).unwrap().members.len(), 2);
        let message: Element =
            format!("<message xmlns='jabber:client' from='{room}/buddy' type='groupchat'/>")
                .parse()
                .unwrap();
        assert_eq!(
            rooms.sender(&message, false).unwrap().author,
            "buddy@example.org"
        );
    }
    #[test]
    fn multisession_self_presence_rejects_conflicting_items() {
        let room = "room@conference.example.org";
        let owner = "owner@example.org";
        for second in [
            "jid='attacker@example.org/phone' affiliation='member' role='participant'",
            "jid='owner@example.org/phone' affiliation='owner' role='participant'",
            "jid='owner@example.org/phone' affiliation='member' role='moderator'",
            "affiliation='member' role='participant'",
            "jid='invalid jid' affiliation='member' role='participant'",
            "jid='owner@example.org/phone' affiliation='member' role='participant' nick='other'",
        ] {
            let mut rooms = Rooms::new(owner.into());
            rooms.join(room, Some("own")).unwrap();
            let xml: Element = format!("<presence xmlns='jabber:client' from='{room}/own'><x xmlns='http://jabber.org/protocol/muc#user'><item jid='{owner}/desktop' affiliation='member' role='participant'/><item {second}/><status code='110'/></x></presence>").parse().unwrap();
            assert!(
                rooms.presence(&xml).is_none(),
                "reject inconsistent identity/permission data"
            );
            assert!(!rooms.is_joined(room));
        }
        let xml: Element = format!(
            "<x xmlns='http://jabber.org/protocol/muc#user'>{}</x>",
            format!("<item jid='{owner}/resource' role='participant' affiliation='member'/>")
                .repeat(129)
        )
        .parse()
        .unwrap();
        assert!(user_item(&xml).is_err(), "resource list must be bounded");
    }

    #[test]
    fn recipient_snapshot_tracks_prejoin_occupants_and_fences_lifecycle() {
        let room = "room@conference.example.org";
        let owner = "owner@example.org";
        let mut rooms = Rooms::new(owner.into());
        rooms.join(room, Some("own")).unwrap();
        let presence = |nick, jid: Option<&str>, own| {
            let jid = jid.map(|jid| format!(" jid='{jid}'")).unwrap_or_default();
            let status = if own { "<status code='110'/>" } else { "" };
            let affiliation = if own { "owner" } else { "member" };
            format!("<presence xmlns='jabber:client' from='{room}/{nick}'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='{affiliation}' role='participant'{jid}/>{status}</x></presence>").parse::<Element>().unwrap()
        };
        rooms.presence(&presence("buddy", Some("buddy@example.org/phone"), false));
        assert!(rooms.begin_member_refresh(room).is_none());
        rooms.presence(&presence("own", Some(owner), true));
        let snapshot = MemberSnapshot {
            room: room.into(),
            affiliations: [
                (owner.into(), Affiliation::Owner),
                ("buddy@example.org".into(), Affiliation::Member),
                ("offline@example.org".into(), Affiliation::Member),
            ]
            .into(),
        };
        let revision = rooms.begin_member_refresh(room).unwrap();
        rooms.member_refresh_finished(room, revision, Ok(snapshot.clone()));
        assert_eq!(rooms.recipients(room).unwrap().members.len(), 3);
        let mut mismatched = snapshot.clone();
        mismatched
            .affiliations
            .insert("buddy@example.org".into(), Affiliation::Admin);
        rooms.configuration_changed(&format!("<message xmlns='jabber:client' from='{room}' type='groupchat'><x xmlns='http://jabber.org/protocol/muc#user'><status code='104'/></x></message>").parse().unwrap());
        let changed = rooms.begin_member_refresh(room).unwrap();
        rooms.member_refresh_finished(room, changed, Ok(mismatched));
        assert!(
            rooms.recipients(room).is_ok(),
            "an affiliation change between admitted roles does not remove membership"
        );
        let message: Element =
            format!("<message xmlns='jabber:client' from='{room}/buddy' type='groupchat'/>")
                .parse()
                .unwrap();
        assert_eq!(
            rooms.sender(&message, false).unwrap().author,
            "buddy@example.org"
        );
        assert!(
            rooms.sender(&message, true).is_err(),
            "history cannot use today's nickname map"
        );
        rooms.presence(&presence("unidentified", None, false));
        let pending = rooms.begin_member_refresh(room).unwrap();
        rooms.presence(&presence("unidentified", Some("new@example.org"), false));
        rooms.member_refresh_finished(room, pending, Ok(snapshot.clone()));
        assert!(
            rooms.recipients(room).is_err(),
            "changed membership invalidates an in-flight result"
        );
        let replacement = rooms.begin_member_refresh(room).unwrap();
        assert_ne!(replacement, pending);
        rooms.member_refresh_finished(room, replacement, Ok(snapshot.clone()));
        assert!(
            rooms.recipients(room).is_err(),
            "every visible occupant must be in all-member lists"
        );
        rooms.disconnect();
        rooms.join(room, Some("own")).unwrap();
        rooms.presence(&presence("own", Some(owner), true));
        let rejoined = rooms.begin_member_refresh(room).unwrap();
        assert_ne!(rejoined, replacement);
        rooms.member_refresh_finished(room, replacement, Ok(snapshot.clone()));
        assert!(
            rooms.recipients(room).is_err(),
            "old session results cannot attach to a rejoin"
        );
        rooms.member_refresh_finished(room, rejoined, Ok(snapshot));
        assert!(rooms.recipients(room).is_ok());
        rooms.configuration_changed(&format!("<message xmlns='jabber:client' from='{room}' type='groupchat'><delay xmlns='urn:xmpp:delay' stamp='2026-01-01T00:00:00Z'/><x xmlns='http://jabber.org/protocol/muc#user'><status code='104'/></x></message>").parse().unwrap());
        assert!(
            rooms.recipients(room).is_ok(),
            "historical configuration cannot invalidate live membership"
        );
        rooms.configuration_changed(&format!("<message xmlns='jabber:client' from='{room}' type='groupchat'><x xmlns='http://jabber.org/protocol/muc#user'><status code='104'/></x></message>").parse().unwrap());
        let renaming = rooms.begin_member_refresh(room).unwrap();
        rooms.presence(&format!("<presence xmlns='jabber:client' from='{room}/own' type='unavailable'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='owner' role='none' jid='{owner}' nick='renamed'/><status code='110'/><status code='303'/></x></presence>").parse().unwrap());
        rooms.member_refresh_finished(room, renaming, Err(Error::Invalid));
        rooms.presence(&presence("renamed", Some(owner), true));
        assert!(
            rooms.begin_member_refresh(room).is_some(),
            "nickname changes cannot strand an old in-flight query"
        );
    }
    #[test]
    fn complete_lists_reject_ambiguous_or_incomplete_identity() {
        let info: Element = format!("<query xmlns='{DISCO}'><feature var='muc_nonanonymous'/><feature var='muc_membersonly'/></query>").parse().unwrap();
        let list = |affiliation, jid| {
            format!(
                "<query xmlns='{ADMIN}'><item affiliation='{affiliation}' jid='{jid}'/></query>"
            )
            .parse::<Element>()
            .unwrap()
        };
        let empty: Element = format!("<query xmlns='{ADMIN}'/>").parse().unwrap();
        let lists = [
            list("member", "offline@example.org"),
            empty.clone(),
            list("owner", "owner@example.org"),
        ];
        let snapshot =
            complete("room@conference.example.org", info.clone(), lists.clone()).unwrap();
        assert_eq!(snapshot.affiliations.len(), 2);
        assert!(
            complete(
                "room@conference.example.org",
                info.clone(),
                [
                    lists[0].clone(),
                    empty.clone(),
                    list("owner", "offline@example.org")
                ]
            )
            .is_err()
        );
        assert!(
            parse_list(
                &list("member", "user@example.org/resource"),
                Affiliation::Member
            )
            .is_err()
        );
        assert!(parse_list(&list("admin", "user@example.org"), Affiliation::Member).is_err());
        assert!(parse_list(&list("member", "example.org"), Affiliation::Member).is_err());
        let anonymous: Element =
            format!("<query xmlns='{DISCO}'><feature var='muc_membersonly'/></query>")
                .parse()
                .unwrap();
        assert!(complete("room@conference.example.org", anonymous, lists).is_err());
    }

    /// A member list that loaded fine is still unusable when someone currently in the room hides
    /// their address; the error names that occupant instead of the generic one.
    #[test]
    fn an_occupant_without_a_disclosed_address_is_named_in_the_error() {
        let room = "room@conference.example.org";
        let owner = "owner@example.org";
        let mut rooms = Rooms::new(owner.into());
        rooms.join(room, Some("own")).unwrap();
        let presence = |nick: &str, jid: Option<&str>, affiliation: &str, own: bool| {
            let jid = jid.map(|jid| format!(" jid='{jid}'")).unwrap_or_default();
            let status = if own { "<status code='110'/>" } else { "" };
            format!("<presence xmlns='jabber:client' from='{room}/{nick}'><x xmlns='http://jabber.org/protocol/muc#user'><item affiliation='{affiliation}' role='participant'{jid}/>{status}</x></presence>").parse::<Element>().unwrap()
        };
        rooms.presence(&presence("own", Some(owner), "owner", true));
        let snapshot = MemberSnapshot {
            room: room.into(),
            affiliations: [(owner.into(), Affiliation::Owner), ("buddy@example.org".into(), Affiliation::Member)].into(),
        };
        let revision = rooms.begin_member_refresh(room).unwrap();
        rooms.member_refresh_finished(room, revision, Ok(snapshot.clone()));
        assert!(rooms.recipients(room).is_ok(), "the listed members alone are fine");

        rooms.presence(&presence("lurker", None, "none", false));
        let revision = rooms.begin_member_refresh(room).unwrap();
        rooms.member_refresh_finished(room, revision, Ok(snapshot));
        let error = rooms.recipients(room).unwrap_err();
        assert_eq!(error, Error::OccupantNotListed("lurker".into()));
        assert_eq!(
            error.to_string(),
            "lurker is in this room but is not a listed member or hides their address, so the message cannot be encrypted for them"
        );
    }

    // ---- XEP-0317 hats ------------------------------------------------------------------

    const ROOM: &str = "room@conference.example.org";
    const HATS: &str = "<hats xmlns='urn:xmpp:hats:0'><hat title='Host' uri='urn:h' hue='120'/></hats>";

    fn join(registry: &mut Registry, nick: &str, extra: &str) {
        let (xml, user) = occupant_presence(ROOM, nick, extra, "", "<item affiliation='none' role='participant'/>");
        registry.presence(ROOM, &format!("{ROOM}/{nick}"), &xml, &user);
    }
    fn roster(registry: &mut Registry) -> Vec<Participant> {
        registry.take_roster_changes().pop().map(|(_, people)| people).unwrap_or_default()
    }
    fn hats_of(people: &[Participant], nick: &str) -> Vec<String> {
        people.iter().find(|p| p.nick == nick).unwrap().hats.iter().map(|h| h.title.clone()).collect()
    }

    #[test]
    fn hats_are_hidden_until_the_room_advertises_support() {
        let mut registry = Registry::default();
        registry.reset(ROOM);
        registry.take_roster_changes();
        join(&mut registry, "amy", HATS);
        let people = roster(&mut registry);
        assert!(hats_of(&people, "amy").is_empty(), "an unsupported room's hats are not shown");
        // Nothing about the stanza itself was lost: it is just not trusted yet.
        registry.set_hats(ROOM, true);
        assert_eq!(hats_of(&roster(&mut registry), "amy"), ["Host"]);
    }

    #[test]
    fn a_forged_hat_in_a_room_without_hats_never_reaches_the_screen() {
        let mut registry = Registry::default();
        registry.reset(ROOM);
        registry.take_roster_changes();
        // A plain occupant claims to be an administrator in their own presence.
        join(&mut registry, "mallory", "<hats xmlns='urn:xmpp:hats:0'><hat title='Server Admin' uri='urn:admin' hue='0'/></hats>");
        join(&mut registry, "bob", "");
        let people = roster(&mut registry);
        assert!(people.iter().all(|p| p.hats.is_empty()));
        assert_eq!(people.len(), 2, "they are still listed");
    }

    #[test]
    fn support_learned_before_or_after_the_roster_gives_the_same_result() {
        for early in [true, false] {
            let mut registry = Registry::default();
            if early {
                registry.set_hats(ROOM, true);
            }
            registry.reset(ROOM);
            registry.take_roster_changes();
            join(&mut registry, "amy", HATS);
            if !early {
                registry.set_hats(ROOM, true);
            }
            assert_eq!(hats_of(&roster(&mut registry), "amy"), ["Host"], "early: {early}");
        }
    }

    #[test]
    fn learning_of_support_reports_the_roster_again_and_only_once() {
        let mut registry = Registry::default();
        registry.reset(ROOM);
        join(&mut registry, "amy", HATS);
        registry.take_roster_changes();
        assert!(registry.take_roster_changes().is_empty());
        registry.set_hats(ROOM, true);
        assert_eq!(roster(&mut registry).len(), 1, "reported so the hats appear");
        registry.set_hats(ROOM, true);
        assert!(registry.take_roster_changes().is_empty(), "same news is not repeated");
        registry.set_hats(ROOM, false);
        let people = roster(&mut registry);
        assert!(hats_of(&people, "amy").is_empty(), "withdrawn support hides them again");
    }

    #[test]
    fn support_survives_a_roster_reset_and_ends_when_the_room_does() {
        let mut registry = Registry::default();
        registry.set_hats(ROOM, true);
        registry.reset(ROOM);
        registry.reset(ROOM);
        join(&mut registry, "amy", HATS);
        assert_eq!(hats_of(&roster(&mut registry), "amy"), ["Host"]);
        registry.remove(ROOM);
        registry.reset(ROOM);
        join(&mut registry, "amy", HATS);
        assert!(hats_of(&roster(&mut registry), "amy").is_empty(), "leaving forgets the room's support");
        registry.set_hats(ROOM, true);
        registry.clear();
        registry.reset(ROOM);
        join(&mut registry, "amy", HATS);
        assert!(hats_of(&roster(&mut registry), "amy").is_empty(), "disconnecting forgets all of it");
        registry.set_hats("elsewhere@conference.example.org", true);
        registry.reset(ROOM);
        join(&mut registry, "amy", HATS);
        assert!(hats_of(&roster(&mut registry), "amy").is_empty(), "support is per room");
    }

    #[test]
    fn changing_hats_changes_the_roster_and_repeating_them_does_not() {
        let mut registry = Registry::default();
        registry.set_hats(ROOM, true);
        registry.reset(ROOM);
        registry.take_roster_changes();
        join(&mut registry, "amy", HATS);
        registry.take_roster_changes();
        join(&mut registry, "amy", HATS);
        assert!(registry.take_roster_changes().is_empty(), "an identical presence is not news");
        join(&mut registry, "amy", "<hats xmlns='urn:xmpp:hats:0'><hat title='Host' uri='urn:h' hue='121'/></hats>");
        assert_eq!(roster(&mut registry).len(), 1, "a different hue is");
        join(&mut registry, "amy", "");
        assert!(hats_of(&roster(&mut registry), "amy").is_empty(), "taking the hat off is");
    }

    #[test]
    fn hostile_hats_are_cleaned_in_the_roster_and_cannot_flood_it() {
        let mut registry = Registry::default();
        registry.set_hats(ROOM, true);
        registry.reset(ROOM);
        registry.take_roster_changes();
        let many: String = (0..100).map(|i| format!("<hat title='H{i}' uri='u{i}' hue='nan'/>")).collect();
        join(&mut registry, "amy", &format!("<hats xmlns='urn:xmpp:hats:0'><hat title='\u{202e}Own\u{200b}er' uri='o'/>{many}</hats>"));
        let people = roster(&mut registry);
        let amy = people.iter().find(|p| p.nick == "amy").unwrap();
        assert_eq!(amy.hats.len(), crate::rooms::hats::MAX_HATS);
        assert_eq!(amy.hats[0].title, "Owner");
        assert!(amy.hats.iter().all(|h| h.hue().is_none()));
    }

    #[test]
    fn an_unavailable_presence_removes_the_person_with_their_hats() {
        let mut registry = Registry::default();
        registry.set_hats(ROOM, true);
        registry.reset(ROOM);
        join(&mut registry, "amy", HATS);
        registry.take_roster_changes();
        let (xml, user) = occupant_presence(ROOM, "amy", "", " type='unavailable'", "<item affiliation='none' role='none'/>");
        registry.presence(ROOM, &format!("{ROOM}/amy"), &xml, &user);
        assert!(roster(&mut registry).is_empty());
    }
}
