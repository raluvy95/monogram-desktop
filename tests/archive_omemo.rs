use super::*;
use crate::{
    crypto::bundle,
    history_window_ui::tests::DISK_STORE,
    transport::{Client, Event},
};
use tokio_xmpp::{minidom::Element, parsers::stanza::Stanza};

async fn stanza(client: &mut Client) -> Element {
    match tokio::time::timeout(Duration::from_secs(20), client.next()).await {
        Ok(Some(Event::Stanza(xml))) => xml.into(),
        Ok(Some(Event::Disconnected(error))) => panic!("wire receiver disconnected: {error:?}"),
        _ => panic!("expected a stanza on Bob's other resource"),
    }
}

#[test]
#[ignore = "requires isolated GTK, private keyring and fresh localhost Prosody with TLS and MAM"]
fn catches_up_omemo() {
    catches_up(Mode::Omemo2, bundle::NS, 64);
}

#[test]
#[ignore = "requires isolated GTK, private keyring and fresh localhost Prosody with TLS and MAM"]
fn catches_up_legacy() {
    catches_up(Mode::Legacy, legacy::NS, 64);
}

#[test]
#[ignore = "requires isolated GTK, private keyring and fresh localhost Prosody with TLS and MAM"]
fn catches_up_pq() {
    catches_up(Mode::Pq, pq::NS, 128);
}

fn catches_up(mode: Mode, namespace: &str, fingerprint_len: usize) {
    assert_eq!(
        std::env::var("MONOGRAM_KEYRING_FIXTURE").as_deref(),
        Ok("1")
    );
    let _ = tokio_xmpp::rustls::crypto::aws_lc_rs::default_provider().install_default();
    adw::init().unwrap();
    let app = adw::Application::builder()
        .application_id("com.negzero.ArchiveOmemo")
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gio::Cancellable>).unwrap();
    // The crypto worker looks up previously accepted ciphertext in history.sqlite3.
    DISK_STORE.set(true);
    let ui = Ui::new(&app, true);
    DISK_STORE.set(false);
    for (owner, peer) in [(OWNER, PEER), (PEER, OWNER)] {
        ui.store.save_account(&account(owner)).unwrap();
        ui.store.set_blind_trust(owner, peer, true).unwrap();
    }
    *ui.state.borrow_mut() = State::live(
        OWNER,
        vec![Chat {
            jid: PEER.into(),
            id: "alice".into(),
            ..Default::default()
        }],
    );

    // Publish Bob's bundle, then stop his worker. Only MAM may feed it ciphertext.
    let (bob, bob_rx) = connect(OWNER, 1);
    ready(&bob_rx, mode);
    disconnect(bob, bob_rx);
    let (sender, sender_rx) = connect(PEER, 1);
    let fingerprint = ready(&sender_rx, mode);

    // Drain live delivery without starting another worker on Bob's ratchet.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut mobile = Client::new(account(OWNER), "fixture-password".into());
    runtime.block_on(async {
        assert!(matches!(mobile.next().await, Some(Event::Online)));
        let presence: Element = "<presence xmlns='jabber:client'/>".parse().unwrap();
        mobile
            .send_stanza(Stanza::try_from(presence).unwrap())
            .await
            .unwrap();
        while !stanza(&mut mobile).await.is("presence", "jabber:client") {}
    });
    let mut send = |range: std::ops::Range<usize>| {
        let deadline = Instant::now() + Duration::from_secs(120);
        for n in range {
            let wire_id = new_id();
            let text = format!("encrypted backlog {n}");
            let mut message = Message {
                text: text.clone(),
                wire_id: wire_id.clone(),
                ..Default::default()
            };
            message.set_encryption(mode, String::new());
            assert!(sender.send(Command::Send {
                peer: OWNER.into(),
                message,
                quote: String::new(),
            }));
            loop {
                match next(&sender_rx, deadline).2 {
                    BackendEvent::Sent { id, .. } if id == wire_id => break,
                    BackendEvent::Failed { reason, .. } => panic!("send {n}: {reason}"),
                    BackendEvent::Uncertain { .. } => panic!("send {n} was uncertain"),
                    _ => {}
                }
            }
            loop {
                let xml = runtime.block_on(stanza(&mut mobile));
                if xml.attr("id") != Some(wire_id.as_str()) {
                    continue;
                }
                assert!(
                    xml.get_child("encrypted", namespace)
                        .and_then(|e| e.get_child("payload", namespace))
                        .is_some(),
                    "missing {namespace} payload for message {n}"
                );
                assert!(!String::from(&xml).contains(&text));
                break;
            }
        }
    };

    let sync = || {
        let (desktop, rx) = connect(OWNER, ui.generation.get());
        ready(&rx, mode);
        ui.session.replace(Some(desktop));
        ui.online.set(true);
        ui.load_history(true);
        let deadline = Instant::now() + Duration::from_secs(90);
        let (mut pages, mut decrypted, mut replayed) = (0, 0, 0);
        while ui.history_pending.borrow().contains(PEER) {
            let (generation, owner, event) = next(&rx, deadline);
            match &event {
                BackendEvent::History { error, .. } => {
                    assert!(!error);
                    pages += 1;
                }
                BackendEvent::EncryptedMessage {
                    historical,
                    message,
                    ..
                }
                | BackendEvent::LegacyEncryptedMessage {
                    historical,
                    message,
                    ..
                }
                | BackendEvent::PqEncrypted {
                    historical,
                    message,
                    ..
                } => {
                    assert!(*historical);
                    assert_eq!(message.mode(), mode);
                    assert!(message.aliases.iter().any(|a| a.starts_with("archive:")));
                    decrypted += 1;
                }
                BackendEvent::CryptoAliases { aliases, .. }
                    if aliases.iter().any(|a| a.starts_with("archive:")) =>
                {
                    replayed += 1;
                }
                BackendEvent::Message { message, .. } if message.unavailable => {
                    panic!("archive decryption failed: {}", message.text);
                }
                _ => {}
            }
            ui.backend_event(generation, &owner, event);
        }
        flush_crypto(&ui, &rx, mode, deadline);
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
        (pages, decrypted, replayed)
    };
    let check = |count: u32| {
        let rows = ui.store.history(OWNER, PEER, None, 200);
        assert_eq!(rows.len(), count as usize);
        let mut bodies = std::collections::HashSet::new();
        for row in rows {
            assert!(row.encrypted && !row.unavailable && !row.own);
            assert_eq!(row.mode(), mode);
            assert_eq!(row.fingerprint.len(), fingerprint_len);
            assert_eq!(row.fingerprint, fingerprint);
            assert_eq!(row.unread, row.text != "encrypted backlog 0");
            bodies.insert(row.text);
        }
        assert_eq!(
            bodies,
            (0..count)
                .map(|n| format!("encrypted backlog {n}"))
                .collect()
        );
        assert_eq!(ui.state.borrow().current().unread, count - 1);
        assert_eq!(ui.store.unread_count(OWNER, PEER), count - 1);
    };

    send(0..1);
    assert_eq!(sync(), (1, 1, 0));
    check(1);
    // Prosody may stamp archive entries with whole-second precision.
    std::thread::sleep(Duration::from_secs(1));
    send(1..124);
    let (pages, decrypted, replayed) = sync();
    assert!(pages >= 3, "only fetched {pages} pages");
    assert_eq!((decrypted, replayed), (123, 1));
    check(124);
    let (pages, decrypted, replayed) = sync();
    assert_eq!((pages, decrypted), (1, 0));
    assert!(replayed > 0, "expected the stored archive head on replay");
    check(124);
}
