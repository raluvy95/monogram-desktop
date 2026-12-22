//! Versioned client-service wire protocol.
//!
//! The client and the long-lived service exchange serialisable request, reply and event
//! envelopes. The existing [`Command`] / [`BackendEvent`] API remains the in-process view;
//! this module translates it at the boundary. Private signing/ratchet keys and account
//! passwords live only in the service and are never part of a wire event or reply.
use crate::{
    avatar::{self, Avatar},
    blocking,
    contact_access,
    crypto::{
        self,
        journal,
        legacy::service as legacy_service,
        pq::{self, service as pq_service},
        service as crypto_service,
    },
    encryption_policy::Mode,
    iq,
    model::Message,
    profiles::Profile,
    rooms::{
        self, BookmarkInfo, LocalBookmark, Password,
        invitations::{Incoming, Kind as InvitationKind},
        members::Participant,
    },
    stories,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::mpsc as std_mpsc,
};
use tokio::sync::{mpsc as tokio_mpsc, oneshot};
use tokio_xmpp::minidom::Element;
use zeroize::Zeroizing;

pub const PROTOCOL_VERSION: u32 = 1;

/// Serialised key/fingerprint for the public identity key shown in device review.
///
/// Wire frames carry the hex fingerprint only; raw `[u8; 32]` arrays are never in JSON.
pub mod key_hex {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(key: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&crate::crypto::lifecycle::hex(key))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
        let text = String::deserialize(deserializer)?;
        super::parse_hex_key(&text).map_err(serde::de::Error::custom)
    }
}

fn parse_hex_key(text: &str) -> Result<[u8; 32], String> {
    if text.len() != 64 {
        return Err("invalid key fingerprint length".into());
    }
    let mut key = [0u8; 32];
    for (index, pair) in text.as_bytes().chunks_exact(2).enumerate() {
        let pair = std::str::from_utf8(pair).map_err(|_| "invalid fingerprint")?;
        key[index] = u8::from_str_radix(pair, 16).map_err(|_| "invalid fingerprint")?;
    }
    Ok(key)
}

fn keys_to_wire(keys: &BTreeMap<String, BTreeMap<u32, [u8; 32]>>) -> BTreeMap<String, BTreeMap<u32, String>> {
    keys.iter()
        .map(|(peer, devices)| {
            (
                peer.clone(),
                devices
                    .iter()
                    .map(|(device, key)| (*device, crate::crypto::lifecycle::hex(key)))
                    .collect(),
            )
        })
        .collect()
}

fn keys_from_wire(keys: BTreeMap<String, BTreeMap<u32, String>>) -> Result<BTreeMap<String, BTreeMap<u32, [u8; 32]>>, WireError> {
    keys.into_iter()
        .map(|(peer, devices)| {
            let devices = devices
                .into_iter()
                .map(|(device, key)| parse_hex_key(&key).map(|key| (device, key)))
                .collect::<Result<BTreeMap<_, _>, _>>()
                .map_err(|error| WireError::Protocol(error))?;
            Ok((peer, devices))
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireError {
    VersionMismatch(String),
    Protocol(String),
    Unsupported(String),
    Transport(String),
}
impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VersionMismatch(message)
            | Self::Protocol(message)
            | Self::Unsupported(message)
            | Self::Transport(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for WireError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Client,
    Service,
}
impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Client => "client",
            Self::Service => "service",
        })
    }
}

/// Human-readable version rejection naming which side to restart.
pub fn version_mismatch_message(local_side: Side, local: u32, remote: u32) -> String {
    let remote_side = match local_side {
        Side::Client => Side::Service,
        Side::Service => Side::Client,
    };
    let restart = if local > remote {
        remote_side
    } else {
        local_side
    };
    format!(
        "Protocol version mismatch: the {local_side} uses version {local}, but the {remote_side} uses version {remote}. Restart the Monogram {restart}."
    )
}

pub fn check_version(local_side: Side, local: u32, remote: u32) -> Result<(), WireError> {
    if local == remote {
        Ok(())
    } else {
        Err(WireError::VersionMismatch(version_mismatch_message(
            local_side, local, remote,
        )))
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "type", content = "data")]
pub enum Frame {
    Hello { version: u32, role: String },
    HelloAck { version: u32 },
    Reject { expected: u32, got: u32, message: String },
    Request { version: u32, id: u64, command: WireCommand },
    Reply { version: u32, id: u64, reply: WireReply },
    Event { version: u32, generation: u64, owner: String, event: crate::protocol::BackendEvent },
}

pub fn encode_frame(frame: &Frame) -> Result<String, WireError> {
    serde_json::to_string(frame).map_err(|error| WireError::Protocol(error.to_string()))
}

pub fn encode_event(
    generation: u64,
    owner: String,
    event: crate::protocol::BackendEvent,
) -> Result<String, WireError> {
    encode_frame(&Frame::Event {
        version: PROTOCOL_VERSION,
        generation,
        owner,
        event,
    })
}

pub fn decode_frame(text: &str) -> Result<Frame, WireError> {
    serde_json::from_str(text).map_err(|error| WireError::Protocol(format!("invalid wire frame: {error}")))
}

/// Check the version carried by an incoming request/reply/event/hello frame.
pub fn validate_frame_version(frame: &Frame, local_side: Side) -> Result<(), WireError> {
    let version = match frame {
        Frame::Hello { version, .. }
        | Frame::HelloAck { version }
        | Frame::Request { version, .. }
        | Frame::Reply { version, .. }
        | Frame::Event { version, .. } => Some(*version),
        Frame::Reject { .. } => None,
    };
    if let Some(remote) = version {
        check_version(local_side, PROTOCOL_VERSION, remote)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Client -> service commands
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "command", content = "data")]
pub enum WireCommand {
    Profile { peer: String },
    StoriesFetch { peer: String },
    StoryPublish { entry: stories::Entry },
    StoryRetract { id: String },
    ChooseEncryption { peer: String, skip_unreachable: bool },
    Crypto(WireModernRequest),
    Legacy(WireLegacyRequest),
    PqCrypto(WirePqRequest),
    LoadRoomBookmarks,
    UpdateRoomChoices(Vec<LocalBookmark>),
    RoomServices,
    CreateRoom { service: String, title: String, nick: String },
    JoinExistingRoom { peer: String, nick: String, password: Option<String> },
    LeaveRoom { peer: String },
    InviteRoom { peer: String, members: Vec<String> },
    KickRoom { peer: String, participant: Participant },
    RemoveRoomMember { peer: String, address: String },
    JoinRoom { peer: String, nick: Option<String> },
    ReviewRoom { peer: String },
    Avatar { peer: String, source: avatar::Source },
    Wire { xml: String },
    Iq { to: String, kind: iq::Kind, payload: String },
    Send { peer: String, message: Message, quote: String },
    History { peer: String, before: String },
    PreviewHistory { peer: String, start: String, end: String },
    Typing { peer: String, composing: bool },
    BlockingList,
    BlockContact { peer: String, blocked: bool },
    ContactAccessState { peer: String },
    ContactAccess { peer: String, action: contact_access::Action },
    Authorize { peer: String, allow: bool },
    Displayed { peer: String, id: String },
    DisplayedPolicy { enabled: bool, revision: u64 },
    FlushDisplayed,
    Receipt { peer: String, id: String },
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "request", content = "data")]
pub enum WireModernRequest {
    Enable,
    Probe { peer: String },
    Review(String),
    RefreshTrust(String),
    Decide { keys: BTreeMap<String, BTreeMap<u32, String>>, approve: bool },
    Accepted { token: journal::Token },
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "request", content = "data")]
pub enum WireLegacyRequest {
    Enable,
    Probe { peer: String },
    Review(String),
    ReviewRoom { peer: String, members: BTreeSet<String> },
    RefreshTrust(String),
    Decide { keys: BTreeMap<String, BTreeMap<u32, String>>, approve: bool },
    Accepted { token: journal::Token },
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "request", content = "data")]
pub enum WirePqRequest {
    Enable,
    Probe { peer: String },
    Review(String),
    RefreshTrust(String),
    Decide { keys: BTreeMap<String, BTreeMap<u32, String>>, approve: bool },
    Accepted { token: pq::wire::Token },
}

