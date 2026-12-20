//! Run in the private GTK sandbox against a fresh localhost Prosody archive.
use crate::{
    crypto::{legacy, pq, service::Request},
    encryption_policy::Mode,
    model::{Account, Chat, Message, State, new_id},
    protocol::{BackendEvent, Command, Envelope, Session},
    ui::Ui,
};
use adw::prelude::*;
use gtk::gio;
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

const OWNER: &str = "bob@localhost";
const PEER: &str = "alice@localhost";

#[path = "archive_omemo.rs"]
mod omemo;
#[path = "archive_room.rs"]
mod room;

fn account(jid: &str) -> Account {
    Account {
        jid: jid.into(),
        host: "127.0.0.1".into(),
        port: std::env::var("MONOGRAM_IT_PORT").unwrap().parse().unwrap(),
        direct_tls: false,
    }
}

#[track_caller]
fn next(rx: &mpsc::Receiver<Envelope>, deadline: Instant) -> Envelope {
    let event = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .expect("waiting for XMPP events");
    if let BackendEvent::Status {
        error: true, text, ..
    } = &event.2
    {
        panic!("XMPP session failed: {text}");
    }
    event
}

fn connect(jid: &str, generation: u64) -> (Session, mpsc::Receiver<Envelope>) {
    let (tx, rx) = mpsc::channel();
    let session = Session::start(account(jid), "fixture-password".into(), generation, tx);
    let deadline = Instant::now() + Duration::from_secs(25);
    while !matches!(
        next(&rx, deadline).2,
        BackendEvent::Status { online: true, .. }
    ) {}
    (session, rx)
}

fn ready(rx: &mpsc::Receiver<Envelope>, mode: Mode) -> String {
    if !mode.encrypted() {
        return String::new();
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        match (mode, next(rx, deadline).2) {
            (Mode::Omemo2, BackendEvent::CryptoStatus(s))
            | (Mode::Legacy, BackendEvent::LegacyStatus(s))
            | (Mode::Pq, BackendEvent::PqCrypto(s))
                if s.ready =>
            {
                assert!(!s.fingerprint.is_empty());
                return s.fingerprint;
            }
            _ => {}
        }
    }
}

fn disconnect(session: Session, rx: mpsc::Receiver<Envelope>) {
    drop(session);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(error) => panic!("Bob's worker did not stop: {error}"),
            Ok(_) => {}
        }
    }
}

// A review queued behind Accepted lets the worker finish journal writes
// before teardown, including the first message's key exchange reply.
fn flush_crypto(ui: &Ui, rx: &mpsc::Receiver<Envelope>, mode: Mode, deadline: Instant) {
    assert!(ui.command(match mode {
        Mode::Omemo2 => Command::Crypto(Request::Review(PEER.into())),
        Mode::Legacy => Command::Legacy(legacy::service::Request::Review(PEER.into())),
        Mode::Pq => Command::PqCrypto(pq::service::Request::Review(PEER.into())),
        Mode::Plain => unreachable!(),
    }));
    while !matches!(
        (mode, next(rx, deadline).2),
        (Mode::Omemo2, BackendEvent::CryptoReview { peer, .. })
            | (Mode::Legacy, BackendEvent::LegacyReview { peer, .. })
            | (Mode::Pq, BackendEvent::PqDevices { peer, .. }) if peer == PEER
    ) {}
}

#[test]
#[ignore = "requires isolated GTK and fresh localhost Prosody with TLS and MAM"]
fn catches_up_across_multiple_real_archive_pages() {
    let _ = tokio_xmpp::rustls::crypto::aws_lc_rs::default_provider().install_default();
    adw::init().unwrap();
    let app = adw::Application::builder()
        .application_id("com.negzero.ArchiveProsody")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    let ui = Ui::new(&app, true);
    ui.store.save_account(&account(OWNER)).unwrap();
    *ui.state.borrow_mut() = State::live(
        OWNER,
        vec![Chat {
            jid: PEER.into(),
            id: "alice".into(),
            ..Default::default()
        }],
    );
    // Keep a second device online so offline delivery cannot mask missing MAM pages.
    let (_mobile, mobile_rx) = connect(OWNER, 1);
    let (sender, _sender_rx) = connect(PEER, 1);
    let send = |range: std::ops::Range<usize>| {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut pending = std::collections::HashSet::new();
        for n in range {
            let wire_id = new_id();
            pending.insert(wire_id.clone());
            assert!(sender.send(Command::Send {
                peer: OWNER.into(),
                message: Message {
                    text: format!("backlog {n}"),
                    wire_id,
                    ..Default::default()
                },
                quote: String::new(),
            }));
        }
        while !pending.is_empty() {
            if let BackendEvent::Message { message, .. } = next(&mobile_rx, deadline).2 {
                pending.remove(&message.wire_id);
            }
        }
    };
    let sync = || {
        let (desktop, rx) = connect(OWNER, ui.generation.get());
        ui.session.replace(Some(desktop));
        ui.online.set(true);
        ui.load_history(true);
        let deadline = Instant::now() + Duration::from_secs(45);
        let mut pages = 0;
        while ui.history_pending.borrow().contains(PEER) {
            let (generation, owner, event) = next(&rx, deadline);
            if let BackendEvent::History { error, .. } = &event {
                assert!(!error);
                pages += 1;
            }
            ui.backend_event(generation, &owner, event);
        }
        ui.session.take();
        ui.backend_event(
            ui.generation.get(),
            OWNER,
            BackendEvent::Status {
                online: false,
                error: false,
                text: "Disconnected".into(),
            },
        );
        pages
    };
    send(0..1);
    assert_eq!(sync(), 1);
    assert_eq!(ui.store.history(OWNER, PEER, None, 200).len(), 1);
    send(1..124);
    let pages = sync();
    assert!(pages >= 3, "only fetched {pages} pages");
    let rows = ui.store.history(OWNER, PEER, None, 200);
    assert_eq!(rows.len(), 124);
    let bodies: std::collections::HashSet<_> = rows.iter().map(|m| m.text.clone()).collect();
    assert_eq!(bodies, (0..124).map(|n| format!("backlog {n}")).collect());
    assert_eq!(sync(), 1, "reconnect must stop at the stored archive ID");
    assert_eq!(ui.store.history(OWNER, PEER, None, 200).len(), 124);
    eprintln!("Recovered 123 missed messages in {pages} pages; replay kept 124 unique rows.");
}
