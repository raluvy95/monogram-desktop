// SPDX-License-Identifier: AGPL-3.0-only
//! Independent cancellable PQ actor; transport, GTK and classic ratchets never block on it.
use super::{
    bundle::{self, Bundle, NS},
    device::{Device, Trust},
    native, payload,
    pep::{self, Pep},
    wire::{self, Target, Token},
};
use crate::{
    crypto::{
        Error, Result,
        journal::{Context, RoomContext},
        lifecycle,
        service::{Frame, Status},
    },
    iq,
    model::Message,
    protocol::{self, BackendEvent, Command, Envelope},
    rooms::members::{RoomRecipients, RoomSender},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc as channel, oneshot};
use tokio_xmpp::{jid::Jid, minidom::Element};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Review {
    pub peer: String,
    pub device: u32,
    pub fingerprint: String,
    pub trust: String,
}
#[derive(Debug)]
pub enum Request {
    Online(bool),
    DeviceList { peer:String, ids:BTreeSet<u32> },
    BundlesChanged(String),
    Enable,
    Review(String),
    RefreshTrust(String),
    ReviewRoom {
        peer: String,
        members: BTreeSet<String>,
    },
    Decide {
        keys: BTreeMap<String, BTreeMap<u32, String>>,
        approve: bool,
    },
    Probe {
        peer: String,
        reply: oneshot::Sender<Result<bool>>,
    },
    ProbeRoom {
        recipients: RoomRecipients,
        reply: oneshot::Sender<Result<bool>>,
        skip_unreachable: bool,
    },
    Send {
        peer: String,
        message: Message,
        quote: String,
    },
    SendRoom {
        recipients: RoomRecipients,
        message: Message,
        quote: String,
        epoch: u64,
    },
    Incoming(Frame),
    IncomingRoom {
        frame: Frame,
        sender: RoomSender,
        metadata: Message,
    },
    Preview {
        frame: Frame,
        room: Option<RoomContext>,
        reply: oneshot::Sender<bool>,
    },
    Accepted(Token),
    DiscoveryReady(DiscoveryReady),
}
#[derive(Debug)]
struct DiscoveryPeer {
    peer: String,
    ids: BTreeSet<u32>,
    bundles: Vec<(u32, Option<Bundle>)>,
}
#[derive(Debug)]
pub struct DiscoveryReady {
    conversation: String,
    revision: u64,
    before: BTreeMap<String, Vec<(u32, String)>>,
    result: Result<Vec<DiscoveryPeer>>,
    started: Instant,
}
async fn fetch_review(pep: Pep, owner: String, local_id: u32, conversation: &str,
    peers: Vec<String>) -> Result<Vec<DiscoveryPeer>> {
    if conversation == owner { pep.announce().await.map_err(pep_error)?; }
    let mut found = Vec::new();
    for peer in peers {
        let ids = pep::ids(pep.devices(&peer).await.map_err(pep_error)?.as_ref())?;
        let mut bundles = Vec::new();
        for id in &ids {
            if peer == owner && *id == local_id { continue; }
            let xml = pep.item(&peer, pep::BUNDLES, Some(&id.to_string())).await.map_err(pep_error)?;
            bundles.push((*id, xml.map(|xml| Bundle::parse(&xml)).transpose()?));
            tokio::task::yield_now().await;
        }
        found.push(DiscoveryPeer { peer, ids, bundles });
    }
    Ok(found)
}
pub struct Handle {
    tx: channel::UnboundedSender<Request>,
    incoming: channel::Sender<Request>,
    previews: channel::Sender<Request>,
    stop: Option<oneshot::Sender<()>>,
    owner: String,
    generation: u64,
    events: mpsc::Sender<Envelope>,
}
impl Handle {
    pub fn start(
        owner: String,
        generation: u64,
        network: channel::UnboundedSender<Command>,
        events: mpsc::Sender<Envelope>,
    ) -> Self {
        let (tx, requests) = channel::unbounded_channel();
        let (incoming, frames) = channel::channel(crate::crypto::INCOMING_CAPACITY);
        let (previews, preview) = channel::channel(150);
        let (stop, stopped) = oneshot::channel();
        let (account, notifications) = (owner.clone(), events.clone());
        let review_results = tx.clone();
        thread::Builder::new().name("monogram-pq-omemo".into()).spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("PQ crypto runtime");
            runtime.block_on(async move {
                let worker = Worker { owner, generation, network, events, root: lifecycle::root(), local: None,
                    online: false, ready: false, publication_pending: false, bundles: BTreeMap::new(), lists: BTreeMap::new() };
                tokio::select! { _ = stopped => {}, _ = worker.run(requests,frames,preview,review_results) => {} }
            });
        }).expect("PQ crypto worker");
        Self {
            tx,
            incoming,
            previews,
            stop: Some(stop),
            owner: account,
            generation,
            events: notifications,
        }
    }
    pub fn preview(&self, frame: Frame) -> Option<oneshot::Receiver<bool>> {
        self.preview_with_room(frame, None)
    }
    pub fn preview_with_room(
        &self,
        frame: Frame,
        room: Option<RoomContext>,
    ) -> Option<oneshot::Receiver<bool>> {
        bundle::xml(&frame.xml, wire::MAX_WIRE).ok()?;
        let (reply, response) = oneshot::channel();
        self.previews
            .try_send(Request::Preview { frame, room, reply })
            .ok()?;
        Some(response)
    }
    pub fn send(&self, request: Request) {
        let request = match request {
            Request::Preview { .. } => {
                let _ = self.previews.try_send(request);
                return;
            }
            request @ (Request::Incoming(_) | Request::IncomingRoom { .. }) => request,
            request => {
                let _ = self.tx.send(request);
                return;
            }
        };
        let (frame, room) = match &request {
            Request::Incoming(frame) => (frame, None),
            Request::IncomingRoom {
                frame,
                sender,
                metadata,
            } => (
                frame,
                Some(RoomContext {
                    sender: sender.clone(),
                    metadata: metadata.clone(),
                }),
            ),
            _ => unreachable!(),
        };
        if bundle::xml(&frame.xml, wire::MAX_WIRE).is_err() {
            return;
        }
        if let Err(failed) = self.incoming.try_send(request) {
            let request = failed.into_inner();
            let frame = match &request {
                Request::Incoming(frame) | Request::IncomingRoom { frame, .. } => frame,
                _ => unreachable!(),
            };
            if let Some(event) = unavailable(
                &self.owner,
                frame,
                room.as_ref(),
                "Encryption queue is busy; the ciphertext was saved for retry",
            ) {
                let _ = self
                    .events
                    .send((self.generation, self.owner.clone(), event));
            }
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}
fn review_peer(request: &Request) -> Option<&str> {
    match request {
        Request::Review(peer)|Request::RefreshTrust(peer)|Request::ReviewRoom{peer,..} => Some(peer),
        _=>None,
    }
}
struct Worker {
    owner: String,
    generation: u64,
    network: channel::UnboundedSender<Command>,
    events: mpsc::Sender<Envelope>,
    root: PathBuf,
    local: Option<Device>,
    online: bool,
    ready: bool,
    publication_pending: bool,
    bundles: BTreeMap<(String, u32), (Instant, Option<Bundle>)>,
    lists: BTreeMap<String, (Instant, BTreeSet<u32>)>,
}
fn archive(frame: &Frame) -> Option<(&str, &str)> {
    frame
        .archive
        .as_ref()
        .map(|(id, stamp)| (id.as_str(), stamp.as_str()))
}
fn metadata(
    owner: &str,
    frame: &Frame,
    room: Option<&RoomContext>,
) -> Option<(String, Message, bool)> {
    let Some(room) = room else {
        return protocol::normalize(&frame.xml, owner, archive(frame));
    };
    let address = room.sender.occupant.parse::<Jid>().ok()?;
    if !frame.xml.is("message", payload::CLIENT)
        || frame.xml.attr("type") != Some("groupchat")
        || frame.xml.attr("from") != Some(room.sender.occupant.as_str())
        || address.resource().is_none()
        || address.to_bare().as_str() != room.sender.room
        || protocol::bare(&room.sender.author).ok().as_deref() != Some(room.sender.author.as_str())
    {
        return None;
    }
    let mut message = room.metadata.clone();
    message.legacy_room_sender = Some(room.sender.clone());
    message.sender = room.sender.occupant.clone();
    message.own = room.sender.author == owner;
    message.author = if message.own {
        "You".into()
    } else {
        address.resource()?.as_str().into()
    };
    Some((
        room.sender.room.clone(),
        message,
        frame.historical || frame.archive.is_some(),
    ))
}
fn unavailable(
    owner: &str,
    frame: &Frame,
    room: Option<&RoomContext>,
    reason: &str,
) -> Option<BackendEvent> {
    frame
        .xml
        .get_child("encrypted", NS)?
        .get_child("payload", NS)?;
    let (peer, mut message, historical) = metadata(owner, frame, room)?;
    message.text = reason.into();
    message.unavailable = true;
    message.ciphertext = String::from_utf8(bundle::xml(&frame.xml, wire::MAX_WIRE).ok()?).ok()?;
    message.set_encryption(crate::encryption_policy::Mode::Pq, String::new());
    Some(BackendEvent::Message {
        peer,
        message,
        historical: frame.historical || historical,
        receipt_to: None,
    })
}
fn describe(error: &Error) -> String {
    match error {
        Error::Invalid(_) | Error::Crypto(_) => {
            "The OMEMO 2 message could not be authenticated".into()
        }
        Error::Storage(_) | Error::Incomplete => {
            "OMEMO 2 state could not be read or saved; the existing identity was preserved".into()
        }
        _ => error.to_string(),
    }
}
const NOT_READABLE: &str = "OMEMO 2 public keys are not readable";
const FETCH_FAILED: &str = "OMEMO 2 public keys could not be fetched or published";
const NO_DEVICES: &str = "This contact has no OMEMO 2 devices";
const NOBODY_REACHABLE: &str = "No other room member's OMEMO 2 keys could be used";
fn unusable_published_keys(result: &Result<Option<Vec<Target>>>) -> bool {
    matches!(result, Err(Error::InvalidBundle(_) | Error::Invalid("PQ bundle")))
}
fn probe_available(result: Result<Option<Vec<Target>>>) -> Result<bool> {
    match result {
        Ok(targets) => Ok(targets.is_some()),
        // This mode is definitively unavailable. Automatic may try another encrypted mode.
        Err(Error::InvalidBundle(_) | Error::Invalid("PQ bundle")) => Ok(false),
        Err(error) => Err(error),
    }
}
fn pep_error(error: pep::Error) -> Error {
    match error {
        pep::Error::Crypto(error) => error,
        pep::Error::PublicAccess => Error::Unavailable(NOT_READABLE),
        pep::Error::Request(_) => Error::Unavailable(FETCH_FAILED),
    }
}
/// Whether failing to get one room member's keys is a reason the sender may choose to leave that
/// member out. Unreviewed keys, a changed identity and anything about our own devices never are.
pub(crate) fn skippable(error: &Error) -> bool {
    matches!(
        error,
        Error::InvalidBundle(_) | Error::Unavailable(NOT_READABLE | FETCH_FAILED | NO_DEVICES)
    )
}
/// [`skippable`] for a failure that is only available as the text shown to the user.
pub(crate) fn skippable_reason(reason: &str) -> bool {
    matches!(reason, NOT_READABLE | FETCH_FAILED | NO_DEVICES)
}
impl Worker {
    async fn run(self, mut requests: channel::UnboundedReceiver<Request>,
        mut frames: channel::Receiver<Request>, mut preview: channel::Receiver<Request>,
        review_results: channel::UnboundedSender<Request>) {
        let mut worker=self;
                    let mut recovery = crate::crypto::keyring_recovery_timer();
                    let mut reviews = tokio::task::JoinSet::new();
                    let mut pending_reviews = BTreeMap::<String, Request>::new();
                    let mut review_revisions = BTreeMap::<String,u64>::new();
                    let mut review_revision = 0u64;
                    loop { tokio::select! { biased;
                        _ = recovery.tick(), if worker.online && worker.local.is_none() => { if crate::crypto::vault::unlocked().await { worker.process(Request::Online(true)).await; } },
                        request = requests.recv() => {
                            let Some(request) = request else { break };
                            if worker.ready {
                                if let Some(peer) = review_peer(&request) {
                                    review_revision=review_revision.wrapping_add(1);
                                    review_revisions.insert(peer.to_owned(),review_revision);
                                    pending_reviews.insert(peer.to_owned(),request);
                                    continue;
                                }
                            }
                            if matches!(request, Request::Online(_)) { reviews.abort_all();pending_reviews.clear();review_revisions.clear(); }
                            if let Request::DiscoveryReady(ref fetched)=request {
                                if review_revisions.get(&fetched.conversation)!=Some(&fetched.revision) {continue;}
                                review_revisions.remove(&fetched.conversation);
                            }
                            worker.process(request).await;
                        },
                        _ = reviews.join_next(), if !reviews.is_empty() => {},
                        _ = std::future::ready(()), if !pending_reviews.is_empty() && reviews.len()<4 => {
                            let (_,request)=pending_reviews.pop_first().unwrap();
                            match worker.discovery_plan(&request) {
                                Ok((conversation,peers,before)) => {
                                    let revision=review_revisions[&conversation];
                                    let pep=worker.pep().unwrap();
                                    let owner=worker.owner.clone();let id=worker.local.as_ref().unwrap().id;
                                    let results=review_results.clone();
                                    reviews.spawn(async move {
                                        let started=Instant::now();
                                        let result=fetch_review(pep,owner,id,&conversation,peers).await;
                                        let _=results.send(Request::DiscoveryReady(DiscoveryReady{conversation,revision,before,result,started}));
                                    });
                                }
                                Err(error) => worker.status(Some(describe(&error))),
                            }
                        },
                        frame = frames.recv() => { let Some(frame) = frame else { break }; worker.process(frame).await; },
                        request = preview.recv() => { let Some(request) = request else { break }; worker.process(request).await; },
                    }}
    }

    fn emit(&self, event: BackendEvent) {
        let _ = self
            .events
            .send((self.generation, self.owner.clone(), event));
    }
    fn status(&mut self, error: Option<String>) {
        let fingerprint = self
            .local
            .as_mut()
            .and_then(|local| local.fingerprint().ok())
            .unwrap_or_default();
        let status = Status {
            enabled: self.local.is_some(),
            ready: self.ready && self.online,
            device: self.local.as_ref().map_or(0, |local| local.id),
            fingerprint,
            text: error.unwrap_or_else(|| {
                if self.ready {
                    "OMEMO 2 ready"
                } else {
                    "OMEMO 2 is preparing or disconnected"
                }
                .into()
            }),
        };
        let _ = self.network.send(Command::PqReady(status.ready));
        self.emit(BackendEvent::PqCrypto(status));
    }
    fn pep(&self) -> Result<Pep> {
        Pep::new(
            iq::Client::new(self.network.clone()),
            &self.owner,
            self.local.as_ref().ok_or(Error::Incomplete)?.id,
        )
    }
    fn history(&self) -> Result<Option<crate::storage::Store>> {
        let path = self.root.join("history.sqlite3");
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(crate::storage::Store {
            db: rusqlite::Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?,
        }))
    }
    fn blind(&self, peer: &str, conversation: Option<&str>) -> Result<bool> {
        Ok(self
            .history()?
            .map(|history| history.blind_trust_for(&self.owner, peer, conversation))
            .transpose()?
            .unwrap_or(false))
    }
    fn review_pins(&mut self, peer: &str) -> Result<Vec<(u32, String)>> {
        Ok(self.reviews(peer)?.into_iter().map(|r| (r.device,r.fingerprint)).collect())
    }
    fn discovery_plan(&mut self, request: &Request) -> Result<(String,Vec<String>,BTreeMap<String,Vec<(u32,String)>>)> {
        let (conversation,peers)=match request {
            Request::Review(peer)|Request::RefreshTrust(peer) => {
                let mut peers=vec![peer.clone()];
                if peer!=&self.owner {peers.push(self.owner.clone());}
                (peer.clone(),peers)
            }
            Request::ReviewRoom{peer,members} => (peer.clone(),members.iter().cloned().collect()),
            _=>return Err(Error::Incomplete),
        };
        let mut before=BTreeMap::new();
        for peer in &peers {before.insert(peer.clone(),self.review_pins(peer)?);}
        Ok((conversation,peers,before))
    }
    async fn apply_discovery(&mut self, fetched: DiscoveryReady) -> Result<()> {
        if !self.ready || !self.online {return Ok(());}
        // Never let an older result (including a failure) invalidate a newer identity/cache.
        for (peer,before) in &fetched.before {
            if &self.review_pins(peer)?!=before {return Ok(());}
        }
        let peers=match fetched.result {
            Ok(peers)=>peers,
            Err(error)=>{
                for peer in fetched.before.keys() {
                    self.bundles.retain(|(address,_),_|address!=peer);
                    self.lists.remove(peer);
                }
                return Err(error);
            }
        };
        let mut devices=Vec::new();
        for found in peers {
            if self.lists.len()>=256 && !self.lists.contains_key(&found.peer) {self.lists.clear();}
            self.remember_devices(&found.peer,&found.ids)?;
            self.lists.insert(found.peer.clone(),(fetched.started,found.ids));
            let blind=self.blind(&found.peer,Some(&fetched.conversation))?;
            for (id,bundle) in found.bundles {
                if let Some(bundle)=&bundle {
                    self.local.as_mut().ok_or(Error::Incomplete)?.observe(&found.peer,id,bundle,blind)?;
                }
                if self.bundles.len()>=1024 {self.bundles.clear();}
                self.bundles.insert((found.peer.clone(),id),(fetched.started,bundle));
            }
            devices.extend(self.reviews(&found.peer)?);
        }
        self.emit(BackendEvent::PqDevices{peer:fetched.conversation.clone(),devices});
        self.retry(&fetched.conversation).await;
        Ok(())
    }
    async fn local(&mut self, create: bool) -> Result<()> {
        if self.local.is_none() {
            self.local = Some(Device::open(&self.root, &self.owner, create).await?);
            eprintln!("Monogram encryption: PQ OMEMO local keys loaded");
        }
        Ok(())
    }
    async fn initialize(&mut self) -> Result<()> {
        if !self.online {
            return Err(Error::Unavailable("Connect before setting up OMEMO 2"));
        }
        if self.ready && !self.publication_pending {
            return Ok(());
        }
        self.status(Some("Preparing OMEMO 2…".into()));
        self.local(true).await?;
        let bundle = Bundle::from_parts(self.local.as_mut().unwrap().prepare()?)?;
        let own=match self.pep()?.initialize(&bundle).await {
            Ok(own)=>own,
            Err(error)=>{self.retry("").await; return Err(pep_error(error));}
        };
        let owner=self.owner.clone();
        self.remember_devices(&owner,&pep::ids(Some(&own))?)?;
        self.publication_pending = false;
        self.ready = true;
        self.status(None);
        self.recover().await?;
        self.retry("").await;
        Ok(())
    }
    fn remember_devices(&mut self, peer: &str, ids: &BTreeSet<u32>) -> Result<()> {
        let key=format!("cached-devices/{}",native::peer_key(peer,1)?);
        let value=serde_json::to_vec(ids).map_err(|_|Error::Incomplete)?;
        let tx=self.local.as_mut().ok_or(Error::Incomplete)?.begin()?;
        if tx.get(&key)?.as_deref().map(|v|v.as_slice())!=Some(value.as_slice()) {tx.put(&key,Some(&value))?;tx.commit()?;}
        Ok(())
    }
    fn remembered_devices(&mut self, peer: &str) -> Result<Option<BTreeSet<u32>>> {
        let key=format!("cached-devices/{}",native::peer_key(peer,1)?);
        let tx=self.local.as_mut().ok_or(Error::Incomplete)?.begin()?;
        let Some(value)=tx.get(&key)? else{return Ok(None);};
        let ids:BTreeSet<u32>=serde_json::from_slice(&value).map_err(|_|Error::Incomplete)?;
        if ids.len()>128 {return Err(Error::Incomplete);}
        for id in &ids {crate::crypto::address(peer,*id)?;}
        Ok(Some(ids))
    }
    async fn devices(&mut self, peer: &str, force: bool) -> Result<BTreeSet<u32>> {
        crate::crypto::address(peer, 1)?;
        if !force {
            if let Some((time, ids)) = self
                .lists
                .get(peer)
                .filter(|(time, _)| time.elapsed() < Duration::from_secs(60))
            {
                let _ = time;
                return Ok(ids.clone());
            }
        }
        let ids = pep::ids(self.pep()?.devices(peer).await.map_err(pep_error)?.as_ref())?;
        self.remember_devices(peer,&ids)?;
        if self.lists.len() >= 256 && !self.lists.contains_key(peer) {
            self.lists.clear();
        }
        self.lists
            .insert(peer.into(), (Instant::now(), ids.clone()));
        Ok(ids)
    }
    async fn observe(
        &mut self,
        peer: &str,
        id: u32,
        force: bool,
        conversation: Option<&str>,
    ) -> Result<Option<Bundle>> {
        if !force {
            if let Some((_, bundle)) = self
                .bundles
                .get(&(peer.into(), id))
                .filter(|(time, _)| time.elapsed() < Duration::from_secs(60))
            {
                let Some(bundle) = bundle.clone() else {return Ok(None);};
                let blind = self.blind(peer, conversation)?;
                self.local
                    .as_mut()
                    .ok_or(Error::Incomplete)?
                    .observe(peer, id, &bundle, blind)?;
                return Ok(Some(bundle));
            }
        }
        self.bundles.remove(&(peer.into(), id));
        let xml = self
            .pep()?
            .item(peer, pep::BUNDLES, Some(&id.to_string()))
            .await
            .map_err(pep_error)?;
        let Some(xml) = xml else {
            if self.bundles.len() >= 1024 {self.bundles.clear();}
            self.bundles.insert((peer.into(),id),(Instant::now(),None));
            return Ok(None);
        };
        let bundle = Bundle::parse(&xml).map_err(|error| match error {
            Error::Invalid(_) | Error::Native(_) => {
                Error::invalid_bundle(crate::encryption_policy::Mode::Pq.name(), peer, None)
            }
            other => other,
        })?;
        let blind = self.blind(peer, conversation)?;
        self.local
            .as_mut()
            .ok_or(Error::Incomplete)?
            .observe(peer, id, &bundle, blind)?;
        if self.bundles.len() >= 1024 {
            self.bundles.clear();
        }
        self.bundles
            .insert((peer.into(), id), (Instant::now(), Some(bundle.clone())));
        Ok(Some(bundle))
    }
    fn session_targets(&mut self, peer: &str, optional: bool) -> Result<Option<Vec<Target>>> {
        let cached=match self.lists.get(peer) {Some((_,ids))=>Some(ids.clone()),None=>self.remembered_devices(peer)?};
        let Some(ids)=cached else{return Ok(None);};
        let local=self.local.as_mut().ok_or(Error::Incomplete)?;
        let local_id=local.id;
        let tx=local.begin()?;
        let mut targets=Vec::new();
        for id in ids {
            if peer==self.owner && id==local_id {continue;}
            if tx.get(&format!("blocked/{}",native::peer_key(peer,id)?))?.is_some() {continue;}
            if native::trust_record(&tx,peer,id)?.is_none() || !native::has_session(&tx,peer,id)? {return Ok(None);}
            targets.push(Target{peer:peer.into(),device:id,bundle:None});
        }
        Ok((optional || !targets.is_empty()).then_some(targets))
    }
    async fn targets(
        &mut self,
        peer: &str,
        optional: bool,
        force: bool,
        conversation: Option<&str>,
    ) -> Result<Option<Vec<Target>>> {
        if !force {
            if let Some(targets)=self.session_targets(peer,optional)? {return Ok(Some(targets));}
        }
        let ids = self.devices(peer, force).await?;
        if ids.is_empty() {
            return if optional { Ok(Some(vec![])) } else { Ok(None) };
        }
        let local_id = self.local.as_ref().ok_or(Error::Incomplete)?.id;
        let mut result = Vec::new();
        let mut missing = false;
        for id in ids {
            if peer == self.owner && id == local_id {
                continue;
            }
            {
                let tx = self.local.as_mut().ok_or(Error::Incomplete)?.begin()?;
                if tx
                    .get(&format!("blocked/{}", native::peer_key(peer, id)?))?
                    .is_some()
                {
                    continue;
                }
                // One missing session can put the entire device list on this path.
                // Only fetch bundles for devices that still need one, except on recovery.
                if !force && native::trust_record(&tx, peer, id)?.is_some()
                    && native::has_session(&tx, peer, id)?
                {
                    result.push(Target { peer: peer.into(), device: id, bundle: None });
                    continue;
                }
            }
            let bundle = match self.observe(peer, id, force, conversation).await {
                Ok(bundle) => bundle,
                Err(Error::InvalidBundle(_) | Error::Invalid("PQ bundle"))
                    if self.blind(peer, conversation)? => None,
                Err(error) => return Err(error),
            };
            let local = self.local.as_mut().ok_or(Error::Incomplete)?;
            let tx = local.begin()?;
            if bundle.is_none() {
                // Match mobile XmppPqOmemo.targets: absent keys need a pinned ratchet.
                let trusted = native::trust_record(&tx, peer, id)?;
                if trusted.as_ref().is_none_or(|pin| pin.len() != 2625)
                    || !native::has_session(&tx, peer, id)?
                {
                    missing = true;
                    continue;
                }
            }
            let trusted = native::trust_record(&tx, peer, id)?;
            let Some(trusted) = trusted else {
                return Err(if peer == self.owner {
                    Error::OwnDeviceTrustRequired
                } else {
                    Error::TrustRequired
                });
            };
            if trusted.len() != 2625 {
                return Err(Error::Incomplete);
            }
            native::authorize(
                &tx,
                peer,
                id,
                trusted[..33].try_into().map_err(|_| Error::Incomplete)?,
                &trusted[33..],
            )?;
            result.push(Target {
                peer: peer.into(),
                device: id,
                bundle,
            });
        }
        if result.is_empty() && !optional {
            return Err(if missing {
                Error::invalid_bundle(crate::encryption_policy::Mode::Pq.name(), peer, None)
            } else {
                Error::TrustRequired
            });
        }
        Ok(Some(result))
    }
    async fn discover(&mut self, peer: &str, conversation: Option<&str>) -> Result<Vec<Review>> {
        self.initialize().await?;
        let ids = self.devices(peer, true).await?;
        for id in ids {
            if peer != self.owner || id != self.local.as_ref().unwrap().id {
                self.observe(peer, id, true, conversation).await?;
            }
        }
        self.reviews(peer)
    }
    fn reviews(&mut self, peer: &str) -> Result<Vec<Review>> {
        Ok(self
            .local
            .as_mut()
            .unwrap()
            .review(peer)?
            .into_iter()
            .map(|review| Review {
                peer: review.peer,
                device: review.device,
                fingerprint: review.fingerprint,
                trust: match review.trust {
                    Trust::Trusted => "trusted",
                    Trust::Rejected => "rejected",
                    Trust::Undecided => "undecided",
                }
                .into(),
            })
            .collect())
    }
    async fn recipients(&mut self, peer: &str) -> Result<Option<Vec<Target>>> {
        self.initialize().await?;
        let Some(mut targets) = self.targets(peer, false, false, Some(peer)).await? else {
            return Ok(None);
        };
        if peer != self.owner {
            let owner = self.owner.clone();
            targets.extend(
                self.targets(&owner, true, false, Some(peer))
                    .await?
                    .unwrap_or_default(),
            );
        }
        Ok(Some(targets))
    }
    /// Every room member's devices. With `skip_unreachable`, members whose keys cannot be used are
    /// left out and returned with the reason; the user chose that with Send Anyway. Never our own
    /// account, never unreviewed keys, and nothing is sent when nobody else is left.
    async fn room_targets(
        &mut self,
        recipients: &RoomRecipients,
        skip_unreachable: bool,
    ) -> Result<(Option<Vec<Target>>, Vec<(String, String)>)> {
        self.initialize().await?;
        if recipients.members.is_empty() || !recipients.members.contains_key(&self.owner) {
            return Err(Error::Unavailable(
                "A complete room member list is required for encryption",
            ));
        }
        let mut targets = Vec::new();
        let mut skipped = Vec::new();
        for peer in recipients.members.keys() {
            let own = peer == &self.owner;
            let found = match self
                .targets(peer, own, false, Some(&recipients.room))
                .await
            {
                Ok(Some(found)) => found,
                Ok(None) if skip_unreachable && !own => {
                    skipped.push((peer.clone(), NO_DEVICES.to_owned()));
                    continue;
                }
                Ok(None) => return Ok((None, skipped)),
                Err(error) if skip_unreachable && !own && skippable(&error) => {
                    skipped.push((peer.clone(), error.to_string()));
                    continue;
                }
                Err(error) => return Err(error),
            };
            targets.extend(found);
            if targets.len() > 500 {
                return Err(Error::Invalid("PQ recipient limit"));
            }
        }
        if !skipped.is_empty() && skipped.len() + 1 >= recipients.members.len() {
            return Err(Error::Unavailable(NOBODY_REACHABLE));
        }
        Ok((Some(targets), skipped))
    }
    fn clear_message(
        &self,
        peer: &str,
        message: &Message,
        quote: &str,
        room: bool,
    ) -> Result<(Element, Element)> {
        if message.upload.is_some()
            || message.attachment.as_ref().is_some_and(|file| {
                !file.valid_outgoing(true) || message.poll.is_some() || message.action.is_some()
            })
        {
            return Err(Error::Invalid("PQ attachment"));
        }
        let root = protocol::outgoing(peer, message, quote);
        let mut plain = Element::builder("message", payload::CLIENT)
            .attr("from".try_into().unwrap(), &self.owner)
            .attr("to".try_into().unwrap(), peer)
            .attr(
                "type".try_into().unwrap(),
                if room { "groupchat" } else { "chat" },
            )
            .attr("id".try_into().unwrap(), &message.wire_id)
            .build();
        for child in root.children().filter(|child| payload::allowed(child)) {
            plain.append_child(child.clone());
        }
        Ok((root, plain))
    }
    async fn encrypted(
        &mut self,
        peer: &str,
        message: &Message,
        quote: &str,
        room: Option<&RoomRecipients>,
    ) -> Result<(Element, Vec<(String, String)>)> {
        if !self.online {
            return Err(Error::Unavailable("OMEMO 2 is disconnected"));
        }
        let (targets, skipped) = if let Some(room) = room {
            self.room_targets(room, message.skip_unreachable).await?
        } else {
            (self.recipients(peer).await?, Vec::new())
        };
        let targets = targets.ok_or(Error::Unavailable(NO_DEVICES))?;
        if !message.fingerprint.is_empty()
            && self.local.as_mut().unwrap().fingerprint()? != message.fingerprint
        {
            return Err(Error::Changed);
        }
        let (root, plain) = self.clear_message(peer, message, quote, room.is_some())?;
        let encrypted = match wire::encrypt(self.local.as_mut().unwrap(), &plain, &targets, false).await {
            Ok(encrypted)=>encrypted,
            Err(Error::Native(_)|Error::TrustRequired|Error::OwnDeviceTrustRequired)=>{
                let mut refreshed=Vec::new();
                let mut peers:BTreeSet<_>=targets.iter().map(|target|target.peer.clone()).collect();
                peers.insert(self.owner.clone());
                for address in peers {
                    let own=address==self.owner;
                    refreshed.extend(self.targets(&address,own,true,Some(peer)).await?.ok_or(Error::Unavailable(NO_DEVICES))?);
                }
                wire::encrypt(self.local.as_mut().unwrap(),&plain,&refreshed,false).await?
            }
            Err(error)=>return Err(error),
        };
        let mut outer = Element::builder("message", payload::CLIENT)
            .attr("from".try_into().unwrap(), &self.owner)
            .attr("to".try_into().unwrap(), peer)
            .attr(
                "type".try_into().unwrap(),
                if room.is_some() { "groupchat" } else { "chat" },
            )
            .attr("id".try_into().unwrap(), &message.wire_id)
            .append(encrypted)
            .build();
        for child in root.children().filter(|child| !payload::allowed(child)) {
            outer.append_child(child.clone());
        }
        if !outer
            .children()
            .any(|child| child.is("store", "urn:xmpp:hints"))
        {
            outer.append_child(Element::builder("store", "urn:xmpp:hints").build());
        }
        Ok((outer, skipped))
    }
    async fn send_wire(&self, xml: Element, room: Option<(&RoomRecipients, u64)>) -> Result<()> {
        let (reply, result) = oneshot::channel();
        let command = if let Some((recipients, epoch)) = room {
            let current = crate::rooms::members::fetch(
                &iq::Client::new(self.network.clone()),
                &recipients.room,
            )
            .await
            .map_err(|_| Error::Unavailable("Could not verify final room membership"))?;
            if current.affiliations != recipients.members {
                return Err(Error::Unavailable("Room membership changed before sending"));
            }
            Command::RoomWire {
                xml,
                peer: recipients.room.clone(),
                epoch,
                revision: recipients.revision,
                reply,
            }
        } else {
            Command::Wire { xml, reply }
        };
        self.network.send(command).map_err(|_| Error::Uncertain)?;
        if tokio::time::timeout(Duration::from_secs(20), result)
            .await
            .is_ok_and(|reply| reply.unwrap_or(false))
        {
            Ok(())
        } else {
            Err(Error::Uncertain)
        }
    }
    async fn incoming(&mut self, frame: Frame, room: Option<RoomContext>) -> Result<()> {
        self.local(false).await?;
        if room
            .as_ref()
            .is_some_and(|room| room.sender.author == self.owner)
            && frame
                .xml
                .get_child("encrypted", NS)
                .and_then(|encrypted| encrypted.get_child("header", NS))
                .and_then(|header| bundle::positive(header.attr("sid")).ok())
                == self.local.as_ref().map(|local| local.id)
        {
            if frame.archive.is_some() {
                self.archived_duplicate(&frame, room.as_ref(), true);
            }
            return Ok(());
        }
        let (_, outer, _) = metadata(&self.owner, &frame, room.as_ref())
            .ok_or(Error::Invalid("PQ message route"))?;
        let (sender, destination) = if let Some(room) = &room {
            (room.sender.author.clone(), room.sender.room.clone())
        } else {
            payload::routing(&frame.xml)?
        };
        let stamp = chrono::DateTime::parse_from_rfc3339(&outer.timestamp)
            .map(|time| time.timestamp_millis())
            .unwrap_or_else(|_| chrono::Utc::now().timestamp_millis());
        let conversation = if room.is_some() || sender == self.owner {
            &destination
        } else {
            &sender
        };
        // A message's own identity is never trusted. For a first-contact prekey message, take the
        // sender's identity from their own PEP bundle (recorded under the blind policy) instead.
        let local = self.local.as_ref().ok_or(Error::Incomplete)?;
        let (local_id, owner) = (local.id, self.owner.clone());
        if let Some(sid) = wire::prekey_sender(&frame.xml, &owner, local_id)
            .filter(|sid| !(sender == owner && *sid == local_id))
        {
            let unknown = {
                let key = native::peer_key(&sender, sid)?;
                let tx = self.local.as_mut().ok_or(Error::Incomplete)?.begin()?;
                tx.get(&format!("blocked/{key}"))?.is_none()
                    && native::trust_record(&tx, &sender, sid)?.is_none()
            };
            if unknown && self.blind(&sender, Some(conversation))? {
                // Failure only means receive() reports TrustRequired and the message is retried.
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    self.observe(&sender, sid, false, Some(conversation)),
                )
                .await;
            }
        }
        let received = wire::receive(
            self.local.as_mut().unwrap(),
            &frame.xml,
            &sender,
            &destination,
            stamp,
            Context {
                archive: frame.archive,
                historical: frame.historical,
                receipt_to: frame.receipt_to,
                room,
            },
        )
        .await?;
        self.deliver(received).await
    }
    async fn deliver(&mut self, received: wire::Received) -> Result<()> {
        let frame = Frame {
            xml: received.outer.clone(),
            archive: received.context.archive.clone(),
            historical: received.context.historical,
            receipt_to: received.context.receipt_to.clone(),
        };
        if let Some(mut content) = received.content {
            let (peer, mut outer, historical) =
                metadata(&self.owner, &frame, received.context.room.as_ref())
                    .ok_or(Error::Invalid("PQ metadata"))?;
            let mut message = if let Some(room) = &received.context.room {
                content.set_attr("".into(), "type".try_into().unwrap(), "chat");
                content.set_attr(
                    "".into(),
                    "from".try_into().unwrap(),
                    room.sender.author.as_str(),
                );
                content.set_attr("".into(), "to".try_into().unwrap(), self.owner.as_str());
                let mut projected = protocol::normalize_protected(&content, &self.owner, None)
                    .ok_or(Error::Invalid("PQ room content"))?
                    .1;
                projected.id = outer.id.clone();
                projected.sender = outer.sender.clone();
                projected.author = outer.author.clone();
                projected.own = outer.own;
                projected.wire_id = outer.wire_id.clone();
                projected.aliases.clear();
                projected
            } else {
                protocol::normalize_protected(&content, &self.owner, None)
                    .ok_or(Error::Invalid("PQ content"))?
                    .1
            };
            message.set_encryption(crate::encryption_policy::Mode::Pq, received.fingerprint);
            message.markable_id = outer.markable_id.clone();
            message.unavailable = false;
            message.aliases.append(&mut outer.aliases);
            message
                .aliases
                .push(format!("pq:{}", received.token.digest()));
            message.timestamp = outer.timestamp;
            message.time = outer.time;
            self.emit(BackendEvent::PqEncrypted {
                peer,
                message,
                historical: received.context.historical || historical,
                receipt_to: received.context.receipt_to,
                token: received.token,
            });
        } else {
            self.accept(received.token).await?;
        }
        Ok(())
    }
    async fn accept(&mut self, token: Token) -> Result<()> {
        wire::accepted(self.local.as_mut().ok_or(Error::Incomplete)?, &token)?;
        if self.online
            && self.ready
            && (self.publication_pending || self.local.as_mut().unwrap().needs_replenish()?)
        {
            self.publication_pending = true;
            let bundle = Bundle::from_parts(self.local.as_mut().unwrap().prepare()?)?;
            self.pep()?.replenish(&bundle).await.map_err(pep_error)?;
            self.publication_pending = false;
        }
        Ok(())
    }
    async fn recover(&mut self) -> Result<()> {
        for received in wire::pending(self.local.as_mut().ok_or(Error::Incomplete)?)? {
            self.deliver(received).await?;
        }
        Ok(())
    }
    async fn retry(&mut self, peer: &str) {
        let Ok(Some(history)) = self.history() else {
            return;
        };
        let rows = (|| -> Result<Vec<Message>> {
            let mut query = history.db.prepare("SELECT body FROM (SELECT body,timestamp FROM messages WHERE account=?1 AND (?2='' OR peer=?2 OR (?3=1 AND json_extract(body,'$.own')=1)) AND json_extract(body,'$.unavailable')=1 AND json_extract(body,'$.encryption_mode')='Pq' AND length(json_extract(body,'$.ciphertext'))>0 ORDER BY timestamp DESC LIMIT 128) ORDER BY timestamp ASC")?;
            let bodies = query
                .query_map(
                    rusqlite::params![self.owner, peer, peer == self.owner],
                    |row| row.get::<_, String>(0),
                )?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            Ok(bodies
                .into_iter()
                .filter_map(|body| serde_json::from_str(&body).ok())
                .collect())
        })();
        let Ok(messages) = rows else {
            return;
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        for message in messages {
            if tokio::time::Instant::now() >= deadline { break; }
            let Ok(mut xml) = bundle::document(&message.ciphertext, wire::MAX_WIRE) else {
                continue;
            };
            if peer == self.owner
                && !payload::routing(&xml).is_ok_and(|(sender, _)| sender == self.owner)
            {
                continue;
            }
            if xml.get_child("delay", "urn:xmpp:delay").is_none() {
                xml.append_child(
                    Element::builder("delay", "urn:xmpp:delay")
                        .attr("stamp".try_into().unwrap(), message.timestamp.clone())
                        .build(),
                );
            }
            let frame = Frame {
                xml,
                archive: None,
                historical: true,
                receipt_to: None,
            };
            let room = message.legacy_room_sender.as_ref().map(|sender| {
                let mut metadata = message.clone();
                metadata.ciphertext.clear();
                RoomContext {
                    sender: sender.clone(),
                    metadata,
                }
            });
            let _ = tokio::time::timeout_at(deadline, self.incoming(frame, room)).await;
        }
    }
    async fn process(&mut self, request: Request) {
        match request {
            Request::DeviceList {peer,ids}=>{
                if self.online && self.local.is_some() {
                    let known=peer==self.owner || self.remembered_devices(&peer).ok().flatten().is_some();
                    if known {
                        if peer==self.owner && !ids.contains(&self.local.as_ref().unwrap().id) {
                            self.ready=false; self.status(Some("Your PQ device list changed; retry setup".into()));
                        }else if let Err(error)=self.remember_devices(&peer,&ids) {self.status(Some(error.to_string()));}
                        else {self.lists.insert(peer,(Instant::now(),ids));}
                    }
                }
            }
            Request::BundlesChanged(peer)=>{self.bundles.retain(|(owner,_),_|owner!=&peer);}
            Request::DiscoveryReady(fetched) => {
                let peer=fetched.conversation.clone();
                if let Err(error)=self.apply_discovery(fetched).await {
                    self.emit(BackendEvent::CryptoError{peer,text:describe(&error)});
                }
            }
            Request::Online(online) => {
                self.online = online;
                self.bundles.clear();
                self.lists.clear();
                if online {
                    match self.initialize().await {
                        Ok(()) => {
                            let owner = self.owner.clone();
                            self.retry(&owner).await;
                        }
                        Err(error) => self.status(Some(describe(&error))),
                    }
                } else {
                    self.ready = false;
                    self.status(None);
                }
            }
            Request::Enable => {
                if let Err(error) = self.initialize().await {
                    self.status(Some(describe(&error)));
                }
            }
            Request::Probe { peer, reply } => {
                let mut result = self.recipients(&peer).await;
                if unusable_published_keys(&result) {
                    self.lists.clear();
                    self.bundles.clear();
                    result = self.recipients(&peer).await;
                }
                let result = probe_available(result);
                if let Err(error) = &result {
                    eprintln!("Monogram encryption probe PQ direct: {}", error.diagnostic());
                }
                let _ = reply.send(result);
            }
            Request::ProbeRoom { recipients, reply, skip_unreachable } => {
                let mut result = self
                    .room_targets(&recipients, skip_unreachable)
                    .await
                    .map(|(targets, _)| targets);
                if unusable_published_keys(&result) {
                    self.lists.clear();
                    self.bundles.clear();
                    result = self
                        .room_targets(&recipients, skip_unreachable)
                        .await
                        .map(|(targets, _)| targets);
                }
                let result = probe_available(result);
                if let Err(error) = &result {
                    eprintln!("Monogram encryption probe PQ room: {}", error.diagnostic());
                }
                let _ = reply.send(result);
            }
            Request::Review(peer) | Request::RefreshTrust(peer) => {
                if peer == self.owner && self.ready {
                    match self.pep() {
                        Ok(pep) => {
                            if let Err(error) = pep.announce().await {
                                self.status(Some(describe(&pep_error(error))));
                            }
                        }
                        Err(error) => self.status(Some(describe(&error))),
                    }
                }
                self.bundles.retain(|(address, _), _| address != &peer);
                self.lists.remove(&peer);
                self.process_review(&peer).await;
            }
            Request::ReviewRoom { peer, members } => {
                let mut devices = Vec::new();
                let mut failed = None;
                for member in members {
                    match self.discover(&member, Some(&peer)).await {
                        Ok(found) => devices.extend(found),
                        Err(error) => {
                            failed = Some(error);
                            break;
                        }
                    }
                }
                if let Some(error) = failed {
                    self.emit(BackendEvent::CryptoError {
                        peer,
                        text: describe(&error),
                    });
                } else {
                    self.emit(BackendEvent::PqDevices {
                        peer: peer.clone(),
                        devices,
                    });
                    self.retry(&peer).await;
                }
            }
            Request::Decide { keys, approve } => {
                for (peer, devices) in keys {
                    for (id, fingerprint) in devices {
                        let result = self
                            .local
                            .as_mut()
                            .ok_or(Error::Incomplete)
                            .and_then(|local| local.decide(&peer, id, &fingerprint, approve));
                        if let Err(error) = result {
                            self.emit(BackendEvent::CryptoError {
                                peer: peer.clone(),
                                text: describe(&error),
                            });
                        }
                    }
                    self.process_review(&peer).await;
                }
            }
            Request::Send {
                peer,
                message,
                quote,
            } => {
                let result = match self.encrypted(&peer, &message, &quote, None).await {
                    Ok((xml, _)) => self.send_wire(xml, None).await,
                    Err(error) => Err(error),
                };
                self.sent(peer, message.wire_id, result);
            }
            Request::SendRoom {
                recipients,
                message,
                quote,
                epoch,
            } => {
                let peer = recipients.room.clone();
                let mut skipped = Vec::new();
                let result = match self
                    .encrypted(&peer, &message, &quote, Some(&recipients))
                    .await
                {
                    Ok((xml, left_out)) => {
                        skipped = left_out;
                        self.send_wire(xml, Some((&recipients, epoch))).await
                    }
                    Err(error) => Err(error),
                };
                let sent = result.is_ok();
                self.sent(peer.clone(), message.wire_id.clone(), result);
                if sent && !skipped.is_empty() {
                    self.emit(BackendEvent::SentPartially {
                        peer,
                        id: message.wire_id,
                        skipped,
                    });
                }
            }
            Request::Incoming(frame) => {
                self.receive(frame, None).await;
            }
            Request::IncomingRoom {
                frame,
                sender,
                metadata,
            } => {
                self.receive(frame, Some(RoomContext { sender, metadata }))
                    .await;
            }
            Request::Preview { frame, room, reply } => {
                let result = self.incoming(frame, room).await;
                let _ = reply.send(
                    result.is_ok() || matches!(result, Err(Error::Invalid("PQ duplicate message"))),
                );
            }
            Request::Accepted(token) => {
                if let Err(error) = self.accept(token).await {
                    self.status(Some(describe(&error)));
                }
            }
        }
    }
    async fn process_review(&mut self, peer: &str) {
        match self.discover(peer, Some(peer)).await {
            Ok(mut devices) => {
                if peer != self.owner {
                    let owner = self.owner.clone();
                    match self.discover(&owner, Some(peer)).await {
                        Ok(own) => devices.extend(own),
                        Err(error) => {
                            devices.extend(self.reviews(&owner).unwrap_or_default());
                            self.emit(BackendEvent::CryptoError {
                                peer: owner,
                                text: describe(&error),
                            });
                        }
                    }
                }
                self.emit(BackendEvent::PqDevices {
                    peer: peer.into(),
                    devices,
                });
            }
            Err(error) => self.emit(BackendEvent::CryptoError {
                peer: peer.into(),
                text: describe(&error),
            }),
        }
        self.retry(peer).await;
    }
    fn sent(&self, peer: String, id: String, result: Result<()>) {
        match result {
            Ok(()) => self.emit(BackendEvent::Sent { peer, id }),
            Err(error) => {
                eprintln!("Monogram encrypted send PQ: {}", error.diagnostic());
                let uncertain = matches!(error, Error::Uncertain);
                self.emit(if uncertain {
                    BackendEvent::Uncertain {
                        peer: peer.clone(),
                        id,
                    }
                } else {
                    BackendEvent::Failed {
                        peer: peer.clone(),
                        id,
                        reason: format!("{} [{}]", describe(&error), error.diagnostic()),
                    }
                });
                // A failed send already carries its reason in the toast.
                if uncertain {
                    self.emit(BackendEvent::CryptoError {
                        peer,
                        text: describe(&error),
                    });
                }
            }
        }
    }
    // Duplicate ciphertext produces no decrypted event. Only acknowledge it
    // when the original is already durable in this conversation.
    fn archived_duplicate(&self, frame: &Frame, room: Option<&RoomContext>, own_echo: bool) {
        let Some((peer, outer, _)) = metadata(&self.owner, frame, room) else { return };
        let Ok(Some(history)) = self.history() else { return };
        let id = if own_echo {
            history.own_wire_id(&self.owner, &peer, &outer.wire_id).ok().flatten()
        } else {
            let route = match room {
                Some(r) => Some((r.sender.author.clone(), r.sender.room.clone())),
                None => payload::routing(&frame.xml).ok(),
            };
            route.and_then(|(sender, destination)| wire::digest(&frame.xml, &sender, &destination).ok())
                .and_then(|digest| history.known(&self.owner, &peer, outer.own, &[format!("pq:{digest}")]))
        };
        if let Some(id) = id {
            self.emit(BackendEvent::CryptoAliases {
                peer, own: outer.own, id,
                aliases: outer.aliases.into_iter().filter(|a| a.starts_with("archive:") || a.starts_with("room-archive:")).collect(),
                markable_id: String::new(), legacy_sticker: false, legacy_reply: None,
            });
        }
    }

    async fn receive(&mut self, frame: Frame, room: Option<RoomContext>) {
        if let Err(error) = self.incoming(frame.clone(), room.clone()).await {
            if matches!(error, Error::Invalid("PQ duplicate message")) {
                if frame.archive.is_some() {
                    self.archived_duplicate(&frame, room.as_ref(), false);
                }
                return;
            }
            if let Some(event) = unavailable(&self.owner, &frame, room.as_ref(), &describe(&error))
            {
                self.emit(event);
            }
        }
    }
}