#[derive(Debug)]
pub enum ClientPending {
    Profile(oneshot::Sender<Result<Profile, &'static str>>),
    StoriesFetch(oneshot::Sender<stories::Result<Vec<stories::Entry>>>),
    StoryPublish(oneshot::Sender<stories::Result<stories::Entry>>),
    StoryRetract(oneshot::Sender<stories::Result<()>>),
    ChooseEncryption(oneshot::Sender<crypto::Result<Mode>>),
    RoomServices(oneshot::Sender<Result<Vec<String>, rooms::Error>>),
    CreateRoom(oneshot::Sender<Result<BookmarkInfo, rooms::Error>>),
    JoinExistingRoom(oneshot::Sender<Result<BookmarkInfo, rooms::Error>>),
    LeaveRoom(oneshot::Sender<Result<(), rooms::Error>>),
    InviteRoom(oneshot::Sender<Result<Vec<String>, rooms::Error>>),
    KickRoom(oneshot::Sender<Result<(), rooms::Error>>),
    RemoveRoomMember(oneshot::Sender<Result<(), rooms::Error>>),
    Avatar(oneshot::Sender<Result<Option<Avatar>, avatar::Error>>),
    Wire(oneshot::Sender<bool>),
    Iq(oneshot::Sender<iq::Reply>),
    PreviewHistory(oneshot::Sender<bool>),
    BlockingList(oneshot::Sender<Result<blocking::Snapshot, String>>),
    BlockContact(oneshot::Sender<Result<blocking::Snapshot, String>>),
    ContactAccessState(oneshot::Sender<Result<contact_access::State, String>>),
    ContactAccess(oneshot::Sender<Result<contact_access::State, String>>),
    Authorize(oneshot::Sender<Result<(), String>>),
    CryptoProbe(oneshot::Sender<crypto::Result<bool>>),
    LegacyProbe(oneshot::Sender<crypto::Result<bool>>),
    PqProbe(oneshot::Sender<crypto::Result<bool>>),
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "tool", content = "data")]
pub enum WireTools {
    Nothing,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(tag = "reply", content = "data")]
