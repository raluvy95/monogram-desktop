// SPDX-License-Identifier: GPL-3.0-or-later
//! Playing a link preview's video in place.
//!
//! The card gets a "Play video" button only when its video is on the platform's own media
//! servers (`platform_media`). Pressing it resolves the address with this app's own checks, then
//! hands the final address to the player, which streams it: no copy on disk, and playback starts
//! at once. The player still refuses every network address it finds *inside* a media file.
use crate::{
    link_preview_sources::{Action, Rules},
    link_preview_ui::link_preview_card_with,
    link_previews::{Media, Permit, Preview, Thumbnail, safe_url},
    platform_media::{platform_media_host, resolve_stream_with_sources},
    ui::Ui,
    video_ui::Playback,
};
use adw::prelude::*;
use gtk::glib;
use reqwest::Url;
use std::rc::Rc;

const STAGE_WIDTH: i32 = 320;

/// The address to stream, if `media` is an MP4 or WebM on one of the platform's own servers.
fn streamable(media: &Media) -> Option<Url> {
    if !matches!(media.mime.as_str(), "video/mp4" | "video/webm") {
        return None;
    }
    let url = safe_url(&media.url).ok()?;
    platform_media_host(url.host_str()?).then_some(url)
}

/// An explicit Play action does not grant consent to a blocked or unapproved source.
fn source_allowed(rules: &Rules, url: &Url) -> bool {
    rules.action(url.as_str()) == Action::Allow
}

/// The preview card: its large picture opens in the picture viewer when clicked, and a play
/// button sits under it when its video can be streamed.
pub(crate) fn card(ui: &Rc<Ui>, preview: &Preview) -> gtk::Widget {
    let view: Rc<dyn Fn(&Thumbnail, gtk::Widget)> = {
        let (ui, title) = (Rc::downgrade(ui), preview.title.clone());
        Rc::new(move |thumbnail, source| {
            if let Some(ui) = ui.upgrade() {
                ui.view_picture(&title, thumbnail.path.clone(), Some(source));
            }
        })
    };
    let (owner, peer) = {
        let state = ui.state.borrow();
        (state.account.clone(), state.current().jid.clone())
    };
    let card = link_preview_card_with(preview, Some(view), Some(&owner));
    let Some((media, url)) = preview
        .media
        .as_ref()
        .and_then(|media| streamable(media).map(|url| (media, url)))
    else {
        return card.upcast();
    };
    if !source_allowed(&Rules::load(&ui.store, &owner), &url) {
        return card.upcast();
    }
    let column = gtk::Box::new(gtk::Orientation::Vertical, 4);
    column.append(&card);
    let label = adw::ButtonContent::builder()
        .icon_name("media-playback-start-symbolic")
        .label("Play video")
        .build();
    let play = gtk::Button::builder()
        .child(&label)
        .halign(gtk::Align::Start)
        .css_classes(["flat"])
        .tooltip_text("Streams the video from the platform's server")
        .build();
    let stage = gtk::Box::new(gtk::Orientation::Vertical, 4);
    stage.set_visible(false);
    // Media opens in another app, so the card must not offer to play it in place.
    play.set_visible(!crate::focus_pause::previews_off());
    let stage_ref = stage.downgrade();
    play.connect_map(move |button| {
        let playing = stage_ref.upgrade().is_some_and(|stage| stage.is_visible());
        button.set_visible(!playing && !crate::focus_pause::previews_off());
    });
    column.append(&play);
    column.append(&stage);
    let height = (f64::from(STAGE_WIDTH) * f64::from(media.height.max(1)) / f64::from(media.width.max(1)))
        .round()
        .clamp(120., 480.) as i32;
    let (stage, label) = (stage.downgrade(), label.downgrade());
    let weak = Rc::downgrade(ui);
    play.connect_clicked(move |button| {
        let Some(ui) = weak.upgrade().filter(|ui| {
            let state = ui.state.borrow();
            state.account == owner && state.current().jid == peer
        }) else {
            return;
        };
        let rules = Rules::load(&ui.store, &owner);
        if !source_allowed(&rules, &url) {
            button.set_visible(false);
            return;
        }
        let Some(permit) = ui.link_preview_media_permit() else { return };
        button.set_sensitive(false);
        if let Some(label) = label.upgrade() {
            label.set_label("Loading…");
        }
        let (button, stage, label, url) = (button.downgrade(), stage.clone(), label.clone(), url.clone());
        let (weak, owner, peer) = (weak.clone(), owner.clone(), peer.clone());
        glib::spawn_future_local(async move {
            let resolved = open(url.clone(), permit).await;
            let Some(ui) = weak.upgrade().filter(|ui| {
                let state = ui.state.borrow();
                state.account == owner && state.current().jid == peer
            }) else {
                return;
            };
            // The message may have scrolled away or been removed while the address was resolved.
            let (Some(button), Some(stage), Some(label)) = (button.upgrade(), stage.upgrade(), label.upgrade())
            else {
                return;
            };
            let rules = Rules::load(&ui.store, &owner);
            if !source_allowed(&rules, &url)
                || resolved.as_ref().is_some_and(|resolved| !source_allowed(&rules, resolved))
            {
                button.set_sensitive(true);
                button.set_visible(false);
                return;
            }
            let Some(player) = resolved.and_then(|resolved| Playback::streaming(resolved.as_str())) else {
                label.set_label("Video unavailable. Try again");
                button.set_sensitive(true);
                return;
            };
            let picture = gtk::Picture::new();
            picture.set_paintable(Some(&player.media));
            picture.set_content_fit(gtk::ContentFit::Contain);
            picture.set_size_request(STAGE_WIDTH, height);
            picture.set_alternative_text(Some("Link preview video"));
            stage.append(&picture);
            stage.append(&player.controls);
            // The stage owns the player: it stops when the row goes, and when it scrolls off.
            let keep = player.clone();
            stage.connect_unmap(move |_| keep.media.pause());
            button.set_visible(false);
            stage.set_visible(true);
            player.media.set_playing(true);
        });
    });
    column.upcast()
}