#[cfg(test)]
mod actor_tests {
    use super::*;
    use crate::{encryption_policy::Mode, model::Account, protocol::Session};
    use std::sync::mpsc::Receiver;
    #[test]
    fn unusable_public_keys_allow_an_encrypted_fallback_without_hiding_local_failures() {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            for error in [Error::InvalidBundle(None), Error::Invalid("PQ bundle")] {
                let mode = crate::encryption_policy::select(
                    async { probe_available(Err(error)) },
                    async { Ok::<_, Error>(true) },
                ).await.unwrap();
                assert_eq!(mode, Mode::Legacy);
            }
            for error in [Error::TrustRequired, Error::OwnDeviceTrustRequired, Error::Vault,
                Error::Unavailable("connection interrupted"), Error::Invalid("PQ ratchet or authentication")] {
                assert!(probe_available(Err(error)).is_err());
            }
            assert!(!probe_available(Ok(None)).unwrap());
            assert!(probe_available(Ok(Some(vec![]))).unwrap());
        });
    }
    #[test]
    fn stale_own_bundle_does_not_block_conversation_blind_trust() {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async{
            const OWNER:&str="owner@example.invalid";const PEER:&str="peer@example.invalid";
            let root=std::env::temp_dir().join(format!("monogram-pq-stale-own-{}",uuid::Uuid::new_v4()));std::fs::create_dir_all(&root).unwrap();
            let history=crate::storage::Store{db:rusqlite::Connection::open(root.join("history.sqlite3")).unwrap()};history.db.execute_batch("CREATE TABLE preferences(key TEXT PRIMARY KEY,value TEXT)").unwrap();history.set_blind_trust(OWNER,PEER,true).unwrap();
            let mut local=Device::memory(OWNER,81).unwrap();local.prepare().unwrap();
            let mut phone=Device::memory(OWNER,82).unwrap();let phone_bundle=Bundle::from_parts(phone.prepare().unwrap()).unwrap();
            let mut contact=Device::memory(PEER,83).unwrap();let contact_bundle=Bundle::from_parts(contact.prepare().unwrap()).unwrap();
            let mut rejected=Device::memory(OWNER,85).unwrap();let rejected_bundle=Bundle::from_parts(rejected.prepare().unwrap()).unwrap();
            local.observe(OWNER,85,&rejected_bundle,false).unwrap();local.decide(OWNER,85,&rejected_bundle.fingerprint().unwrap(),false).unwrap();
            let hidden=std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));let hide=hidden.clone();
            let missing_contact=std::sync::Arc::new(std::sync::atomic::AtomicU8::new(0));let missing=missing_contact.clone();
            let missing_queries=std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));let queried=missing_queries.clone();
            let established_queries = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let established = established_queries.clone();
            let (network,mut requests)=channel::unbounded_channel();let (events,_)=mpsc::channel();
            let server=tokio::spawn(async move{
                const PUBSUB:&str="http://jabber.org/protocol/pubsub";
                while let Some(Command::Iq{to,payload,reply,..})=requests.recv().await {
                    let requested=payload.get_child("items",PUBSUB).unwrap();let node=requested.attr("node").unwrap();let id=requested.children().next().unwrap().attr("id").unwrap();
                    if node==pep::BUNDLES && to==PEER && id=="84" {queried.fetch_add(1,std::sync::atomic::Ordering::Relaxed);}
                    if node == pep::BUNDLES && to == PEER && id == "83" {
                        established.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    let payload=if node==pep::DEVICES {
                        let ids=if to==OWNER {vec![81,82,84,85]}else {match missing.load(std::sync::atomic::Ordering::Acquire) {1=>vec![83,84],2=>vec![84],_=>vec![83]}};
                        let mut devices=Element::builder("devices",super::super::NS);
                        for id in ids {devices=devices.append(Element::builder("device",super::super::NS).attr("id".try_into().unwrap(),id.to_string()).build());}
                        Some(devices.build())
                    }else if to==OWNER && id=="82" && !hide.load(std::sync::atomic::Ordering::Acquire){Some(phone_bundle.xml())}
                    else if to==OWNER && id=="85"{Some(rejected_bundle.xml())}
                    else if to==PEER && id=="83"{Some(contact_bundle.xml())}else{None};
                    let mut items=Element::builder("items",PUBSUB).attr("node".try_into().unwrap(),node);
                    if let Some(payload)=payload {items=items.append(Element::builder("item",PUBSUB).attr("id".try_into().unwrap(),id).append(payload).build());}
                    let _=reply.send(Ok(Some(Element::builder("pubsub",PUBSUB).append(items.build()).build())));
                }
            });
            let mut worker=Worker{owner:OWNER.into(),generation:1,network,events,root:root.clone(),local:Some(local),online:true,ready:true,publication_pending:false,bundles:BTreeMap::new(),lists:BTreeMap::new()};
            let targets=worker.recipients(PEER).await.unwrap().unwrap();
            assert_eq!(targets.iter().map(|target|(target.peer.as_str(),target.device)).collect::<Vec<_>>(),vec![(PEER,83),(OWNER,82)]);
            let rows=worker.reviews(OWNER).unwrap();assert!(rows.iter().any(|row|row.device==82 && row.trust=="trusted"));assert!(rows.iter().any(|row|row.device==85 && row.trust=="rejected"));
            let plain:Element=format!("<message xmlns='jabber:client' from='{OWNER}' to='{PEER}'><body>Stale own bundle regression</body></message>").parse().unwrap();
            wire::encrypt(worker.local.as_mut().unwrap(),&plain,&targets,false).await.unwrap();
            hidden.store(true,std::sync::atomic::Ordering::Release);
            let own=worker.targets(OWNER,true,true,Some(PEER)).await.unwrap().unwrap();assert_eq!(own.len(),1);assert_eq!(own[0].device,82);assert!(own[0].bundle.is_none());
            wire::encrypt(worker.local.as_mut().unwrap(),&plain,&own,false).await.unwrap();
            let reaction:Element=format!("<message xmlns='jabber:client' from='{OWNER}' to='{PEER}'><reactions xmlns='urn:xmpp:reactions:0' id='target'><reaction>❤️</reaction></reactions></message>").parse().unwrap();
            wire::encrypt(worker.local.as_mut().unwrap(),&reaction,&targets,false).await.unwrap();
            missing_contact.store(1,std::sync::atomic::Ordering::Release);
            let contact=worker.targets(PEER,false,true,Some(PEER)).await.unwrap().unwrap();
            assert_eq!(contact.iter().map(|target|target.device).collect::<Vec<_>>(),vec![83],"mobile skips stale contact entries while retaining valid recipient devices");
            let before = established_queries.load(std::sync::atomic::Ordering::Relaxed);
            let missing_before = missing_queries.load(std::sync::atomic::Ordering::Relaxed);
            for (time, _) in worker.bundles.values_mut() {
                *time -= Duration::from_secs(61);
            }
            let after_idle = worker.targets(PEER, false, false, Some(PEER)).await.unwrap().unwrap();
            assert_eq!(after_idle.iter().map(|t| t.device).collect::<Vec<_>>(), [83]);
            assert_eq!(missing_queries.load(std::sync::atomic::Ordering::Relaxed), missing_before + 1);
            assert_eq!(established_queries.load(std::sync::atomic::Ordering::Relaxed), before,
                "a stale sibling must not make an established device wait for its bundle after idle");
            missing_contact.store(2,std::sync::atomic::Ordering::Release);
            assert!(matches!(worker.targets(PEER,false,true,Some(PEER)).await,Err(Error::InvalidBundle(_))),"a required contact with no bundle/session must still fail closed");
            let before=missing_queries.load(std::sync::atomic::Ordering::Relaxed);
            let (reply,result)=oneshot::channel();worker.process(Request::Probe{peer:PEER.into(),reply}).await;
            assert!(!result.await.unwrap().unwrap(),"Automatic can try another encrypted mode when these published keys cannot be used");
            assert_eq!(missing_queries.load(std::sync::atomic::Ordering::Relaxed)-before,1,"cached absence avoids the duplicate query; one authoritative refresh remains");
            missing_contact.store(0,std::sync::atomic::Ordering::Release);
            let (reply,result)=oneshot::channel();worker.process(Request::Probe{peer:PEER.into(),reply}).await;
            assert!(result.await.unwrap().unwrap(),"freshly republished valid keys recover without manual review");
            drop(worker);server.abort();drop(history);std::fs::remove_dir_all(root).unwrap();
        });
    }

    #[test]
    fn own_carbon_explicit_review_restores_original_contact_history_row() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let owner = "owner@example.invalid";
                let peer = "contact@example.invalid";
                let root = std::env::temp_dir()
                    .join(format!("monogram-pq-own-carbon-{}", uuid::Uuid::new_v4()));
                std::fs::create_dir_all(&root).unwrap();
                let memory = crate::storage::Store::open(true).unwrap();
                memory
                    .db
                    .execute(
                        "VACUUM INTO ?",
                        [root.join("history.sqlite3").to_str().unwrap()],
                    )
                    .unwrap();
                let history = crate::storage::Store {
                    db: rusqlite::Connection::open(root.join("history.sqlite3")).unwrap(),
                };
                history
                    .save_account(&Account {
                        jid: owner.into(),
                        host: "example.invalid".into(),
                        port: 5222,
                        direct_tls: false,
                    })
                    .unwrap();
                history.set_blind_trust(owner,peer,false).unwrap(); // Explicit strict-policy opt-out.
                let mut local = Device::memory(owner, 81).unwrap();
                let local_bundle = Bundle::from_parts(local.prepare().unwrap()).unwrap();
                let mut phone = Device::memory(owner, 82).unwrap();
                phone.prepare().unwrap();
                phone
                    .observe(owner, local.id, &local_bundle, false)
                    .unwrap();
                phone
                    .decide(owner, local.id, &local_bundle.fingerprint().unwrap(), true)
                    .unwrap();
                let plain = Element::builder("message", payload::CLIENT)
                    .attr("from".try_into().unwrap(), owner)
                    .attr("to".try_into().unwrap(), peer)
                    .attr("type".try_into().unwrap(), "chat")
                    .attr("id".try_into().unwrap(), "own-carbon-regression")
                    .append(
                        Element::builder("body", payload::CLIENT)
                            .append("Own carbon restored")
                            .build(),
                    )
                    .build();
                let encrypted = wire::encrypt(
                    &mut phone,
                    &plain,
                    &[Target {
                        peer: owner.into(),
                        device: local.id,
                        bundle: Some(local_bundle.clone()),
                    }],
                    false,
                )
                .await
                .unwrap();
                let mut outer = Element::builder("message", payload::CLIENT)
                    .attr("from".try_into().unwrap(), owner)
                    .attr("to".try_into().unwrap(), peer)
                    .attr("type".try_into().unwrap(), "chat")
                    .attr("id".try_into().unwrap(), "own-carbon-regression")
                    .append(encrypted)
                    .build();
                outer.append_child(
                    Element::builder("delay", "urn:xmpp:delay")
                        .attr("stamp".try_into().unwrap(), chrono::Utc::now().to_rfc3339())
                        .build(),
                );
                let frame = Frame {
                    xml: outer,
                    archive: None,
                    historical: false,
                    receipt_to: None,
                };
                let (network, _commands) = channel::unbounded_channel();
                let (events, receive) = mpsc::channel();
                let mut worker = Worker {
                    owner: owner.into(),
                    generation: 1,
                    network,
                    events,
                    root: root.clone(),
                    local: Some(local),
                    online: false,
                    ready: false,
                    publication_pending: false,
                    bundles: BTreeMap::new(),
                    lists: BTreeMap::new(),
                };
                assert!(matches!(
                    worker.incoming(frame.clone(), None).await,
                    Err(Error::OwnDeviceTrustRequired)
                ));
                worker.receive(frame, None).await;
                let BackendEvent::Message {
                    peer: actual,
                    message: pending,
                    ..
                } = receive.recv().unwrap().2
                else {
                    panic!("expected pending own carbon")
                };
                assert_eq!(actual, peer);
                assert!(pending.own && pending.unavailable);
                let mut state = history.load_windowed(owner);
                history
                    .save_chat_message(owner, state.chat_for(peer), Some(&pending))
                    .unwrap();
                let rows = worker.reviews(owner).unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].trust, "undecided");
                let keys = BTreeMap::from([(
                    owner.to_string(),
                    BTreeMap::from([(rows[0].device, rows[0].fingerprint.clone())]),
                )]);
                worker
                    .process(Request::Decide {
                        keys,
                        approve: true,
                    })
                    .await;
                let mut restored = receive
                    .try_iter()
                    .find_map(|(_, _, event)| match event {
                        BackendEvent::PqEncrypted {
                            peer: actual,
                            message,
                            token,
                            ..
                        } => Some((actual, message, token)),
                        _ => None,
                    })
                    .expect("explicit own review must retry the actual contact chat");
                assert_eq!(restored.0, peer);
                restored.1.id = history.known_message(owner, peer, &restored.1).expect(
                    "original unavailable row must resolve through authenticated wire aliases",
                );
                assert_eq!(restored.1.id, pending.id);
                assert_eq!(restored.1.text, "Own carbon restored");
                assert!(!restored.1.unavailable);
                history
                    .save_chat_message(owner, state.chat_for(peer), Some(&restored.1))
                    .unwrap();
                worker.accept(restored.2).await.unwrap();
                assert_eq!(
                    history.message(owner, peer, &pending.id).unwrap().text,
                    "Own carbon restored"
                );
                let count: i64 = history
                    .db
                    .query_row("SELECT count(*) FROM messages", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(count, 1);
                // Enabling blind trust on this chat covers new authenticated own keys,
                // but cannot override a device the user explicitly blocked.
                history.set_blind_trust(owner, peer, true).unwrap();
                worker
                    .local
                    .as_mut()
                    .unwrap()
                    .decide(owner, phone.id, &rows[0].fingerprint, false)
                    .unwrap();
                let local_bundle =
                    Bundle::from_parts(worker.local.as_mut().unwrap().prepare().unwrap()).unwrap();
                let mut other = Device::memory(owner, 83).unwrap();
                let other_bundle = Bundle::from_parts(other.prepare().unwrap()).unwrap();
                // A message never vouches for its own key: first-use trust comes from the sender's
                // own published bundle, which the worker finds cached here.
                worker
                    .bundles
                    .insert((owner.into(), 83), (Instant::now(), Some(other_bundle)));
                other.observe(owner, 81, &local_bundle, false).unwrap();
                other
                    .decide(owner, 81, &local_bundle.fingerprint().unwrap(), true)
                    .unwrap();
                for (sender, blocked) in [(&mut phone, true), (&mut other, false)] {
                    let encrypted = wire::encrypt(
                        sender,
                        &plain,
                        &[Target {
                            peer: owner.into(),
                            device: 81,
                            bundle: Some(local_bundle.clone()),
                        }],
                        false,
                    )
                    .await
                    .unwrap();
                    let outer = Element::builder("message", payload::CLIENT)
                        .attr("from".try_into().unwrap(), owner)
                        .attr("to".try_into().unwrap(), peer)
                        .attr("type".try_into().unwrap(), "chat")
                        .attr("id".try_into().unwrap(), uuid::Uuid::new_v4().to_string())
                        .append(encrypted)
                        .build();
                    let result = worker
                        .incoming(
                            Frame {
                                xml: outer,
                                archive: None,
                                historical: false,
                                receipt_to: None,
                            },
                            None,
                        )
                        .await;
                    if blocked {
                        assert!(matches!(result, Err(Error::OwnDeviceTrustRequired)));
                    } else {
                        result.unwrap();
                    }
                    let review = worker
                        .reviews(owner)
                        .unwrap()
                        .into_iter()
                        .find(|row| row.device == sender.id)
                        .unwrap();
                    assert_eq!(review.trust, if blocked { "rejected" } else { "trusted" });
                }
                drop(history);
                drop(memory);
                drop(worker);
                std::fs::remove_dir_all(root).unwrap();
            });
    }
    fn wait(events: &Receiver<Envelope>, wanted: impl Fn(&BackendEvent) -> bool) -> BackendEvent {
        let deadline = Instant::now() + Duration::from_secs(35);
        loop {
            let (_, _, event) = events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("PQ actor event deadline");
            if let BackendEvent::Status {
                error: true, text, ..
            } = &event
            {
                panic!("Fixture connection failed: {text}");
            }
            if let BackendEvent::PqCrypto(status) = &event {
                eprintln!("PQ fixture actor: {} ready={}", status.text, status.ready);
            }
            if let BackendEvent::CryptoError { text, .. } = &event {
                eprintln!("PQ fixture diagnostic: {text}");
            }
            if wanted(&event) {
                return event;
            }
        }
    }
    fn start(name: &str) -> (Session, Receiver<Envelope>) {
        let (events, receive) = mpsc::channel();
        (
            Session::start(
                Account {
                    jid: format!("{name}@localhost"),
                    host: "localhost".into(),
                    port: std::env::var("MONOGRAM_IT_PORT").unwrap().parse().unwrap(),
                    direct_tls: false,
                },
                "fixture-password".into(),
                1,
                events,
            ),
            receive,
        )
    }
    fn ready(events: &Receiver<Envelope>) -> Status {
        match wait(
            events,
            |event| matches!(event, BackendEvent::PqCrypto(status) if status.ready),
        ) {
            BackendEvent::PqCrypto(status) => status,
            _ => unreachable!(),
        }
    }
    fn review(session: &Session, events: &Receiver<Envelope>, peer: &str) -> Vec<Review> {
        session.send(Command::PqCrypto(Request::Review(peer.into())));
        match wait(
            events,
            |event| matches!(event, BackendEvent::PqDevices { peer: who, .. } if who == peer),
        ) {
            BackendEvent::PqDevices { devices, .. } => devices,
            _ => unreachable!(),
        }
    }
    fn approve(session: &Session, rows: &[Review]) {
        let mut keys: BTreeMap<String, BTreeMap<u32, String>> = BTreeMap::new();
        for row in rows {
            keys.entry(row.peer.clone())
                .or_default()
                .insert(row.device, row.fingerprint.clone());
        }
        session.send(Command::PqCrypto(Request::Decide {
            keys,
            approve: true,
        }));
    }
    fn send(session: &Session, status: &Status, peer: &str, body: &str) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        let mut message = Message {
            id: id.clone(),
            wire_id: id.clone(),
            sender: "alice@localhost".into(),
            author: "You".into(),
            own: true,
            text: body.into(),
            timestamp: chrono::Utc::now().to_rfc3339(),
            delivery: "sending".into(),
            ..Default::default()
        };
        message.set_encryption(Mode::Pq, status.fingerprint.clone());
        assert!(session.send(Command::Send {
            peer: peer.into(),
            message,
            quote: String::new()
        }));
        id
    }
    fn persist(
        session: &Session,
        events: &Receiver<Envelope>,
        owner: &str,
        peer: &str,
        body: &str,
    ) {
        let event = wait(
            events,
            |event| matches!(event, BackendEvent::PqEncrypted { message, .. } if message.text == body),
        );
        let BackendEvent::PqEncrypted {
            peer: address,
            message,
            token,
            ..
        } = event
        else {
            unreachable!()
        };
        assert_eq!(address, peer);
        assert_eq!(message.mode(), Mode::Pq);
        assert!(!message.unavailable);
        assert_eq!(message.fingerprint.len(), 128);
        let store = crate::storage::Store::open(false).unwrap();
        store
            .save_account(&Account {
                jid: owner.into(),
                host: "localhost".into(),
                port: std::env::var("MONOGRAM_IT_PORT").unwrap().parse().unwrap(),
                direct_tls: false,
            })
            .unwrap();
        let mut state = store.load_windowed(owner);
        store
            .save_chat_message(owner, state.chat_for(peer), Some(&message))
            .unwrap();
        assert!(store.message(owner, peer, &message.id).is_some());
        session.send(Command::PqCrypto(Request::Accepted(token)));
    }
    #[test]
    #[ignore = "Requires the private TLS Prosody and isolated keyring fixture"]
    fn real_tls_actor_pep_review_send_and_durable_acceptance() {
        assert_eq!(
            std::env::var("MONOGRAM_KEYRING_FIXTURE").as_deref(),
            Ok("1")
        );
        let _ = tokio_xmpp::rustls::crypto::aws_lc_rs::default_provider().install_default();
        let (alice, a) = start("alice");
        let (bob, b) = start("bob");
        let alice_status = ready(&a);
        let bob_status = ready(&b);
        let alice_rows = review(&alice, &a, "bob@localhost");
        let bob_rows = review(&bob, &b, "alice@localhost");
        assert_eq!(alice_rows.len(), 1);
        assert_eq!(bob_rows.len(), 1);
        assert_eq!(alice_rows[0].fingerprint, bob_status.fingerprint);
        assert_eq!(bob_rows[0].fingerprint, alice_status.fingerprint);
        approve(&alice, &alice_rows);
        approve(&bob, &bob_rows);
        let trusted_a = review(&alice, &a, "bob@localhost");
        let trusted_b = review(&bob, &b, "alice@localhost");
        assert!(trusted_a.iter().all(|row| row.trust == "trusted"));
        assert!(trusted_b.iter().all(|row| row.trust == "trusted"));
        let (reply, probe) = oneshot::channel();
        alice.send(Command::PqCrypto(Request::Probe {
            peer: "bob@localhost".into(),
            reply,
        }));
        assert!(probe.blocking_recv().unwrap().unwrap());
        for owner in ["alice@localhost", "bob@localhost"] {
            let path = lifecycle::root()
                .join("crypto")
                .join(lifecycle::hex(&openssl::sha::sha256(owner.as_bytes())))
                .join("pq/pq.sqlite3");
            let db = rusqlite::Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let count: u32 = db
                .query_row(
                    "SELECT count(*) FROM pq_records WHERE key LIKE 'session/%'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                count, 0,
                "capability probe must not create a discarded session"
            );
        }
        if let Ok(path) = std::env::var("MONOGRAM_PQ_ACTOR_ARTIFACT") {
            let rows: Vec<_> = trusted_a.iter().map(|row| serde_json::json!({"peer":row.peer,"device":row.device,"fingerprint":row.fingerprint,"trust":row.trust})).collect();
            let public = serde_json::json!({"owner":"alice@localhost","peer":"bob@localhost","status":{"enabled":alice_status.enabled,"ready":alice_status.ready,"device":alice_status.device,"fingerprint":alice_status.fingerprint,"text":alice_status.text},"rows":rows});
            std::fs::write(path, serde_json::to_vec_pretty(&public).unwrap()).unwrap();
        }
        send(
            &alice,
            &alice_status,
            "bob@localhost",
            "Real PQ actor over TLS",
        );
        persist(
            &bob,
            &b,
            "bob@localhost",
            "alice@localhost",
            "Real PQ actor over TLS",
        );
        send(&bob, &bob_status, "alice@localhost", "PQ actor reply");
        persist(
            &alice,
            &a,
            "alice@localhost",
            "bob@localhost",
            "PQ actor reply",
        );
        drop(alice);
        drop(bob);
    }

    mod room_skip {
        use super::*;
        use crate::rooms::members::Affiliation;
        const OWNER: &str = "owner@example.invalid";
        const BOB: &str = "bob@example.invalid";
        const CAROL: &str = "carol@example.invalid";
        const DAVE: &str = "dave@example.invalid";
        const ERIN: &str = "erin@example.invalid";
        const ROOM: &str = "room@conference.example.invalid";

        /// A worker for OWNER in ROOM against a fake server. BOB is healthy; CAROL's server refuses
        /// her device list; DAVE has no devices; ERIN lists a device whose bundle is missing.
        /// `blind` is the room's blind-trust setting (without it BOB's key is unreviewed) and
        /// `owner_broken` makes the owner's own list unreadable.
        async fn new_worker(blind: bool, owner_broken: bool) -> (Worker, tokio::task::JoinHandle<()>, std::path::PathBuf) {
            let root = std::env::temp_dir().join(format!("monogram-pq-room-skip-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).unwrap();
            let history = crate::storage::Store { db: rusqlite::Connection::open(root.join("history.sqlite3")).unwrap() };
            history.db.execute_batch("CREATE TABLE preferences(key TEXT PRIMARY KEY,value TEXT)").unwrap();
            history.set_blind_trust(OWNER, ROOM, blind).unwrap();
            history.set_blind_trust(OWNER, BOB, blind).unwrap();
            let mut local = Device::memory(OWNER, 81).unwrap();
            local.prepare().unwrap();
            let mut bob = Device::memory(BOB, 83).unwrap();
            let bob_bundle = Bundle::from_parts(bob.prepare().unwrap()).unwrap();
            let (network, mut requests) = channel::unbounded_channel();
            let (events, _) = mpsc::channel();
            let server = tokio::spawn(async move {
                const PUBSUB: &str = "http://jabber.org/protocol/pubsub";
                while let Some(Command::Iq { to, payload, reply, .. }) = requests.recv().await {
                    let requested = payload.get_child("items", PUBSUB).unwrap();
                    let node = requested.attr("node").unwrap().to_owned();
                    let id = requested.children().next().and_then(|c| c.attr("id")).unwrap_or("").to_owned();
                    let refused = node == pep::DEVICES && (to == CAROL || (to == OWNER && owner_broken));
                    if refused {
                        let _ = reply.send(Err(iq::Error::Rejected { condition: "forbidden".into(), pubsub: None }));
                        continue;
                    }
                    let content = if node == pep::DEVICES {
                        let ids: Vec<u32> = match to.as_str() {
                            OWNER => vec![81],
                            BOB => vec![83],
                            ERIN => vec![84],
                            _ => vec![],
                        };
                        let mut devices = Element::builder("devices", super::super::NS);
                        for id in ids {
                            devices = devices.append(Element::builder("device", super::super::NS).attr("id".try_into().unwrap(), id.to_string()).build());
                        }
                        Some(devices.build())
                    } else if to == BOB && id == "83" {
                        Some(bob_bundle.xml())
                    } else {
                        None
                    };
                    let mut items = Element::builder("items", PUBSUB).attr("node".try_into().unwrap(), node.as_str());
                    if let Some(content) = content {
                        items = items.append(Element::builder("item", PUBSUB).attr("id".try_into().unwrap(), id.as_str()).append(content).build());
                    }
                    let _ = reply.send(Ok(Some(Element::builder("pubsub", PUBSUB).append(items.build()).build())));
                }
            });
            let worker = Worker {
                owner: OWNER.into(),
                generation: 1,
                network,
                events,
                root: root.clone(),
                local: Some(local),
                online: true,
                ready: true,
                publication_pending: false,
                bundles: BTreeMap::new(),
                lists: BTreeMap::new(),
            };
            (worker, server, root)
        }
        fn room(members: &[&str]) -> RoomRecipients {
            RoomRecipients {
                room: ROOM.into(),
                revision: 1,
                members: members.iter().map(|m| (m.to_string(), Affiliation::Member)).collect(),
            }
        }
        fn runtime() -> tokio::runtime::Runtime {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
        }
        fn clean(root: std::path::PathBuf) {
            let _ = std::fs::remove_dir_all(root);
        }

        #[test]
        fn stalled_background_discovery_does_not_delay_a_warm_send() {
            send_with_stalled_discovery(false);
        }
        #[test]
        fn first_send_with_persisted_session_does_not_wait_for_discovery() {
            send_with_stalled_discovery(true);
        }
        fn send_with_stalled_discovery(cold_cache: bool) {
            runtime().block_on(tokio::task::LocalSet::new().run_until(async {
                let (mut worker,server,root)=new_worker(true,false).await;
                let targets=worker.recipients(BOB).await.unwrap().unwrap();
                let plain:Element=format!("<message xmlns='jabber:client' from='{OWNER}' to='{BOB}'><body>initial fixture</body></message>").parse().unwrap();
                wire::encrypt(worker.local.as_mut().unwrap(),&plain,&targets,false).await.unwrap();
                server.abort();
                if cold_cache {
                    let (_,_,before)=worker.discovery_plan(&Request::Review(BOB.into())).unwrap();
                    assert!(worker.apply_discovery(DiscoveryReady{conversation:BOB.into(),revision:1,before,started:Instant::now(),result:Err(Error::Unavailable(FETCH_FAILED))}).await.is_err());
                    worker.lists.clear();worker.bundles.clear();
                }
                let (network,mut remote)=channel::unbounded_channel();worker.network=network;
                let (seen,seen_rx)=oneshot::channel();let (wire,wire_rx)=oneshot::channel();
                let key_queries=std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
                let observed_queries=key_queries.clone();
                let remote=tokio::spawn(async move {
                    let mut seen=Some(seen);let mut wire=Some(wire);let mut held=Vec::new();
                    while let Some(command)=remote.recv().await {
                        match command {
                            Command::Iq{reply,..} => {
                                observed_queries.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                                held.push(reply);
                                if let Some(seen)=seen.take(){let _=seen.send(());}
                            }
                            Command::Wire{xml,reply} => {
                                assert!(xml.get_child("encrypted",super::super::NS).is_some());
                                let _=reply.send(true);
                                if let Some(wire)=wire.take(){let _=wire.send(());}
                            }
                            _=>panic!("unexpected fixture command"),
                        }
                    }
                });
                let (tx,requests)=channel::unbounded_channel();let (_incoming,frames)=channel::channel(1);
                let (_previews,previews)=channel::channel(1);
                let actor=tokio::task::spawn_local(worker.run(requests,frames,previews,tx.clone()));
                if !cold_cache {
                    tx.send(Request::Review(BOB.into())).unwrap();
                    tokio::time::timeout(Duration::from_secs(2),seen_rx).await.unwrap().unwrap();
                }
                let message=Message{wire_id:"fast-send".into(),text:"fixture".into(),..Default::default()};
                let started=Instant::now();
                tx.send(Request::Send{peer:BOB.into(),message,quote:String::new()}).unwrap();
                tokio::time::timeout(Duration::from_millis(400),wire_rx).await.expect("discovery blocked the send actor").unwrap();
                eprintln!("PQ send while background discovery is stalled: {:?}",started.elapsed());
                tokio::task::yield_now().await;
                if cold_cache {assert_eq!(key_queries.load(std::sync::atomic::Ordering::Relaxed),0,"sending triggered server key checks");}
                actor.abort();remote.abort();clean(root);
            }));
        }

        #[test]
        fn delayed_discovery_cannot_replace_an_identity_observed_while_fetching() {
            runtime().block_on(async {
                let (mut worker,server,root)=new_worker(true,false).await;
                worker.recipients(BOB).await.unwrap().unwrap();
                let (_,_,before)=worker.discovery_plan(&Request::Review(BOB.into())).unwrap();
                let old=worker.bundles[&(BOB.to_owned(),83)].1.clone().unwrap();
                let mut replacement=Device::memory(BOB,83).unwrap();
                let changed=Bundle::from_parts(replacement.prepare().unwrap()).unwrap();
                worker.local.as_mut().unwrap().observe(BOB,83,&changed,true).unwrap();
                let expected=worker.review_pins(BOB).unwrap();
                worker.apply_discovery(DiscoveryReady{conversation:BOB.into(),revision:1,before:before.clone(),started:Instant::now(),
                    result:Ok(vec![DiscoveryPeer{peer:BOB.into(),ids:BTreeSet::from([83]),bundles:vec![(83,Some(old))]}])}).await.unwrap();
                assert_eq!(worker.review_pins(BOB).unwrap(),expected,"stale discovery rolled identity trust backwards");
                worker.bundles.insert((BOB.to_owned(),83),(Instant::now(),Some(changed)));
                worker.apply_discovery(DiscoveryReady{conversation:BOB.into(),revision:1,before,started:Instant::now(),
                    result:Err(Error::Invalid("delayed discovery failure"))}).await.unwrap();
                assert!(worker.bundles.contains_key(&(BOB.to_owned(),83)),"stale failure discarded a newer identity cache");
                server.abort();clean(root);
            });
        }

        #[test]
        fn without_the_choice_an_unreachable_member_blocks_the_room() {
            runtime().block_on(async {
                let (mut worker, server, root) = new_worker(true, false).await;
                let error = worker.room_targets(&room(&[OWNER, BOB, CAROL]), false).await.err().expect("an error");
                assert!(matches!(error, Error::Unavailable(FETCH_FAILED)), "{error:?}");
                server.abort();
                clean(root);
            });
        }

        #[test]
        fn with_the_choice_every_unusable_member_is_left_out_with_the_reason() {
            runtime().block_on(async {
                let (mut worker, server, root) = new_worker(true, false).await;
                let (targets, skipped) = worker.room_targets(&room(&[OWNER, BOB, CAROL, DAVE, ERIN]), true).await.unwrap();
                let targets = targets.expect("BOB's device is a target");
                assert_eq!(targets.iter().map(|t| (t.peer.as_str(), t.device)).collect::<Vec<_>>(), vec![(BOB, 83)]);
                assert_eq!(
                    skipped,
                    vec![
                        (CAROL.to_owned(), FETCH_FAILED.to_owned()),
                        (DAVE.to_owned(), NO_DEVICES.to_owned()),
                        (ERIN.to_owned(), "No usable OMEMO2 keys from erin@example.invalid; refresh device review".to_owned()),
                    ],
                    "who was left out and why, as the message details show it"
                );
                server.abort();
                clean(root);
            });
        }

        /// The room probe is what automatic selection runs: with the choice it still finds the room
        /// encryptable, without it the room is reported as blocked.
        #[test]
        fn the_probe_honours_the_choice() {
            runtime().block_on(async {
                let (mut worker, server, root) = new_worker(true, false).await;
                let blocked = worker.room_targets(&room(&[OWNER, BOB, DAVE]), false).await.unwrap();
                assert!(blocked.0.is_none(), "a member with no devices makes the room not encryptable");
                let (probe, skipped) = worker.room_targets(&room(&[OWNER, BOB, DAVE]), true).await.unwrap();
                assert!(probe.is_some(), "with the choice the room can be encrypted");
                assert_eq!(skipped.len(), 1);
                server.abort();
                clean(root);
            });
        }

        #[test]
        fn unreviewed_keys_and_our_own_devices_are_never_skipped() {
            runtime().block_on(async {
                // BOB's key is unreviewed (no blind trust in the room): reviewing is required.
                let (mut worker, server, root) = new_worker(false, false).await;
                let error = worker.room_targets(&room(&[OWNER, BOB, CAROL]), true).await.err().expect("an error");
                assert!(matches!(error, Error::TrustRequired), "{error:?}");
                server.abort();
                clean(root);

                // Our own list unreadable: not a reason to leave anyone out.
                let (mut worker, server, root) = new_worker(true, true).await;
                assert!(worker.room_targets(&room(&[OWNER, BOB, CAROL]), true).await.is_err());
                server.abort();
                clean(root);
            });
        }

        #[test]
        fn nothing_is_sent_when_nobody_but_the_sender_is_reachable() {
            runtime().block_on(async {
                let (mut worker, server, root) = new_worker(true, false).await;
                let error = worker.room_targets(&room(&[OWNER, CAROL, DAVE]), true).await.err().expect("an error");
                assert!(matches!(error, Error::Unavailable(NOBODY_REACHABLE)), "{error:?}");
                server.abort();
                clean(root);
            });
        }

        #[test]
        fn the_text_shown_to_the_user_is_recognised_for_exactly_the_skippable_errors() {
            for error in [
                Error::Unavailable(NOT_READABLE),
                Error::Unavailable(FETCH_FAILED),
                Error::Unavailable(NO_DEVICES),
                Error::invalid_bundle("OMEMO2", ERIN, None),
            ] {
                assert!(skippable(&error), "{error:?}");
                assert!(crate::crypto::skippable_reason(&error.to_string()), "{error}");
            }
            for error in [Error::TrustRequired, Error::OwnDeviceTrustRequired, Error::Changed, Error::Unavailable(NOBODY_REACHABLE), Error::Unavailable("OMEMO 2 is disconnected")] {
                assert!(!skippable(&error), "{error:?}");
                assert!(!crate::crypto::skippable_reason(&error.to_string()), "{error}");
            }
        }
    }
}