pub enum WireReply {
    Profile(Result<Profile, String>),
    StoriesFetch(Result<Vec<stories::Entry>, stories::Error>),
    StoryPublish(Result<stories::Entry, stories::Error>),
    StoryRetract(Result<(), stories::Error>),
    ChooseEncryption(Result<Mode, WireCryptoError>),
    RoomServices(Result<Vec<String>, rooms::Error>),
    CreateRoom(Result<BookmarkInfo, rooms::Error>),
    JoinExistingRoom(Result<BookmarkInfo, rooms::Error>),
    LeaveRoom(Result<(), rooms::Error>),
    InviteRoom(Result<Vec<String>, rooms::Error>),
    KickRoom(Result<(), rooms::Error>),
    RemoveRoomMember(Result<(), rooms::Error>),
    Avatar(Result<Option<WireAvatar>, avatar::Error>),
    Wire(bool),
    Iq(Result<Option<String>, iq::Error>),
    PreviewHistory(bool),
    Blocking(Result<blocking::Snapshot, String>),
    ContactAccess(Result<contact_access::State, String>),
    Authorize(Result<(), String>),
    CryptoProbe(Result<bool, WireCryptoError>),
    LegacyProbe(Result<bool, WireCryptoError>),
    PqProbe(Result<bool, WireCryptoError>),
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct WireAvatar {
    pub bytes: Vec<u8>,
    pub pep: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct WireBundleFor {
    pub protocol: String,
    pub peer: String,
    pub device: Option<u32>,
}

/// Sanitised crypto error at the boundary. SQLite/OpenSSL internals never cross the wire.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "kind", content = "data")]
pub enum WireCryptoError {
    Invalid(String),
    Native(i32),
    Storage,
    Crypto,
    TrustRequired,
    OwnDeviceTrustRequired,
    Changed,
    Incomplete,
    Vault,
    Unavailable(String),
    ContactAuthorization(String),
    Uncertain,
    InvalidBundle(Option<WireBundleFor>),
}

impl From<&crypto::Error> for WireCryptoError {
    fn from(error: &crypto::Error) -> Self {
        match error {
            crypto::Error::Invalid(reason) => Self::Invalid((*reason).into()),
            crypto::Error::Native(code) => Self::Native(*code),
            crypto::Error::Storage(_) => Self::Storage,
            crypto::Error::Crypto(_) => Self::Crypto,
            crypto::Error::TrustRequired => Self::TrustRequired,
            crypto::Error::OwnDeviceTrustRequired => Self::OwnDeviceTrustRequired,
            crypto::Error::Changed => Self::Changed,
            crypto::Error::Incomplete => Self::Incomplete,
            crypto::Error::Vault => Self::Vault,
            crypto::Error::Unavailable(reason) => Self::Unavailable((*reason).into()),
            crypto::Error::ContactAuthorization(peer) => Self::ContactAuthorization(peer.clone()),
            crypto::Error::Uncertain => Self::Uncertain,
            crypto::Error::InvalidBundle(who) => Self::InvalidBundle(who.as_ref().map(|who| WireBundleFor {
                protocol: who.protocol.into(),
                peer: who.peer.clone(),
                device: who.device,
            })),
        }
    }
}

fn static_str(value: &str) -> &'static str {
    // Error variants require &'static str. Never intern untrusted wire strings
    // (which would both leak memory and reflect arbitrary private data into the UI).
    match value {
        "Connect to load profile details." => "Connect to load profile details.",
        "Invalid profile address" => "Invalid profile address",
        "Invalid profile response" => "Invalid profile response",
        "Could not load this profile. Check your connection and try again." =>
            "Could not load this profile. Check your connection and try again.",
        "Request was interrupted" => "Request was interrupted",
        "Connection interrupted" => "Connection interrupted",
        "Connect before checking encryption" => "Connect before checking encryption",
        _ => "Request was interrupted",
    }
}

impl From<WireCryptoError> for crypto::Error {
    fn from(error: WireCryptoError) -> Self {
        match error {
            WireCryptoError::Invalid(reason) => crypto::Error::Invalid(static_str(&reason)),
            WireCryptoError::Native(code) => crypto::Error::Native(code),
            WireCryptoError::Storage => crypto::Error::Incomplete,
            WireCryptoError::Crypto => crypto::Error::Incomplete,
            WireCryptoError::TrustRequired => crypto::Error::TrustRequired,
            WireCryptoError::OwnDeviceTrustRequired => crypto::Error::OwnDeviceTrustRequired,
            WireCryptoError::Changed => crypto::Error::Changed,
            WireCryptoError::Incomplete => crypto::Error::Incomplete,
            WireCryptoError::Vault => crypto::Error::Vault,
            WireCryptoError::Unavailable(reason) => crypto::Error::Unavailable(static_str(&reason)),
            WireCryptoError::ContactAuthorization(peer) => crypto::Error::ContactAuthorization(peer),
            WireCryptoError::Uncertain => crypto::Error::Uncertain,
            WireCryptoError::InvalidBundle(who) => {
                crypto::Error::InvalidBundle(who.map(|who| crypto::BundleFor {
                    protocol: static_str(&who.protocol),
                    peer: who.peer,
                    device: who.device,
                }))
            }
        }
    }
}

fn element_text(element: &Element) -> String {
    String::from(element)
}

fn parse_element(text: &str) -> Result<Element, WireError> {
    text.parse::<Element>()
        .map_err(|_| WireError::Protocol("invalid XML element in wire payload".into()))
}

pub fn encode_command(
    command: crate::protocol::Command,
    id: u64,
) -> Result<(WireCommand, Option<(u64, ClientPending)>), WireError> {
    use crate::protocol::Command;
    let (wire, pending) = match command {
        Command::Profile { peer, reply } => (WireCommand::Profile { peer }, Some(ClientPending::Profile(reply))),
        Command::StoriesFetch { peer, reply } => (
            WireCommand::StoriesFetch { peer },
            Some(ClientPending::StoriesFetch(reply)),
        ),
        Command::StoryPublish { entry, reply } => (
            WireCommand::StoryPublish { entry },
            Some(ClientPending::StoryPublish(reply)),
        ),
        Command::StoryRetract { id, reply } => (
            WireCommand::StoryRetract { id },
            Some(ClientPending::StoryRetract(reply)),
        ),
        Command::ChooseEncryption {
            peer,
            reply,
            skip_unreachable,
        } => (
            WireCommand::ChooseEncryption {
                peer,
                skip_unreachable,
            },
            Some(ClientPending::ChooseEncryption(reply)),
        ),
        Command::Crypto(request) => match request {
            crypto_service::Request::Enable => (WireCommand::Crypto(WireModernRequest::Enable), None),
            crypto_service::Request::Probe { peer, reply } => (
                WireCommand::Crypto(WireModernRequest::Probe { peer }),
                Some(ClientPending::CryptoProbe(reply)),
            ),
            crypto_service::Request::Review(peer) => {
                (WireCommand::Crypto(WireModernRequest::Review(peer)), None)
            }
            crypto_service::Request::RefreshTrust(peer) => {
                (WireCommand::Crypto(WireModernRequest::RefreshTrust(peer)), None)
            }
            crypto_service::Request::Decide { keys, approve } => (
                WireCommand::Crypto(WireModernRequest::Decide {
                    keys: keys_to_wire(&keys),
                    approve,
                }),
                None,
            ),
            crypto_service::Request::Accepted(token) => {
                (WireCommand::Crypto(WireModernRequest::Accepted { token }), None)
            }
            other => return Err(WireError::Unsupported(format!("internal crypto request {other:?}"))),
        },
        Command::Legacy(request) => match request {
            legacy_service::Request::Enable => (WireCommand::Legacy(WireLegacyRequest::Enable), None),
            legacy_service::Request::Probe { peer, reply } => (
                WireCommand::Legacy(WireLegacyRequest::Probe { peer }),
                Some(ClientPending::LegacyProbe(reply)),
            ),
            legacy_service::Request::Review(peer) => {
                (WireCommand::Legacy(WireLegacyRequest::Review(peer)), None)
            }
            legacy_service::Request::ReviewRoom { peer, members } => (
                WireCommand::Legacy(WireLegacyRequest::ReviewRoom { peer, members }),
                None,
            ),
            legacy_service::Request::RefreshTrust(peer) => {
                (WireCommand::Legacy(WireLegacyRequest::RefreshTrust(peer)), None)
            }
            legacy_service::Request::Decide { keys, approve } => (
                WireCommand::Legacy(WireLegacyRequest::Decide {
                    keys: keys_to_wire(&keys),
                    approve,
                }),
                None,
            ),
            legacy_service::Request::Accepted(token) => {
                (WireCommand::Legacy(WireLegacyRequest::Accepted { token }), None)
            }
            other => return Err(WireError::Unsupported(format!("internal legacy crypto request {other:?}"))),
        },
        Command::PqCrypto(request) => match request {
            pq_service::Request::Enable => (WireCommand::PqCrypto(WirePqRequest::Enable), None),
            pq_service::Request::Probe { peer, reply } => (
                WireCommand::PqCrypto(WirePqRequest::Probe { peer }),
                Some(ClientPending::PqProbe(reply)),
            ),
            pq_service::Request::Review(peer) => {
                (WireCommand::PqCrypto(WirePqRequest::Review(peer)), None)
            }
            pq_service::Request::RefreshTrust(peer) => {
                (WireCommand::PqCrypto(WirePqRequest::RefreshTrust(peer)), None)
            }
            pq_service::Request::Decide { keys, approve } => (
                WireCommand::PqCrypto(WirePqRequest::Decide {
                    keys: keys
                        .into_iter()
                        .map(|(peer, devices)| (peer, devices.into_iter().map(|(device, fp)| (device, fp)).collect()))
                        .collect(),
                    approve,
                }),
                None,
            ),
            pq_service::Request::Accepted(token) => {
                (WireCommand::PqCrypto(WirePqRequest::Accepted { token }), None)
            }
            other => return Err(WireError::Unsupported(format!("internal pq crypto request {other:?}"))),
        },
        Command::LoadRoomBookmarks => (WireCommand::LoadRoomBookmarks, None),
        Command::UpdateRoomChoices(choices) => (WireCommand::UpdateRoomChoices(choices), None),
        Command::RoomServices { reply } => (
            WireCommand::RoomServices,
            Some(ClientPending::RoomServices(reply)),
        ),
        Command::CreateRoom {
            service,
            title,
            nick,
            reply,
        } => (
            WireCommand::CreateRoom {
                service,
                title,
                nick,
            },
            Some(ClientPending::CreateRoom(reply)),
        ),
        Command::JoinExistingRoom {
            peer,
            nick,
            password,
            reply,
        } => (
            WireCommand::JoinExistingRoom {
                peer,
                nick,
                password: password.map(|password| password.0.as_str().to_owned()),
            },
            Some(ClientPending::JoinExistingRoom(reply)),
        ),
        Command::LeaveRoom { peer, reply } => (
            WireCommand::LeaveRoom { peer },
            Some(ClientPending::LeaveRoom(reply)),
        ),
        Command::InviteRoom {
            peer,
            members,
            reply,
        } => (
            WireCommand::InviteRoom { peer, members },
            Some(ClientPending::InviteRoom(reply)),
        ),
        Command::KickRoom {
            peer,
            participant,
            reply,
        } => (
            WireCommand::KickRoom {
                peer,
                participant,
            },
            Some(ClientPending::KickRoom(reply)),
        ),
        Command::RemoveRoomMember {
            peer,
            address,
            reply,
        } => (
            WireCommand::RemoveRoomMember { peer, address },
            Some(ClientPending::RemoveRoomMember(reply)),
        ),
        Command::JoinRoom { peer, nick } => (WireCommand::JoinRoom { peer, nick }, None),
        Command::ReviewRoom { peer } => (WireCommand::ReviewRoom { peer }, None),
        Command::Avatar {
            peer,
            source,
            reply,
        } => (
            WireCommand::Avatar { peer, source },
            Some(ClientPending::Avatar(reply)),
        ),
        Command::Wire { xml, reply } => (
            WireCommand::Wire {
                xml: element_text(&xml),
            },
            Some(ClientPending::Wire(reply)),
        ),
        Command::Iq {
            to,
            kind,
            payload,
            reply,
        } => (
            WireCommand::Iq {
                to,
                kind,
                payload: element_text(&payload),
            },
            Some(ClientPending::Iq(reply)),
        ),
        Command::Send { peer, message, quote } => (
            WireCommand::Send {
                peer,
                message,
                quote,
            },
            None,
        ),
        Command::History { peer, before } => (WireCommand::History { peer, before }, None),
        Command::PreviewHistory {
            peer,
            start,
            end,
            reply,
        } => (
            WireCommand::PreviewHistory { peer, start, end },
            Some(ClientPending::PreviewHistory(reply)),
        ),
        Command::Typing { peer, composing } => (WireCommand::Typing { peer, composing }, None),
        Command::BlockingList { reply } => (
            WireCommand::BlockingList,
            Some(ClientPending::BlockingList(reply)),
        ),
        Command::BlockContact {
            peer,
            blocked,
            reply,
        } => (
            WireCommand::BlockContact { peer, blocked },
            Some(ClientPending::BlockContact(reply)),
        ),
        Command::ContactAccessState { peer, reply } => (
            WireCommand::ContactAccessState { peer },
            Some(ClientPending::ContactAccessState(reply)),
        ),
        Command::ContactAccess {
            peer,
            action,
            reply,
        } => (
            WireCommand::ContactAccess { peer, action },
            Some(ClientPending::ContactAccess(reply)),
        ),
        Command::Authorize { peer, allow, reply } => (
            WireCommand::Authorize { peer, allow },
            Some(ClientPending::Authorize(reply)),
        ),
        Command::Displayed { peer, id } => (WireCommand::Displayed { peer, id }, None),
        Command::DisplayedPolicy { enabled, revision } => (
            WireCommand::DisplayedPolicy { enabled, revision },
            None,
        ),
        Command::FlushDisplayed => (WireCommand::FlushDisplayed, None),
        Command::Receipt { peer, id } => (WireCommand::Receipt { peer, id }, None),
        other => return Err(WireError::Unsupported(format!("internal command {other:?}"))),
    };
    let pending = pending.map(|pending| (id, pending));
    Ok((wire, pending))
}

pub enum DecodedReply {
    Profile(oneshot::Receiver<Result<Profile, &'static str>>),
    StoriesFetch(oneshot::Receiver<stories::Result<Vec<stories::Entry>>>),
    StoryPublish(oneshot::Receiver<stories::Result<stories::Entry>>),
    StoryRetract(oneshot::Receiver<stories::Result<()>>),
    ChooseEncryption(oneshot::Receiver<crypto::Result<Mode>>),
    RoomServices(oneshot::Receiver<Result<Vec<String>, rooms::Error>>),
    CreateRoom(oneshot::Receiver<Result<BookmarkInfo, rooms::Error>>),
    JoinExistingRoom(oneshot::Receiver<Result<BookmarkInfo, rooms::Error>>),
    LeaveRoom(oneshot::Receiver<Result<(), rooms::Error>>),
    InviteRoom(oneshot::Receiver<Result<Vec<String>, rooms::Error>>),
    KickRoom(oneshot::Receiver<Result<(), rooms::Error>>),
    RemoveRoomMember(oneshot::Receiver<Result<(), rooms::Error>>),
    Avatar(oneshot::Receiver<Result<Option<Avatar>, avatar::Error>>),
    Wire(oneshot::Receiver<bool>),
    Iq(oneshot::Receiver<iq::Reply>),
    PreviewHistory(oneshot::Receiver<bool>),
    BlockingList(oneshot::Receiver<Result<blocking::Snapshot, String>>),
    BlockContact(oneshot::Receiver<Result<blocking::Snapshot, String>>),
    ContactAccessState(oneshot::Receiver<Result<contact_access::State, String>>),
    ContactAccess(oneshot::Receiver<Result<contact_access::State, String>>),
    Authorize(oneshot::Receiver<Result<(), String>>),
    CryptoProbe(oneshot::Receiver<crypto::Result<bool>>),
    LegacyProbe(oneshot::Receiver<crypto::Result<bool>>),
    PqProbe(oneshot::Receiver<crypto::Result<bool>>),
}

pub struct Decoded {
    pub command: crate::protocol::Command,
    pub reply: Option<DecodedReply>,
}

pub fn decode_command(wire: WireCommand) -> Result<Decoded, WireError> {
    use crate::protocol::Command;
    let (command, reply) = match wire {
        WireCommand::Profile { peer } => {
            let (reply, receiver) = oneshot::channel();
            (Command::Profile { peer, reply }, Some(DecodedReply::Profile(receiver)))
        }
        WireCommand::StoriesFetch { peer } => {
            let (reply, receiver) = oneshot::channel();
            (Command::StoriesFetch { peer, reply }, Some(DecodedReply::StoriesFetch(receiver)))
        }
        WireCommand::StoryPublish { entry } => {
            let (reply, receiver) = oneshot::channel();
            (Command::StoryPublish { entry, reply }, Some(DecodedReply::StoryPublish(receiver)))
        }
        WireCommand::StoryRetract { id } => {
            let (reply, receiver) = oneshot::channel();
            (Command::StoryRetract { id, reply }, Some(DecodedReply::StoryRetract(receiver)))
        }
        WireCommand::ChooseEncryption { peer, skip_unreachable } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::ChooseEncryption { peer, reply, skip_unreachable },
                Some(DecodedReply::ChooseEncryption(receiver)),
            )
        }
        WireCommand::Crypto(request) => match request {
            WireModernRequest::Enable => (Command::Crypto(crypto_service::Request::Enable), None),
            WireModernRequest::Probe { peer } => {
                let (reply, receiver) = oneshot::channel();
                (
                    Command::Crypto(crypto_service::Request::Probe { peer, reply }),
                    Some(DecodedReply::CryptoProbe(receiver)),
                )
            }
            WireModernRequest::Review(peer) => {
                (Command::Crypto(crypto_service::Request::Review(peer)), None)
            }
            WireModernRequest::RefreshTrust(peer) => (
                Command::Crypto(crypto_service::Request::RefreshTrust(peer)),
                None,
            ),
            WireModernRequest::Decide { keys, approve } => (
                Command::Crypto(crypto_service::Request::Decide {
                    keys: keys_from_wire(keys)?,
                    approve,
                }),
                None,
            ),
            WireModernRequest::Accepted { token } => {
                (Command::Crypto(crypto_service::Request::Accepted(token)), None)
            }
        },
        WireCommand::Legacy(request) => match request {
            WireLegacyRequest::Enable => (Command::Legacy(legacy_service::Request::Enable), None),
            WireLegacyRequest::Probe { peer } => {
                let (reply, receiver) = oneshot::channel();
                (
                    Command::Legacy(legacy_service::Request::Probe { peer, reply }),
                    Some(DecodedReply::LegacyProbe(receiver)),
                )
            }
            WireLegacyRequest::Review(peer) => {
                (Command::Legacy(legacy_service::Request::Review(peer)), None)
            }
            WireLegacyRequest::ReviewRoom { peer, members } => (
                Command::Legacy(legacy_service::Request::ReviewRoom { peer, members }),
                None,
            ),
            WireLegacyRequest::RefreshTrust(peer) => {
                (Command::Legacy(legacy_service::Request::RefreshTrust(peer)), None)
            }
            WireLegacyRequest::Decide { keys, approve } => (
                Command::Legacy(legacy_service::Request::Decide {
                    keys: keys_from_wire(keys)?,
                    approve,
                }),
                None,
            ),
            WireLegacyRequest::Accepted { token } => {
                (Command::Legacy(legacy_service::Request::Accepted(token)), None)
            }
        },
        WireCommand::PqCrypto(request) => match request {
            WirePqRequest::Enable => (Command::PqCrypto(pq_service::Request::Enable), None),
            WirePqRequest::Probe { peer } => {
                let (reply, receiver) = oneshot::channel();
                (
                    Command::PqCrypto(pq_service::Request::Probe { peer, reply }),
                    Some(DecodedReply::PqProbe(receiver)),
                )
            }
            WirePqRequest::Review(peer) => {
                (Command::PqCrypto(pq_service::Request::Review(peer)), None)
            }
            WirePqRequest::RefreshTrust(peer) => {
                (Command::PqCrypto(pq_service::Request::RefreshTrust(peer)), None)
            }
            WirePqRequest::Decide { keys, approve } => (
                Command::PqCrypto(pq_service::Request::Decide { keys, approve }),
                None,
            ),
            WirePqRequest::Accepted { token } => {
                (Command::PqCrypto(pq_service::Request::Accepted(token)), None)
            }
        },
        WireCommand::LoadRoomBookmarks => (Command::LoadRoomBookmarks, None),
        WireCommand::UpdateRoomChoices(choices) => (Command::UpdateRoomChoices(choices), None),
        WireCommand::RoomServices => {
            let (reply, receiver) = oneshot::channel();
            (Command::RoomServices { reply }, Some(DecodedReply::RoomServices(receiver)))
        }
        WireCommand::CreateRoom { service, title, nick } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::CreateRoom { service, title, nick, reply },
                Some(DecodedReply::CreateRoom(receiver)),
            )
        }
        WireCommand::JoinExistingRoom { peer, nick, password } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::JoinExistingRoom {
                    peer,
                    nick,
                    password: password.map(|password| Password(Zeroizing::new(password))),
                    reply,
                },
                Some(DecodedReply::JoinExistingRoom(receiver)),
            )
        }
        WireCommand::LeaveRoom { peer } => {
            let (reply, receiver) = oneshot::channel();
            (Command::LeaveRoom { peer, reply }, Some(DecodedReply::LeaveRoom(receiver)))
        }
        WireCommand::InviteRoom { peer, members } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::InviteRoom { peer, members, reply },
                Some(DecodedReply::InviteRoom(receiver)),
            )
        }
        WireCommand::KickRoom { peer, participant } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::KickRoom { peer, participant, reply },
                Some(DecodedReply::KickRoom(receiver)),
            )
        }
        WireCommand::RemoveRoomMember { peer, address } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::RemoveRoomMember { peer, address, reply },
                Some(DecodedReply::RemoveRoomMember(receiver)),
            )
        }
        WireCommand::JoinRoom { peer, nick } => (Command::JoinRoom { peer, nick }, None),
        WireCommand::ReviewRoom { peer } => (Command::ReviewRoom { peer }, None),
        WireCommand::Avatar { peer, source } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::Avatar { peer, source, reply },
                Some(DecodedReply::Avatar(receiver)),
            )
        }
        WireCommand::Wire { xml } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::Wire { xml: parse_element(&xml)?, reply },
                Some(DecodedReply::Wire(receiver)),
            )
        }
        WireCommand::Iq { to, kind, payload } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::Iq { to, kind, payload: parse_element(&payload)?, reply },
                Some(DecodedReply::Iq(receiver)),
            )
        }
        WireCommand::Send { peer, message, quote } => {
            (Command::Send { peer, message, quote }, None)
        }
        WireCommand::History { peer, before } => (Command::History { peer, before }, None),
        WireCommand::PreviewHistory { peer, start, end } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::PreviewHistory { peer, start, end, reply },
                Some(DecodedReply::PreviewHistory(receiver)),
            )
        }
        WireCommand::Typing { peer, composing } => (Command::Typing { peer, composing }, None),
        WireCommand::BlockingList => {
            let (reply, receiver) = oneshot::channel();
            (Command::BlockingList { reply }, Some(DecodedReply::BlockingList(receiver)))
        }
        WireCommand::BlockContact { peer, blocked } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::BlockContact { peer, blocked, reply },
                Some(DecodedReply::BlockContact(receiver)),
            )
        }
        WireCommand::ContactAccessState { peer } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::ContactAccessState { peer, reply },
                Some(DecodedReply::ContactAccessState(receiver)),
            )
        }
        WireCommand::ContactAccess { peer, action } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::ContactAccess { peer, action, reply },
                Some(DecodedReply::ContactAccess(receiver)),
            )
        }
        WireCommand::Authorize { peer, allow } => {
            let (reply, receiver) = oneshot::channel();
            (
                Command::Authorize { peer, allow, reply },
                Some(DecodedReply::Authorize(receiver)),
            )
        }
        WireCommand::Displayed { peer, id } => (Command::Displayed { peer, id }, None),
        WireCommand::DisplayedPolicy { enabled, revision } => {
            (Command::DisplayedPolicy { enabled, revision }, None)
        }
        WireCommand::FlushDisplayed => (Command::FlushDisplayed, None),
        WireCommand::Receipt { peer, id } => (Command::Receipt { peer, id }, None),
    };
    Ok(Decoded { command, reply })
}