/// Resolves `url` under a revocable source permit; the caller rechecks rules before playback.
async fn open(url: Url, permit: Permit) -> Option<Url> {
    let (reply, receive) = tokio::sync::oneshot::channel();
    crate::link_preview_logic::executor().spawn(async move {
        let _ = reply.send(resolve_stream_with_sources(&url, &permit).await);
    });
    let resolved = receive.await.ok().flatten()?;
    // Clapper must be set up on a worker before the first player is made.
    if !gtk::gio::spawn_blocking(crate::video_ui::initialize).await.ok()? {
        return None;
    }
    Some(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(url: &str, mime: &str) -> Media {
        Media { url: url.into(), mime: mime.into(), width: 720, height: 850 }
    }

    #[test]
    fn playback_source_requires_allow_even_for_cached_platform_media() {
        use crate::link_preview_sources::{Action, Rules};
        let video = Url::parse("https://video.twimg.com/a.mp4").unwrap();
        let mut rules = Rules::default();
        assert!(source_allowed(&rules, &video));
        rules.set("video.twimg.com", Action::Block).unwrap();
        assert!(!source_allowed(&rules, &video));
        rules.set("video.twimg.com", Action::Ask).unwrap();
        assert!(!source_allowed(&rules, &video));
        let unknown = Url::parse("https://unknown.example/a.mp4").unwrap();
        assert!(!source_allowed(&Rules::default(), &unknown));
    }

    #[test]
    fn only_videos_on_the_platforms_own_servers_get_a_play_button() {
        let ok = "https://video.twimg.com/amplify_video/1/vid/a.mp4?tag=29";
        assert!(streamable(&media(ok, "video/mp4")).is_some());
        assert!(streamable(&media("https://video.twimg.com/a.webm", "video/webm")).is_some());
        for (url, mime) in [
            (ok, "text/html"),
            (ok, "application/vnd.apple.mpegurl"),
            ("https://example.com/a.mp4", "video/mp4"),
            ("https://video.twimg.com.evil.org/a.mp4", "video/mp4"),
            ("http://video.twimg.com/a.mp4", "video/mp4"),
            ("https://www.youtube.com/embed/abcdefghijk", "video/mp4"),
        ] {
            assert!(streamable(&media(url, mime)).is_none(), "{url} {mime}");
        }
    }

    /// The real thing: the app's own player streams an X video from the platform's server.
    /// Run it through `tools/headless-gtk-test.sh`.
    #[test]
    #[ignore = "needs network access, a display and the media plugins"]
    fn the_app_player_streams_an_x_video() {
        gtk::init().unwrap();
        let context = glib::MainContext::default();
        context.block_on(async {
            assert!(gtk::gio::spawn_blocking(crate::video_ui::initialize).await.unwrap(), "playback set up");
        });
        let url = Url::parse("https://video.twimg.com/amplify_video/2129503281559068673/vid/avc1/720x850/AqZu5gV2gu_TNxgg.mp4?tag=29").unwrap();
        let resolved = crate::link_preview_logic::executor()
            .block_on(crate::platform_media::resolve_stream(&url))
            .expect("the address resolves on X's own servers");
        let player = Playback::streaming(resolved.as_str()).expect("a player for the stream");
        player.media.set_muted(true);
        player.media.play();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while std::time::Instant::now() < end && !player.media.is_prepared() && player.media.error().is_none() {
            context.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(player.media.error().is_none(), "stream failed: {:?}", player.media.error());
        assert!(player.media.is_prepared(), "the stream became ready");
        assert!(player.media.duration() > 20_000_000, "about 27 seconds long, got {}", player.media.duration());
        // Let it actually play for a moment.
        let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < end {
            context.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(player.media.error().is_none(), "playback failed: {:?}", player.media.error());
        assert!(player.media.timestamp() > 0, "playback moved forward");
    }
}
