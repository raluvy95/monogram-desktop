//! Disposable loopback-only transport checks; launched by xmpp_fixture.py.
#[path = "../src/account_deletion.rs"]
mod account_deletion;
#[path = "../src/adhoc.rs"]
mod adhoc;
#[path = "../src/adhoc_ui.rs"]
mod adhoc_ui;
#[path = "../src/action_store.rs"]
mod action_store;
#[path = "../src/attachment_ui.rs"]
mod attachment_ui;
#[path = "../src/audio_ui.rs"]
mod audio_ui;
#[path = "../src/avatar.rs"]
mod avatar;
#[path = "../src/avatar_ui.rs"]
mod avatar_ui;
#[path = "../src/blocking.rs"]
mod blocking;
#[path = "../src/blocking_ui.rs"]
mod blocking_ui;
#[path = "../src/clipboard_upload.rs"]
mod clipboard_upload;
#[path = "../src/link_cleaner.rs"]
mod link_cleaner;
#[path = "../src/drop_files.rs"]
mod drop_files;
#[path = "../src/chat_groups_ui.rs"]
mod chat_groups_ui;
#[path = "../src/chat_states.rs"]
mod chat_states;
#[path = "../src/composer_view.rs"]
mod composer_view;
#[path = "../src/chat_navigation.rs"]
mod chat_navigation;
#[path = "../src/contact_access.rs"]
mod contact_access;
#[path = "../src/contact_details.rs"]
mod contact_details;
#[path = "../src/contact_details_ui.rs"]
mod contact_details_ui;
#[path = "../src/context_menu.rs"]
mod context_menu;
#[path = "../src/contact_access_ui.rs"]
mod contact_access_ui;
#[path = "../src/composer_attachments_ui.rs"]
mod composer_attachments_ui;
#[path = "../src/credentials.rs"]
mod credentials;
#[path = "../src/defaults.rs"]
mod defaults;
#[path = "../src/keepassxc.rs"]
mod keepassxc;
#[path = "../src/keepassxc_ui.rs"]
mod keepassxc_ui;
#[path = "../src/crypto/mod.rs"]
mod crypto;
#[path = "../src/dialogs.rs"]
mod dialogs;
#[path = "../src/translation.rs"]
mod translation;
#[path = "../src/tray.rs"]
mod tray;
#[path = "../src/download_smoke.rs"]
mod download_smoke;
#[path = "../src/download_card.rs"]
mod download_card;
#[path = "../src/downloads.rs"]
mod downloads;
#[path = "../src/gcm_offset.rs"]
mod gcm_offset;
#[path = "../src/mp4_tail.rs"]
mod mp4_tail;
#[path = "../src/video_records.rs"]
mod video_records;
#[path = "../src/video_preview_run.rs"]
mod video_preview_run;
#[path = "../src/progressive_video_ui.rs"]
mod progressive_video_ui;
#[path = "../src/emoji_completion.rs"]
mod emoji_completion;
#[path = "../src/emoji_picker_ui.rs"]
mod emoji_picker_ui;
#[path = "../src/emoji_preferences.rs"]
mod emoji_preferences;
#[path = "../src/favorite_order_store.rs"]
mod favorite_order_store;
#[path = "../src/encryption_policy.rs"]
mod encryption_policy;
#[path = "../src/file_share.rs"]
mod file_share;
#[path = "../src/folder_actions.rs"]
mod folder_actions;
#[path = "../src/folder_tab_style.rs"]
mod folder_tab_style;
#[path = "../src/folders.rs"]
mod folders;
#[path = "../src/forwarding.rs"]
mod forwarding;
#[path = "../src/formatting.rs"]
mod formatting;
#[path = "../src/formatting_ui.rs"]
mod formatting_ui;
#[path = "../src/math_ui.rs"]
mod math_ui;
#[path = "../src/renderer_sandbox.rs"]
mod renderer_sandbox;
#[path = "../src/reply_preview_ui.rs"]
mod reply_preview_ui;
#[path = "../src/navigation_ui.rs"]
mod navigation_ui;
#[path = "../src/monero_settings_ui.rs"]
mod monero_settings_ui;
#[path = "../src/monero_settings.rs"]
mod monero_settings;
#[path = "../src/lan_sync.rs"]
mod lan_sync;
#[path = "../src/lan_sync_ui.rs"]
mod lan_sync_ui;
#[path = "../src/gif_progressive_ui.rs"]
mod gif_progressive_ui;
#[path = "../src/gif_providers.rs"]
mod gif_providers;
#[path = "../src/gif_star.rs"]
mod gif_star;
#[path = "../src/gif_stream.rs"]
mod gif_stream;
#[path = "../src/gifs.rs"]
mod gifs;
#[path = "../src/history_window.rs"]
mod history_window;
#[path = "../src/history_window_ui.rs"]
mod history_window_ui;
#[path = "../src/image_loader.rs"]
mod image_loader;
#[path = "../src/image_ui.rs"]
mod image_ui;
#[path = "../src/inline_emoji_ui.rs"]
mod inline_emoji_ui;
#[path = "../src/invitation_ui.rs"]
mod invitation_ui;
#[path = "../src/iq.rs"]
mod iq;
#[path = "../src/legacy_polls.rs"]
mod legacy_polls;
#[path = "../src/legacy_inline.rs"]
mod legacy_inline;
#[path = "../src/link_preview_logic.rs"]
mod link_preview_logic;
#[path = "../src/link_preview_sources.rs"]
mod link_preview_sources;
#[path = "../src/link_preview_ui.rs"]
mod link_preview_ui;
#[path = "../src/link_metadata.rs"]
mod link_metadata;
#[path = "../src/link_previews.rs"]
mod link_previews;
#[path = "../src/platform_media.rs"]
mod platform_media;
#[path = "../src/preview_video.rs"]
mod preview_video;
#[path = "../src/live_actions.rs"]
mod live_actions;
#[path = "../src/lottie.rs"]
mod lottie;
#[path = "../src/markdown.rs"]
mod markdown;
#[path = "../src/focus_pause.rs"]
mod focus_pause;
#[path = "../src/media.rs"]
mod media;
#[path = "../src/media_caption.rs"]
mod media_caption;
#[path = "../src/media_cache_ui.rs"]
mod media_cache_ui;
#[path = "../src/media_library_ui.rs"]
mod media_library_ui;
#[path = "../src/media_store.rs"]
mod media_store;
#[path = "../src/motion_photo.rs"]
mod motion_photo;
#[path = "../src/motion_photo_ui.rs"]
mod motion_photo_ui;
#[path = "../src/message_actions.rs"]
mod message_actions;
#[path = "../src/messages.rs"]
mod messages;
#[path = "../src/model.rs"]
mod model;
#[path = "../src/packs.rs"]
mod packs;
#[path = "../src/preview_cache.rs"]
mod preview_cache;
#[path = "../src/polls.rs"]
mod polls;
#[path = "../src/polls_ui.rs"]
mod polls_ui;
#[path = "../src/protocol.rs"]
mod protocol;
#[path = "../src/service_transport.rs"]
mod service_transport;
#[path = "../src/wire.rs"]
mod wire;
#[path = "../src/profiles.rs"]
mod profiles;
#[path = "../src/profile_ui.rs"]
mod profile_ui;
#[path = "../src/pq_security_ui.rs"]
mod pq_security_ui;
#[path = "../src/read_markers.rs"]
mod read_markers;
#[path = "../src/profile_avatar.rs"]
mod profile_avatar;
#[path = "../src/read_state.rs"]
mod read_state;
#[path = "../src/request_logic.rs"]
mod request_logic;
#[path = "../src/media_author_run.rs"]
mod media_author_run;
#[path = "../src/media_authoring.rs"]
mod media_authoring;
#[path = "../src/strip_audio.rs"]
mod strip_audio;
#[path = "../src/strip_image.rs"]
mod strip_image;
#[path = "../src/attachment_names.rs"]
mod attachment_names;
#[path = "../src/send_modes_ui.rs"]
mod send_modes_ui;
#[path = "../src/send_prep.rs"]
mod send_prep;
#[path = "../src/animated_emoji_ui.rs"]
mod animated_emoji_ui;
#[path = "../src/audio_bubble_ui.rs"]
mod audio_bubble_ui;
#[path = "../src/audio_check.rs"]
mod audio_check;
#[path = "../src/audio_player.rs"]
mod audio_player;
#[path = "../src/audio_preview_run.rs"]
mod audio_preview_run;
#[path = "../src/client_commands_ui.rs"]
mod client_commands_ui;
#[path = "../src/sed_edit.rs"]
mod sed_edit;
#[path = "../src/confined.rs"]
mod confined;
#[path = "../src/crop_area.rs"]
mod crop_area;
#[path = "../src/noto_emoji.rs"]
mod noto_emoji;
#[path = "../src/picture_editor.rs"]
mod picture_editor;
#[path = "../src/picture_editor_ui.rs"]
mod picture_editor_ui;
#[path = "../src/sysinfo.rs"]
mod sysinfo;
#[path = "../src/message_failures.rs"]
mod message_failures;
#[path = "../src/text_safety.rs"]
mod text_safety;
#[path = "../src/typing_ui.rs"]
mod typing_ui;
#[path = "../src/toast_routing.rs"]
mod toast_routing;
#[path = "../src/room_members_ui.rs"]
mod room_members_ui;
#[path = "../src/room_ui.rs"]
mod room_ui;
#[path = "../src/rooms/mod.rs"]
mod rooms;
#[path = "../src/send_policy_ui.rs"]
mod send_policy_ui;
#[path = "../src/selection_actions.rs"]
mod selection_actions;
#[path = "../src/link_rules.rs"]
mod link_rules;
#[path = "../src/scheduled.rs"]
mod scheduled;
#[path = "../src/send_queue.rs"]
mod send_queue;
#[path = "../src/send_animation.rs"]
mod send_animation;
#[path = "../src/message_gestures.rs"]
mod message_gestures;
#[path = "../src/pack_editor.rs"]
mod pack_editor;
#[path = "../src/pack_files.rs"]
mod pack_files;
#[path = "../src/picker_zoom.rs"]
mod picker_zoom;
#[path = "../src/smoke.rs"]
mod smoke;
#[path = "../src/spoilers.rs"]
mod spoilers;
#[path = "../src/stories.rs"]
mod stories;
#[path = "../src/stories_ui.rs"]
mod stories_ui;
#[path = "../src/storage.rs"]
mod storage;
#[path = "../src/transport.rs"]
mod transport;
#[path = "../src/ui.rs"]
mod ui;
#[path = "../src/upload_smoke.rs"]
mod upload_smoke;
#[path = "../src/upload_ui.rs"]
mod upload_ui;
#[path = "../src/uploads.rs"]
mod uploads;
#[path = "../src/video_ui.rs"]
mod video_ui;
#[path = "../src/wallet.rs"]
mod wallet;
#[path = "../src/camera/mod.rs"]
mod camera;
#[path = "../src/camera_ui.rs"]
mod camera_ui;
#[path = "../src/components.rs"]
mod components;
#[path = "../src/contact_status.rs"]
mod contact_status;
#[path = "../src/hat_color.rs"]
mod hat_color;
#[path = "../src/last_activity.rs"]
mod last_activity;
#[path = "../src/last_activity_ui.rs"]
mod last_activity_ui;
#[path = "../src/presence_privacy.rs"]
mod presence_privacy;
#[path = "../src/slow_notice.rs"]
mod slow_notice;
#[path = "../src/voice/mod.rs"]
mod voice;
#[path = "../src/voice_ui.rs"]
mod voice_ui;
#[path = "../src/widgets.rs"]
mod widgets;
#[path = "native_input.rs"]
mod native_input;
thread_local! {static SMOKE_TICK: std::cell::Cell<std::time::Instant> = std::cell::Cell::new(std::time::Instant::now()); static SMOKE_MAX_GAP: std::cell::Cell<u128> = const{std::cell::Cell::new(0)}; static SMOKE_STAGE: std::cell::Cell<usize> = const{std::cell::Cell::new(0)}; static SMOKE_MAX_STAGE: std::cell::Cell<usize> = const{std::cell::Cell::new(0)};}
use model::*;
use protocol::*;
use std::{
    sync::mpsc::{self, Receiver},
    time::{Duration, Instant},
};