impl ClientPending {
    fn deliver(self, reply: WireReply) -> Result<(), WireError> {
        fn mismatch() -> WireError {
            WireError::Protocol("reply type does not match request".into())
        }
        match (self, reply) {
            (Self::Profile(sender), WireReply::Profile(result)) => {
                let _ = sender.send(result.map_err(|error| static_str(&error)));
            }
            (Self::StoriesFetch(sender), WireReply::StoriesFetch(result)) => {
                let _ = sender.send(result);
            }
            (Self::StoryPublish(sender), WireReply::StoryPublish(result)) => {
                let _ = sender.send(result);
            }
            (Self::StoryRetract(sender), WireReply::StoryRetract(result)) => {
                let _ = sender.send(result);
            }
            (Self::ChooseEncryption(sender), WireReply::ChooseEncryption(result)) => {
                let _ = sender.send(result.map_err(crypto::Error::from));
            }
            (Self::RoomServices(sender), WireReply::RoomServices(result)) => {
                let _ = sender.send(result);
            }
            (Self::CreateRoom(sender), WireReply::CreateRoom(result)) => {
                let _ = sender.send(result);
            }
            (Self::JoinExistingRoom(sender), WireReply::JoinExistingRoom(result)) => {
                let _ = sender.send(result);
            }
            (Self::LeaveRoom(sender), WireReply::LeaveRoom(result)) => {
                let _ = sender.send(result);
            }
            (Self::InviteRoom(sender), WireReply::InviteRoom(result)) => {
                let _ = sender.send(result);
            }
            (Self::KickRoom(sender), WireReply::KickRoom(result)) => {
                let _ = sender.send(result);
            }
            (Self::RemoveRoomMember(sender), WireReply::RemoveRoomMember(result)) => {
                let _ = sender.send(result);
            }
            (Self::Avatar(sender), WireReply::Avatar(result)) => {
                let result = result.map(|avatar| {
                    avatar.map(|avatar| Avatar::new(avatar.bytes, avatar.pep))
                });
                let _ = sender.send(result);
            }
            (Self::Wire(sender), WireReply::Wire(result)) => {
                let _ = sender.send(result);
            }
            (Self::Iq(sender), WireReply::Iq(result)) => {
                let result = result.and_then(|xml| match xml {
                    Some(xml) => parse_element(&xml).map(Some).map_err(|_| iq::Error::Invalid),
                    None => Ok(None),
                });
                let _ = sender.send(result);
            }
            (Self::PreviewHistory(sender), WireReply::PreviewHistory(result)) => {
                let _ = sender.send(result);
            }
            (Self::BlockingList(sender), WireReply::Blocking(result)) => {
                let _ = sender.send(result);
            }
            (Self::BlockContact(sender), WireReply::Blocking(result)) => {
                let _ = sender.send(result);
            }
            (Self::ContactAccessState(sender), WireReply::ContactAccess(result)) => {
                let _ = sender.send(result);
            }
            (Self::ContactAccess(sender), WireReply::ContactAccess(result)) => {
                let _ = sender.send(result);
            }
            (Self::Authorize(sender), WireReply::Authorize(result)) => {
                let _ = sender.send(result);
            }
            (Self::CryptoProbe(sender), WireReply::CryptoProbe(result)) => {
                let _ = sender.send(result.map_err(crypto::Error::from));
            }
            (Self::LegacyProbe(sender), WireReply::LegacyProbe(result)) => {
                let _ = sender.send(result.map_err(crypto::Error::from));
            }
            (Self::PqProbe(sender), WireReply::PqProbe(result)) => {
                let _ = sender.send(result.map_err(crypto::Error::from));
            }
            _ => return Err(mismatch()),
        }
        Ok(())
    }
}

