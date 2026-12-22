use super::*;
use crate::history_window_ui::tests::DISK_STORE;
use std::collections::{HashMap, HashSet};
use tokio::sync::oneshot;

#[test]
#[ignore = "requires isolated GTK, Secret Service and fresh localhost Prosody with MUC MAM"]
fn catches_up_room() {
    room_backlog(Mode::Plain);
}

#[test]
#[ignore = "requires isolated GTK, private keyring and fresh localhost Prosody with MUC MAM"]
fn catches_up_room_legacy() {
    room_backlog(Mode::Legacy);
}

#[test]
#[ignore = "requires isolated GTK, private keyring and fresh localhost Prosody with MUC MAM"]
fn catches_up_room_pq() {
    room_backlog(Mode::Pq);
}

fn room_backlog(mode: Mode) {
    if mode.encrypted() {
        assert_eq!(
            std::env::var("MONOGRAM_KEYRING_FIXTURE").as_deref(),
            Ok("1")
        );
    }
    let _ = tokio_xmpp::rustls::crypto::aws_lc_rs::default_provider().install_default();
    adw::init().unwrap();
    let app = adw::Application::builder()
        .application_id("com.negzero.ArchiveRoomProsody")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    // Crypto replay detection reads the same history.sqlite3 as the UI.
    DISK_STORE.set(mode.encrypted());
    let ui = Ui::new(&app, true);
    DISK_STORE.set(false);
    ui.store.save_account(&account(OWNER)).unwrap();
    if mode.encrypted() {
        ui.store.save_account(&account(PEER)).unwrap();
        // Publish the recipient's bundle before Alice encrypts the seed.
        let (bob, rx) = connect(OWNER, 1);
        ready(&rx, mode);
        disconnect(bob, rx);
    }

    let (sender, sender_rx) = connect(PEER, 1);
    let fingerprint = ready(&sender_rx, mode);
    let (reply, created) = oneshot::channel();
    assert!(sender.send(Command::CreateRoom {
        service: "muc.localhost".into(),
        title: "Archive recovery".into(),
        nick: "Alice".into(),
        reply,
    }));
    let room = created.blocking_recv().unwrap().unwrap().jid;
    if mode.encrypted() {
        for owner in [OWNER, PEER] {
            ui.store.set_blind_trust(owner, &room, true).unwrap();
        }
    }
    *ui.state.borrow_mut() = State::live(
        OWNER,
        vec![Chat {
            jid: room.clone(),
            id: "room".into(),
            group: true,
            ..Default::default()
        }],
    );

    // Grant offline membership before resolving the seed's encryption recipients.
    let (reply, invited) = oneshot::channel();
    assert!(sender.send(Command::InviteRoom {
        peer: room.clone(),
        members: vec![OWNER.into()],
        reply,
    }));
    assert!(invited.blocking_recv().unwrap().unwrap().is_empty());

    let send = |range: std::ops::Range<usize>| {
        let deadline = Instant::now() + Duration::from_secs(180);
        for n in range {
            let wire_id = new_id();
            let mut message = Message {
                kind: "text".into(),
                text: format!("room backlog {n}"),
                wire_id: wire_id.clone(),
                ..Default::default()
            };
            message.set_encryption(mode, fingerprint.clone());
            assert!(sender.send(Command::Send {
                peer: room.clone(),
                message,
                quote: String::new(),
            }));
            loop {
                match next(&sender_rx, deadline).2 {
                    BackendEvent::Message { peer, message, .. }
                        if !mode.encrypted() && peer == room && message.wire_id == wire_id =>
                    {
                        break;
                    }
                    BackendEvent::Sent { id, .. } if mode.encrypted() && id == wire_id => break,
                    BackendEvent::Failed { reason, .. } => panic!("room send {n}: {reason}"),
                    BackendEvent::Uncertain { .. } | BackendEvent::SentPartially { .. } => {
                        panic!("incomplete room send {n}")
                    }
                    _ => {}
                }
            }
        }
        // Encrypted self-echoes are suppressed. Order Bob's join after a
        // round trip to the room on Alice's sending stream.
        if mode.encrypted() {
            assert!(sender.send(Command::History {
                peer: room.clone(),
                before: String::new(),
            }));
            loop {
                match next(&sender_rx, deadline).2 {
                    BackendEvent::History { peer, error, .. } if peer == room => {
                        assert!(!error);
                        break;
                    }
                    BackendEvent::Failed { reason, .. } => panic!("room send failed: {reason}"),
                    BackendEvent::SentPartially { .. } => panic!("incomplete room send"),
                    _ => {}
                }
            }
        }
    };
    send(0..1);

    let sync = |nick: &str, expected_new: std::ops::Range<usize>| {
        let (desktop, rx) = connect(OWNER, ui.generation.get());
        ready(&rx, mode);
        let (reply, joined) = oneshot::channel();
        assert!(desktop.send(Command::JoinExistingRoom {
            peer: room.clone(),
            nick: nick.into(),
            password: None,
            reply,
        }));
        assert_eq!(joined.blocking_recv().unwrap().unwrap().jid, room);
        ui.session.replace(Some(desktop));
        ui.online.set(true);
        // Request sync after real self-presence. Join history alone
        // must never satisfy the test, even if the server sends delayed rows.
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut pages = 0;
        let mut ids = HashSet::new();
        let mut handled = HashSet::new();
        let mut decrypted = HashSet::new();
        // The network can finish a page before the crypto worker catches up.
        while pages == 0
            || ui.history_pending.borrow().contains(&room)
            || (mode.encrypted() && handled != ids)
        {
            let (generation, owner, event) = next(&rx, deadline);
            match &event {
                BackendEvent::ArchiveEntry { peer, alias, .. } if peer == &room => {
                    assert!(alias.starts_with("room-archive:"));
                    assert!(ids.insert(alias.clone()), "repeated room ID: {alias}");
                }
                BackendEvent::History { peer, error, .. } if peer == &room => {
                    assert!(!error, "room MAM page failed");
                    pages += 1;
                }
                BackendEvent::LegacyEncryptedMessage {
                    peer,
                    message,
                    historical,
                    ..
                }
                | BackendEvent::PqEncrypted {
                    peer,
                    message,
                    historical,
                    ..
                } if peer == &room => {
                    assert!(*historical);
                    assert_eq!(
                        matches!(&event, BackendEvent::PqEncrypted { .. }),
                        mode == Mode::Pq
                    );
                    assert_eq!(message.mode(), mode);
                    assert_eq!(message.fingerprint, fingerprint);
                    let alias = message
                        .aliases
                        .iter()
                        .find(|a| a.starts_with("room-archive:"))
                        .expect("decryption did not come from room MAM");
                    assert!(ids.contains(alias) && handled.insert(alias.clone()));
                    assert!(decrypted.insert(message.text.clone()));
                }
                BackendEvent::CryptoAliases { peer, aliases, .. } if peer == &room => {
                    let alias = aliases
                        .iter()
                        .find(|a| a.starts_with("room-archive:"))
                        .expect("missing replay archive ID");
                    assert!(ids.contains(alias) && handled.insert(alias.clone()));
                }
                BackendEvent::Message { peer, message, .. }
                    if peer == &room && mode.encrypted() =>
                {
                    panic!("expected {mode:?} decryption, got: {}", message.text);
                }
                _ => {}
            }
            let joined = matches!(&event, BackendEvent::RoomPresence(p) if p.jid == room && p.joined);
            ui.backend_event(generation, &owner, event);
            if joined && pages == 0 {
                ui.sync_history();
            }
        }
        if mode.encrypted() {
            assert_eq!(
                decrypted,
                expected_new.map(|n| format!("room backlog {n}")).collect()
            );
            flush_crypto(&ui, &rx, mode, deadline);
        }
        disconnect(ui.session.take().unwrap(), rx);
        ui.backend_event(
            ui.generation.get(),
            OWNER,
            BackendEvent::Status {
                online: false,
                error: false,
                text: "Disconnected".into(),
            },
        );
        (pages, ids)
    };
    let snapshot = |count: usize| {
        let rows = ui.store.history(OWNER, &room, None, 200);
        assert_eq!(rows.len(), count);
        assert_eq!(ui.state.borrow().current().unread as usize, count - 1);
        assert_eq!(ui.store.unread_count(OWNER, &room) as usize, count - 1);
        let mut saved = HashMap::new();
        for message in rows {
            assert!(!message.own && !message.unavailable);
            assert_eq!(message.mode(), mode);
            assert_eq!(message.fingerprint, fingerprint);
            assert_eq!(message.unread, message.text != "room backlog 0");
            let alias = message
                .aliases
                .iter()
                .find(|a| a.starts_with("room-archive:"))
                .expect("missing room archive ID");
            assert!(
                saved
                    .insert(alias.clone(), (message.id, message.text))
                    .is_none()
            );
        }
        let bodies: HashSet<_> = saved.values().map(|(_, text)| text.clone()).collect();
        assert_eq!(
            bodies,
            (0..count).map(|n| format!("room backlog {n}")).collect()
        );
        saved
    };

    let (pages, seed) = sync("Bob", 0..1);
    assert_eq!(pages, 1);
    assert_eq!(seed, snapshot(1).into_keys().collect());
    // Prosody can report whole-second timestamps. Missed rows must be
    // strictly newer than the seed checkpoint to count as unread.
    std::thread::sleep(Duration::from_secs(1));
    send(1..124);
    let (pages, recovered) = sync("Bob2", 1..124);
    assert!(pages >= 3, "only fetched {pages} room pages");
    let saved = snapshot(124);
    assert_eq!(recovered, saved.keys().cloned().collect());
    assert!(seed.is_subset(&recovered));

    let (pages, replay) = sync("Bob3", 0..0);
    assert_eq!(pages, 1, "reconnect must stop at the stored room ID");
    assert!(!replay.is_empty() && replay.is_subset(&recovered));
    assert_eq!(snapshot(124), saved);
}