fn start(user: &str, password: &str) -> (Session, Receiver<Envelope>) {
    let (tx, rx) = mpsc::channel();
    let config = Account {
        jid: format!(
            "{user}@{}",
            std::env::var("MONOGRAM_IT_DOMAIN").unwrap_or_else(|_| "localhost".into())
        ),
        host: "127.0.0.1".into(),
        port: std::env::var("MONOGRAM_IT_PORT").unwrap().parse().unwrap(),
        direct_tls: false,
    };
    (Session::start(config, password.into(), 7, tx), rx)
}
fn wait(rx: &Receiver<Envelope>, predicate: impl Fn(&BackendEvent) -> bool) -> BackendEvent {
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let (_, _, event) = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("XMPP event deadline");
        if let BackendEvent::Status { text, error, .. } = &event {
            eprintln!("transport status: {text} (error={error})");
        }
        if predicate(&event) {
            return event;
        }
    }
}
fn online(e: &BackendEvent) -> bool {
    matches!(e, BackendEvent::Status { online: true, .. })
}
fn rejected(e: &BackendEvent) -> bool {
    matches!(
        e,
        BackendEvent::Status {
            error: true,
            online: false,
            ..
        }
    )
}
fn closed(rx: Receiver<Envelope>) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(e) => panic!("transport failed to stop: {e}"),
            Ok(_) => {}
        }
    }
}
#[test]
#[ignore = "requires isolated Prosody fixture"]
fn live_roundtrip() {
    let _ = tokio_xmpp::rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (alice, a) = start("alice", "fixture-password");
    let (bob, b) = start("bob", "fixture-password");
    let (other, c) = start("alice", "fixture-password");
    for rx in [&a, &b, &c] {
        wait(rx, online);
        wait(rx, |e| matches!(e, BackendEvent::Roster(_)));
    }
    std::thread::sleep(Duration::from_millis(300));
    let encrypted_id = new_id();
    alice.send(Command::Send {
        peer: "bob@localhost".into(),
        message: Message {
            text: "Must never leak as plaintext".into(),
            wire_id: encrypted_id.clone(),
            encrypted: true,
            ..Default::default()
        },
        quote: String::new(),
    });
    wait(
        &a,
        |event| matches!(event,BackendEvent::Failed{id,..} if id==&encrypted_id),
    );
    let message = Message {
        text: "Hello 🌿 from Rust".into(),
        wire_id: new_id(),
        ..Default::default()
    };
    assert!(alice.send(Command::Send {
        peer: "bob@localhost".into(),
        message: message.clone(),
        quote: String::new()
    }));
    let received = wait(&b, |e| {
        if let BackendEvent::Message { message: m, .. } = e {
            assert_ne!(
                m.wire_id, encrypted_id,
                "Encrypted selection leaked through plaintext transport"
            );
        }
        matches!(e, BackendEvent::Message{message:m,..} if m.wire_id == message.wire_id)
    });
    if let BackendEvent::Message {
        message: m,
        receipt_to,
        ..
    } = received
    {
        assert_eq!(m.text, message.text);
        assert!(!m.own && !m.encrypted);
        assert!(m.aliases.contains(&format!("origin:{}", message.wire_id)));
        bob.send(Command::Receipt {
            peer: receipt_to.unwrap(),
            id: m.wire_id,
        });
    }
    wait(
        &a,
        |e| matches!(e,BackendEvent::Receipt{peer,id} if peer=="bob@localhost" && id==&message.wire_id),
    );
    wait(
        &c,
        |e| matches!(e,BackendEvent::Message{peer,message:m,..} if peer=="bob@localhost" && m.own && m.wire_id==message.wire_id),
    );
    let reply = Message {
        text: "A Unicode reply 🦊".into(),
        wire_id: new_id(),
        reply_id: message.wire_id.clone(),
        reply_to: "alice@localhost".into(),
        ..Default::default()
    };
    bob.send(Command::Send {
        peer: "alice@localhost".into(),
        message: reply.clone(),
        quote: message.text.clone(),
    });
    let received = wait(
        &a,
        |e| matches!(e,BackendEvent::Message{message:m,..}if m.wire_id==reply.wire_id),
    );
    if let BackendEvent::Message { message: m, .. } = received {
        assert_eq!(m.text, reply.text);
        assert_eq!(m.reply_id, message.wire_id);
    }
    bob.send(Command::Typing {
        peer: "alice@localhost".into(),
        composing: true,
    });
    wait(
        &a,
        |e| matches!(e,BackendEvent::Typing{peer,composing:true,..} if peer=="bob@localhost"),
    );
    alice.send(Command::History {
        peer: "bob@localhost".into(),
        before: String::new(),
    });
    let mut archived = std::collections::HashSet::new();
    loop {
        let e = wait(&a, |e| {
            matches!(
                e,
                BackendEvent::Message {
                    historical: true,
                    ..
                } | BackendEvent::History { .. }
            )
        });
        match e {
            BackendEvent::Message { message: m, .. } => {
                assert!(m.aliases.iter().any(|s| s.starts_with("archive:")));
                archived.insert(m.wire_id);
            }
            BackendEvent::History { error, .. } => {
                assert!(!error);
                break;
            }
            _ => unreachable!(),
        }
    }
    assert!(archived.contains(&message.wire_id) && archived.contains(&reply.wire_id));
    // The fixture drops only its proxy sockets; the client must reconnect itself.
    std::fs::write(std::env::var("MONOGRAM_IT_RECONNECT").unwrap(), "drop").unwrap();
    wait(&a, |e| {
        matches!(e, BackendEvent::Status { online: false, .. })
    });
    wait(&a, online);
    drop(other);
    closed(c);
    let (wrong, w) = start("alice", "wrong-password");
    wait(&w, rejected);
    drop(wrong);
    closed(w);
    drop(alice);
    closed(a);
    drop(bob);
    closed(b);
    println!(
        "Rust XMPP verified TLS, roster, Unicode text/reply, receipt, carbon, typing, MAM, reconnect, bad-password rejection and cancellation passed"
    );
}
#[test]
#[ignore = "requires isolated TLS rejection fixture"]
fn tls_rejection() {
    let _ = tokio_xmpp::rustls::crypto::aws_lc_rs::default_provider().install_default();
    let (session, rx) = start("alice", "fixture-password");
    loop {
        match wait(&rx, |e| matches!(e, BackendEvent::Status { .. })) {
            BackendEvent::Status { online: true, .. } => {
                panic!("untrusted transport authenticated")
            }
            BackendEvent::Status { error: true, .. } => break,
            _ => {}
        }
    }
    drop(session);
    closed(rx);
}