pub async fn complete_reply(reply: DecodedReply) -> WireReply {
    match reply {
        DecodedReply::Profile(receiver) => WireReply::Profile(
            receiver
                .await
                .unwrap_or(Err("Request was interrupted"))
                .map_err(str::to_owned),
        ),
        DecodedReply::StoriesFetch(receiver) => WireReply::StoriesFetch(
            receiver
                .await
                .unwrap_or(Err(stories::Error::Request(iq::Error::Closed))),
        ),
        DecodedReply::StoryPublish(receiver) => WireReply::StoryPublish(
            receiver
                .await
                .unwrap_or(Err(stories::Error::Request(iq::Error::Closed))),
        ),
        DecodedReply::StoryRetract(receiver) => WireReply::StoryRetract(
            receiver
                .await
                .unwrap_or(Err(stories::Error::Request(iq::Error::Closed))),
        ),
        DecodedReply::ChooseEncryption(receiver) => WireReply::ChooseEncryption(
            receiver
                .await
                .unwrap_or(Err(crypto::Error::Incomplete))
                .map_err(|error| WireCryptoError::from(&error)),
        ),
        DecodedReply::RoomServices(receiver) => WireReply::RoomServices(
            receiver.await.unwrap_or(Err(rooms::Error::Cancelled)),
        ),
        DecodedReply::CreateRoom(receiver) => WireReply::CreateRoom(
            receiver.await.unwrap_or(Err(rooms::Error::Cancelled)),
        ),
        DecodedReply::JoinExistingRoom(receiver) => WireReply::JoinExistingRoom(
            receiver.await.unwrap_or(Err(rooms::Error::Cancelled)),
        ),
        DecodedReply::LeaveRoom(receiver) => WireReply::LeaveRoom(
            receiver.await.unwrap_or(Err(rooms::Error::Cancelled)),
        ),
        DecodedReply::InviteRoom(receiver) => WireReply::InviteRoom(
            receiver.await.unwrap_or(Err(rooms::Error::Cancelled)),
        ),
        DecodedReply::KickRoom(receiver) => WireReply::KickRoom(
            receiver.await.unwrap_or(Err(rooms::Error::Cancelled)),
        ),
        DecodedReply::RemoveRoomMember(receiver) => WireReply::RemoveRoomMember(
            receiver.await.unwrap_or(Err(rooms::Error::Cancelled)),
        ),
        DecodedReply::Avatar(receiver) => WireReply::Avatar(
            receiver
                .await
                .unwrap_or(Err(avatar::Error::Request(iq::Error::Closed)))
                .map(|avatar| {
                    avatar.map(|avatar| WireAvatar {
                        bytes: avatar.bytes.as_ref().to_vec(),
                        pep: avatar.pep,
                    })
                }),
        ),
        DecodedReply::Wire(receiver) => WireReply::Wire(receiver.await.unwrap_or(false)),
        DecodedReply::Iq(receiver) => WireReply::Iq(
            receiver
                .await
                .unwrap_or(Err(iq::Error::Closed))
                .map(|element| element.as_ref().map(element_text)),
        ),
        DecodedReply::PreviewHistory(receiver) => {
            WireReply::PreviewHistory(receiver.await.unwrap_or(false))
        }
        DecodedReply::BlockingList(receiver) => WireReply::Blocking(
            receiver.await.unwrap_or(Err("Request was interrupted".into())),
        ),
        DecodedReply::BlockContact(receiver) => WireReply::Blocking(
            receiver.await.unwrap_or(Err("Request was interrupted".into())),
        ),
        DecodedReply::ContactAccessState(receiver) => WireReply::ContactAccess(
            receiver.await.unwrap_or(Err("Request was interrupted".into())),
        ),
        DecodedReply::ContactAccess(receiver) => WireReply::ContactAccess(
            receiver.await.unwrap_or(Err("Request was interrupted".into())),
        ),
        DecodedReply::Authorize(receiver) => WireReply::Authorize(
            receiver.await.unwrap_or(Err("Request was interrupted".into())),
        ),
        DecodedReply::CryptoProbe(receiver) => WireReply::CryptoProbe(
            receiver
                .await
                .unwrap_or(Err(crypto::Error::Incomplete))
                .map_err(|error| WireCryptoError::from(&error)),
        ),
        DecodedReply::LegacyProbe(receiver) => WireReply::LegacyProbe(
            receiver
                .await
                .unwrap_or(Err(crypto::Error::Incomplete))
                .map_err(|error| WireCryptoError::from(&error)),
        ),
        DecodedReply::PqProbe(receiver) => WireReply::PqProbe(
            receiver
                .await
                .unwrap_or(Err(crypto::Error::Incomplete))
                .map_err(|error| WireCryptoError::from(&error)),
        ),
    }
}

// ---------------------------------------------------------------------------
// In-process adapter (same framing as the Unix socket transport)
// ---------------------------------------------------------------------------

pub async fn run_client_bridge(
    mut commands: tokio_mpsc::UnboundedReceiver<crate::protocol::Command>,
    to_service: tokio_mpsc::UnboundedSender<String>,
    mut from_service: tokio_mpsc::UnboundedReceiver<String>,
    events: std_mpsc::Sender<crate::protocol::Envelope>,
    ready: Option<oneshot::Sender<()>>,
) {
    let hello = encode_frame(&Frame::Hello {
        version: PROTOCOL_VERSION,
        role: "client".into(),
    });
    if let Ok(hello) = hello {
        if to_service.send(hello).is_err() {
            return;
        }
    } else {
        return;
    }
    // Keep commands in their channel until the service has accepted this version.
    let Some(ack) = from_service.recv().await else { return };
    match decode_frame(&ack) {
        Ok(frame @ Frame::HelloAck { .. })
            if validate_frame_version(&frame, Side::Client).is_ok() => {}
        Ok(Frame::Reject { message, .. }) => {
            eprintln!("monogram wire: {message}");
            return;
        }
        other => {
            eprintln!("monogram wire: unexpected handshake response: {other:?}");
            return;
        }
    }
    if let Some(ready) = ready {
        let _ = ready.send(());
    }
    let mut next_id = 1u64;
    let mut pending = BTreeMap::<u64, ClientPending>::new();
    loop {
        tokio::select! {
            command = commands.recv() => {
                let Some(command) = command else { break; };
                let id = next_id;
                next_id = next_id.wrapping_add(1);
                match encode_command(command, id) {
                    Ok((command, reply)) => {
                        if let Some((id, waiting)) = reply {
                            pending.insert(id, waiting);
                        }
                        let frame = Frame::Request {
                            version: PROTOCOL_VERSION,
                            id,
                            command,
                        };
                        match encode_frame(&frame) {
                            Ok(text) => { if to_service.send(text).is_err() { break; } }
                            Err(error) => eprintln!("monogram wire: {error}"),
                        }
                    }
                    Err(error) => eprintln!("monogram wire: {error}"),
                }
            }
            frame = from_service.recv() => {
                let Some(text) = frame else { break; };
                let frame = match decode_frame(&text) {
                    Ok(frame) => frame,
                    Err(error) => { eprintln!("monogram wire: {error}"); continue; }
                };
                if let Err(error) = validate_frame_version(&frame, Side::Client) {
                    eprintln!("monogram wire: {error}");
                    continue;
                }
                match frame {
                    Frame::Reply { id, reply, .. } => {
                        if let Some(waiting) = pending.remove(&id) {
                            if let Err(error) = waiting.deliver(reply) {
                                eprintln!("monogram wire: {error}");
                            }
                        }
                    }
                    Frame::Event { generation, owner, event, .. } => {
                        let _ = events.send((generation, owner, event));
                    }
                    Frame::Reject { message, .. } => eprintln!("monogram wire: {message}"),
                    _ => {}
                }
            }
        }
    }
}

pub async fn run_service_bridge(
    backend: tokio_mpsc::UnboundedSender<crate::protocol::Command>,
    mut from_client: tokio_mpsc::UnboundedReceiver<String>,
    to_client: tokio_mpsc::UnboundedSender<String>,
) {
    let mut negotiated = false;
    while let Some(text) = from_client.recv().await {
        let frame = match decode_frame(&text) {
            Ok(frame) => frame,
            Err(error) => {
                eprintln!("monogram wire: {error}");
                continue;
            }
        };
        match frame {
            Frame::Hello { version, .. } => match check_version(Side::Service, PROTOCOL_VERSION, version) {
                Ok(()) => {
                    negotiated = true;
                    if let Ok(text) = encode_frame(&Frame::HelloAck { version: PROTOCOL_VERSION }) {
                        let _ = to_client.send(text);
                    }
                }
                Err(WireError::VersionMismatch(message)) => {
                    negotiated = false;
                    if let Ok(text) = encode_frame(&Frame::Reject {
                        expected: PROTOCOL_VERSION,
                        got: version,
                        message,
                    }) {
                        let _ = to_client.send(text);
                    }
                }
                Err(_) => {}
            },
            Frame::Request { version, id, command } => {
                if !negotiated {
                    if let Ok(text) = encode_frame(&Frame::Reject {
                        expected: PROTOCOL_VERSION,
                        got: version,
                        message: "Client must complete the version handshake before sending commands".into(),
                    }) {
                        let _ = to_client.send(text);
                    }
                    continue;
                }
                if let Err(WireError::VersionMismatch(message)) =
                    check_version(Side::Service, PROTOCOL_VERSION, version)
                {
                    if let Ok(text) = encode_frame(&Frame::Reject {
                        expected: PROTOCOL_VERSION,
                        got: version,
                        message,
                    }) {
                        let _ = to_client.send(text);
                    }
                    continue;
                }
                let decoded = match decode_command(command) {
                    Ok(decoded) => decoded,
                    Err(error) => {
                        eprintln!("monogram wire: {error}");
                        continue;
                    }
                };
                let reply = decoded.reply;
                if backend.send(decoded.command).is_err() {
                    break;
                }
                if let Some(reply) = reply {
                    if id != 0 {
                        let to_client = to_client.clone();
                        tokio::spawn(async move {
                            let reply = complete_reply(reply).await;
                            let frame = Frame::Reply {
                                version: PROTOCOL_VERSION,
                                id,
                                reply,
                            };
                            if let Ok(text) = encode_frame(&frame) {
                                let _ = to_client.send(text);
                            }
                        });
                    }
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Room invitation serde (password is a room credential from the inviter)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct WireIncomingInvitation {
    room: String,
    inviter: String,
    reason: String,
    kind: InvitationKind,
    password: Option<String>,
}

impl Serialize for Incoming {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        WireIncomingInvitation {
            room: self.room.clone(),
            inviter: self.inviter.clone(),
            reason: self.reason.clone(),
            kind: self.kind,
            password: self.password.as_ref().map(|password| password.0.as_str().to_owned()),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Incoming {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WireIncomingInvitation::deserialize(deserializer)?;
        Ok(Self {
            room: wire.room,
            inviter: wire.inviter,
            reason: wire.reason,
            kind: wire.kind,
            password: wire.password.map(|password| Password(Zeroizing::new(password))),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{BackendEvent, Command};
    use std::collections::BTreeMap;

    #[test]
    fn envelope_round_trips_versioned_command_and_event() {
        let command = WireCommand::Send {
            peer: "bob@example.org".into(),
            message: Message {
                id: "m1".into(),
                text: "hello".into(),
                ..Message::default()
            },
            quote: String::new(),
        };
        let text = encode_frame(&Frame::Request {
            version: PROTOCOL_VERSION,
            id: 7,
            command,
        })
        .unwrap();
        let decoded = decode_frame(&text).unwrap();
        assert!(matches!(
            decoded,
            Frame::Request { version: PROTOCOL_VERSION, id: 7, .. }
        ));
        let event = BackendEvent::Status {
            online: true,
            error: false,
            text: "Online".into(),
        };
        let text = encode_frame(&Frame::Event {
            version: PROTOCOL_VERSION,
            generation: 3,
            owner: "me@example.org".into(),
            event,
        })
        .unwrap();
        let decoded = decode_frame(&text).unwrap();
        match decoded {
            Frame::Event { version, generation, owner, event } => {
                assert_eq!(version, PROTOCOL_VERSION);
                assert_eq!(generation, 3);
                assert_eq!(owner, "me@example.org");
                assert!(matches!(event, BackendEvent::Status { online: true, .. }));
            }
            _ => panic!("expected event"),
        }
    }

    #[test]
    fn incompatible_protocol_version_is_rejected_with_side_to_restart() {
        let frame = Frame::Request {
            version: PROTOCOL_VERSION + 1,
            id: 1,
            command: WireCommand::FlushDisplayed,
        };
        // An updated client talking to an older service: the service must restart.
        let message = validate_frame_version(&frame, Side::Service)
            .unwrap_err()
            .to_string();
        assert!(message.contains("Restart the Monogram service"), "{message}");
        // An updated service talking to an older client: the client must restart.
        let message = validate_frame_version(&frame, Side::Client)
            .unwrap_err()
            .to_string();
        assert!(message.contains("Restart the Monogram client"), "{message}");
        // An older peer is the one to restart.
        let older = Frame::Event {
            version: PROTOCOL_VERSION.saturating_sub(1),
            generation: 0,
            owner: String::new(),
            event: BackendEvent::Status {
                online: false,
                error: false,
                text: String::new(),
            },
        };
        let message = validate_frame_version(&older, Side::Client)
            .unwrap_err()
            .to_string();
        assert!(message.contains("Restart the Monogram service"), "{message}");
    }

    #[test]
    fn commands_round_trip_through_wire_values() {
        let commands = vec![
            Command::Send {
                peer: "bob@example.org".into(),
                message: Message {
                    id: "m2".into(),
                    text: "hi".into(),
                    ..Message::default()
                },
                quote: "q".into(),
            },
            Command::Typing {
                peer: "bob@example.org".into(),
                composing: true,
            },
            Command::History {
                peer: "bob@example.org".into(),
                before: String::new(),
            },
            Command::Receipt {
                peer: "bob@example.org".into(),
                id: "m2".into(),
            },
            Command::LoadRoomBookmarks,
            Command::FlushDisplayed,
        ];
        for command in commands {
            let (wire, pending) = encode_command(command, 1).unwrap();
            assert!(pending.is_none());
            let text = encode_frame(&Frame::Request {
                version: PROTOCOL_VERSION,
                id: 1,
                command: wire,
            })
            .unwrap();
            let Frame::Request { command, .. } = decode_frame(&text).unwrap() else {
                panic!("expected request");
            };
            let decoded = decode_command(command).unwrap();
            assert!(decoded.reply.is_none());
        }
    }

    #[test]
    fn review_fingerprints_and_decisions_are_hex_not_raw_arrays() {
        let mut keys = BTreeMap::new();
        let mut devices = BTreeMap::new();
        devices.insert(7, [0xabu8; 32]);
        keys.insert("bob@example.org".to_string(), devices);
        let command = Command::Crypto(crypto_service::Request::Decide {
            keys: keys.clone(),
            approve: true,
        });
        let (wire, _) = encode_command(command, 9).unwrap();
        let text = serde_json::to_string(&wire).unwrap();
        assert!(text.contains("abababab"), "{text}");
        assert!(!text.contains("[171,171"), "{text}");
        let decoded = decode_command(serde_json::from_str(&text).unwrap()).unwrap();
        match decoded.command {
            Command::Crypto(crypto_service::Request::Decide { keys: got, approve }) => {
                assert_eq!(got, keys);
                assert!(approve);
            }
            _ => panic!("expected decide"),
        }
        let review = crypto_service::Review {
            peer: "bob@example.org".into(),
            device: 7,
            key: [0xabu8; 32],
            trust: "Undecided".into(),
        };
        let event = BackendEvent::CryptoReview {
            peer: "bob@example.org".into(),
            rows: vec![review],
            errors: vec![],
        };
        let text = serde_json::to_string(&event).unwrap();
        assert!(text.contains("abababab"), "{text}");
        assert!(!text.contains("[171,171"), "{text}");
        let decoded: BackendEvent = serde_json::from_str(&text).unwrap();
        match decoded {
            BackendEvent::CryptoReview { rows, .. } => assert_eq!(rows[0].key, [0xabu8; 32]),
            _ => panic!("expected review"),
        }
    }

    #[test]
    fn sensitive_account_password_and_private_key_material_never_enter_events() {
        let account_password = "correct horse battery staple";
        let event = BackendEvent::Status {
            online: true,
            error: false,
            text: "Online".into(),
        };
        let frame = Frame::Event {
            version: PROTOCOL_VERSION,
            generation: 1,
            owner: "me@example.org".into(),
            event,
        };
        let text = encode_frame(&frame).unwrap();
        assert!(!text.contains(account_password));
        assert!(!text.contains("private_key"));
        // Review rows carry public fingerprints only, never private key material.
        let row = crypto_service::Review {
            peer: "bob@example.org".into(),
            device: 1,
            key: [0x42; 32],
            trust: "Trusted".into(),
        };
        let text = serde_json::to_string(&row).unwrap();
        assert!(text.contains("42424242"), "{text}");
        assert!(!text.contains("[66,66"), "{text}");
    }

    #[tokio::test]
    async fn service_refuses_requests_until_version_handshake() {
        let (backend, mut received) = tokio_mpsc::unbounded_channel();
        let (client, from_client) = tokio_mpsc::unbounded_channel();
        let (to_client, mut responses) = tokio_mpsc::unbounded_channel();
        let bridge = tokio::spawn(run_service_bridge(backend, from_client, to_client));
        client.send(encode_frame(&Frame::Request {
            version: PROTOCOL_VERSION,
            id: 1,
            command: WireCommand::FlushDisplayed,
        }).unwrap()).unwrap();
        let response = tokio::time::timeout(std::time::Duration::from_secs(2), responses.recv())
            .await.unwrap().unwrap();
        assert!(matches!(decode_frame(&response).unwrap(), Frame::Reject { .. }));
        assert!(received.try_recv().is_err(), "unnegotiated request reached backend");
        client.send(encode_frame(&Frame::Hello {
            version: PROTOCOL_VERSION,
            role: "client".into(),
        }).unwrap()).unwrap();
        let ack = tokio::time::timeout(std::time::Duration::from_secs(2), responses.recv())
            .await.unwrap().unwrap();
        assert!(matches!(decode_frame(&ack).unwrap(), Frame::HelloAck { .. }));
        client.send(encode_frame(&Frame::Request {
            version: PROTOCOL_VERSION,
            id: 2,
            command: WireCommand::FlushDisplayed,
        }).unwrap()).unwrap();
        let command = tokio::time::timeout(std::time::Duration::from_secs(2), received.recv())
            .await.unwrap().unwrap();
        assert!(matches!(command, Command::FlushDisplayed));
        bridge.abort();
    }

    #[tokio::test]
    async fn client_waits_for_ack_before_sending_commands() {
        let (commands, command_rx) = tokio_mpsc::unbounded_channel();
        let (to_service, mut frames) = tokio_mpsc::unbounded_channel();
        let (from_service, inbound) = tokio_mpsc::unbounded_channel();
        let (events, _) = std_mpsc::channel();
        let bridge = tokio::spawn(run_client_bridge(command_rx, to_service, inbound, events, None));
        commands.send(Command::FlushDisplayed).unwrap();
        let hello = tokio::time::timeout(std::time::Duration::from_secs(2), frames.recv())
            .await.unwrap().unwrap();
        assert!(matches!(decode_frame(&hello).unwrap(), Frame::Hello { .. }));
        tokio::task::yield_now().await;
        assert!(frames.try_recv().is_err(), "client sent request before handshake");
        from_service.send(encode_frame(&Frame::HelloAck {
            version: PROTOCOL_VERSION,
        }).unwrap()).unwrap();
        let request = tokio::time::timeout(std::time::Duration::from_secs(2), frames.recv())
            .await.unwrap().unwrap();
        assert!(matches!(decode_frame(&request).unwrap(), Frame::Request { .. }));
        bridge.abort();
    }

    #[test]
    fn backend_startup_failure_survives_wire_event_pump() {
        let (events, received) = std_mpsc::channel();
        let session = crate::protocol::Session::start(
            crate::model::Account {
                jid: "not a jid".into(),
                host: String::new(),
                port: 5222,
                direct_tls: false,
            },
            String::new(),
            42,
            events,
        );
        let (generation, owner, event) = received.recv_timeout(std::time::Duration::from_secs(2))
            .expect("startup failure must reach the client before bridge shutdown");
        assert_eq!(generation, 42);
        assert_eq!(owner, "not a jid");
        assert!(matches!(event, BackendEvent::Status { error: true, .. }));
        drop(session);
    }

    #[test]
    fn malicious_reply_cannot_turn_secret_into_client_error() {
        let secret = "password-injected-from-untrusted-wire";
        let (sender, received) = oneshot::channel();
        ClientPending::Profile(sender)
            .deliver(WireReply::Profile(Err(secret.into())))
            .unwrap();
        let error = received.blocking_recv().unwrap().unwrap_err();
        assert_ne!(error, secret);
        let (sender, received) = oneshot::channel();
        ClientPending::CryptoProbe(sender)
            .deliver(WireReply::CryptoProbe(Err(WireCryptoError::Unavailable(secret.into()))))
            .unwrap();
        let error = received.blocking_recv().unwrap().unwrap_err();
        assert!(!error.to_string().contains(secret));
    }

    #[tokio::test]
    async fn concurrent_replies_go_to_their_original_request_ids() {
        let (commands, command_rx) = tokio_mpsc::unbounded_channel();
        let (to_service, mut frames) = tokio_mpsc::unbounded_channel();
        let (from_service, inbound) = tokio_mpsc::unbounded_channel();
        let (events, _) = std_mpsc::channel();
        let bridge = tokio::spawn(run_client_bridge(command_rx, to_service, inbound, events, None));
        let _hello = frames.recv().await.unwrap();
        from_service.send(encode_frame(&Frame::HelloAck { version: PROTOCOL_VERSION }).unwrap())
            .unwrap();
        let (first_tx, first_rx) = oneshot::channel();
        let (second_tx, second_rx) = oneshot::channel();
        commands.send(Command::Wire {
            xml: "<message xmlns='jabber:client' id='first'/>".parse().unwrap(),
            reply: first_tx,
        }).unwrap();
        commands.send(Command::Wire {
            xml: "<message xmlns='jabber:client' id='second'/>".parse().unwrap(),
            reply: second_tx,
        }).unwrap();
        let first = decode_frame(&frames.recv().await.unwrap()).unwrap();
        let second = decode_frame(&frames.recv().await.unwrap()).unwrap();
        let Frame::Request { id: first_id, .. } = first else { panic!("first request") };
        let Frame::Request { id: second_id, .. } = second else { panic!("second request") };
        assert_ne!(first_id, second_id);
        for (id, value) in [(second_id, false), (first_id, true)] {
            from_service.send(encode_frame(&Frame::Reply {
                version: PROTOCOL_VERSION,
                id,
                reply: WireReply::Wire(value),
            }).unwrap()).unwrap();
        }
        assert_eq!(first_rx.await.unwrap(), true);
        assert_eq!(second_rx.await.unwrap(), false);
        bridge.abort();
    }
}
