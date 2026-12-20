//! Plays a GIF in its chat bubble while the file is still downloading.
//!
//! A GIF is stored frame after frame, so every frame whose bytes have arrived can be shown with
//! no extra request (`gif_stream`). Each time enough new frames are complete, the whole frames of
//! the growing `.part` plus a trailer byte are copied into an anonymous in-memory file and decoded
//! by the same sandboxed glycin decoder that decodes verified pictures; this process never parses
//! pixels. The decoded frames loop in the bubble until the download is authenticated, when the
//! usual verified animation takes over. A download that fails, or is cancelled, clears the preview.
//!
//! See `docs/superpowers/specs/2026-12-11-progressive-gif-design.md`.
use crate::{
    downloads::{Progressive, VerifiedFile},
    gif_stream::Scanner,
    ui::Ui,
    widgets::AspectImage,
};
use gtk::{gdk, gio, glib, prelude::*};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::{Seek, Write},
    os::unix::fs::FileExt,
    rc::Rc,
    time::{Duration, Instant},
};

/// Longest edge the preview frames are decoded at.
const EDGE: u32 = 480;
/// Frames kept for the loop. The rest are shown once the download is verified.
const MAX_FRAMES: u32 = 40;
/// The prefix is not read past this size.
const MAX_BYTES: u64 = 32 * 1024 * 1024;
/// Largest piece read from the `.part` per tick.
const READ: usize = 4 * 1024 * 1024;
/// New frames wait for this long at most before the loop is rebuilt.
const REBUILD: Duration = Duration::from_millis(1500);
const MIN_DELAY: Duration = Duration::from_millis(25);
const MAX_DELAY: Duration = Duration::from_secs(10);
const DEFAULT_DELAY: Duration = Duration::from_millis(100);

#[derive(Default)]
struct State {
    part: Option<File>,
    scanner: Scanner,
    /// Bytes from `scanner.end()` on.
    pending: Vec<u8>,
    read: u64,
    /// Frames in `loop_frames`'s source.
    decoded: u32,
    rebuilt: Option<Instant>,
    busy: bool,
    gave_up: bool,
    frames: Vec<(gdk::Texture, Duration)>,
    index: usize,
    running: bool,
}

/// One bubble's preview. Created per GIF attachment; `tick` runs from the bubble's loading poll.
#[derive(Default)]
pub struct GifPreview {
    state: Rc<RefCell<State>>,
    /// Bumped on every reset, so a late decode or an old loop does nothing.
    epoch: Rc<Cell<u64>>,
    shown: Rc<Cell<bool>>,
}

/// Whole frames `[0, end)` of `part` with a trailer, as an anonymous file for the decoder.
fn prefix_file(part: &File, end: u64) -> Result<VerifiedFile, &'static str> {
    let source = crate::lottie::memory_source(&[])?;
    let mut out = &source.0;
    let mut buffer = vec![0; 64 * 1024];
    let mut at = 0;
    while at < end {
        let want = buffer.len().min((end - at) as usize);
        part.read_exact_at(&mut buffer[..want], at)
            .map_err(|_| "GIF preview unavailable")?;
        out.write_all(&buffer[..want])
            .map_err(|_| "GIF preview unavailable")?;
        at += want as u64;
    }
    out.write_all(&[crate::gif_stream::TRAILER])
        .and_then(|_| out.rewind())
        .map_err(|_| "GIF preview unavailable")?;
    Ok(source)
}

fn decode(
    input: VerifiedFile,
    count: u32,
    cancel: &gio::Cancellable,
) -> Result<Vec<(gdk::Texture, Duration)>, &'static str> {
    let mut decoder = crate::image_loader::Decoder::open(input, cancel)?;
    if decoder.mime != "image/gif" {
        return Err("Unsupported image format");
    }
    let mut frames = Vec::new();
    for _ in 0..count {
        match decoder.frame(EDGE) {
            Ok(frame) => frames.push((
                frame.texture,
                frame.delay.unwrap_or(DEFAULT_DELAY).clamp(MIN_DELAY, MAX_DELAY),
            )),
            Err(_) if !frames.is_empty() => break,
            Err(reason) => return Err(reason),
        }
    }
    Ok(frames)
}

impl GifPreview {
    /// A frame of the preview is on screen.
    pub fn showing(&self) -> bool {
        self.shown.get()
    }
    fn reset(&self) {
        self.epoch.set(self.epoch.get() + 1);
        self.shown.set(false);
        self.state.replace(State::default());
    }
    /// The verified picture is about to replace the preview.
    pub fn stop(&self) {
        if self.shown.get() || self.state.borrow().part.is_some() {
            self.reset();
        }
    }
    /// Remove what the preview drew, after the download stopped without a file.
    pub fn clear(&self, picture: &AspectImage, button: &gtk::Button, controls: &gtk::Box) {
        let was = self.shown.get();
        self.reset();
        if was {
            picture.set_paintable(None);
            button.set_visible(false);
            button.set_can_target(true);
            button.set_focusable(true);
            controls.remove_css_class("progressive-preview");
        }
    }
    /// Follow the running download. `snapshot` is None when it stopped without a verified file.
    pub fn tick(
        &self,
        ui: &Rc<Ui>,
        snapshot: Option<Progressive>,
        picture: &AspectImage,
        button: &gtk::Button,
        controls: &gtk::Box,
    ) {
        let Some(snapshot) = snapshot else {
            self.clear(picture, button, controls);
            return;
        };
        let mut state = self.state.borrow_mut();
        if state.gave_up || state.busy {
            return;
        }
        if state.part.is_none() {
            let Ok(part) = File::open(&snapshot.part) else { return };
            state.part = Some(part);
        }
        let available = snapshot
            .ranges
            .first()
            .filter(|(start, _)| *start == 0)
            .map_or(0, |(_, end)| *end)
            .min(MAX_BYTES);
        if available > state.read && !state.scanner.finished() {
            let want = ((available - state.read) as usize).min(READ);
            let mut chunk = vec![0; want];
            let at = state.read;
            if state.part.as_ref().unwrap().read_exact_at(&mut chunk, at).is_err() {
                return;
            }
            state.read += want as u64;
            state.pending.extend_from_slice(&chunk);
            let State { scanner, pending, .. } = &mut *state;
            if scanner.advance(pending).is_err() {
                state.gave_up = true;
                return;
            }
        }
        let frames = state.scanner.frames().min(MAX_FRAMES);
        let growth = (state.decoded / 2).max(1);
        let due = frames >= state.decoded + growth
            || frames > state.decoded && state.rebuilt.is_none_or(|at| at.elapsed() >= REBUILD);
        if frames == 0 || !due {
            return;
        }
        let Some(part) = state.part.as_ref().and_then(|part| part.try_clone().ok()) else { return };
        let end = state.scanner.end();
        state.busy = true;
        let epoch = self.epoch.get();
        let cancel = gio::Cancellable::new();
        let work = gio::spawn_blocking(move || {
            decode(prefix_file(&part, end)?, frames, &cancel)
        });
        drop(state);
        let (weak, preview, picture, button, controls) = (
            Rc::downgrade(ui),
            (self.state.clone(), self.epoch.clone(), self.shown.clone()),
            picture.downgrade(),
            button.downgrade(),
            controls.downgrade(),
        );
        glib::spawn_future_local(async move {
            let result = work.await.unwrap_or(Err("GIF preview unavailable"));
            let (state, current, shown) = preview;
            if current.get() != epoch {
                return;
            }
            let mut inner = state.borrow_mut();
            inner.busy = false;
            inner.rebuilt = Some(Instant::now());
            let frames = match result {
                Ok(frames) if !frames.is_empty() => frames,
                _ => {
                    inner.gave_up = true;
                    return;
                }
            };
            inner.decoded = frames.len() as u32;
            let first = inner.frames.is_empty();
            inner.frames = frames;
            inner.index %= inner.frames.len();
            let start = !inner.running;
            inner.running = true;
            drop(inner);
            let (Some(ui), Some(picture), Some(button), Some(controls)) =
                (weak.upgrade(), picture.upgrade(), button.upgrade(), controls.upgrade())
            else {
                return;
            };
            if first {
                let texture = state.borrow().frames[0].0.clone();
                crate::widgets::set_media_ratio(&controls, &texture);
                picture.set_paintable(Some(texture.upcast()));
                button.set_visible(true);
                // Not insensitive: GTK would dim the picture over the placeholder.
                button.set_can_target(false);
                button.set_focusable(false);
                controls.add_css_class("progressive-preview");
                shown.set(true);
            }
            if start {
                step(ui, state, current, epoch, picture.downgrade());
            }
        });
    }
}

/// Draw the current frame, then wait for its delay.
fn step(
    ui: Rc<Ui>,
    state: Rc<RefCell<State>>,
    current: Rc<Cell<u64>>,
    epoch: u64,
    picture: glib::WeakRef<AspectImage>,
) {
    let delay = {
        let Some(picture) = picture.upgrade().filter(|_| current.get() == epoch) else {
            return;
        };
        if !picture.is_mapped() || !ui.in_chat_viewport(&picture) || (picture.paintable().is_some() && crate::focus_pause::frozen()) {
            Duration::from_millis(250)
        } else {
            let mut inner = state.borrow_mut();
            if inner.frames.is_empty() {
                return;
            }
            let (texture, delay) = inner.frames[inner.index].clone();
            inner.index = (inner.index + 1) % inner.frames.len();
            drop(inner);
            picture.set_paintable(Some(texture.upcast()));
            delay
        }
    };
    let weak = Rc::downgrade(&ui);
    drop(ui);
    glib::timeout_add_local_once(delay, move || {
        if let Some(ui) = weak.upgrade() {
            step(ui, state, current, epoch, picture);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a native display, bubblewrap and glycin loaders"]
    fn a_cut_off_gif_decodes_its_whole_frames() {
        gtk::init().unwrap();
        let bytes = std::fs::read(crate::widgets::asset("preview-0.gif")).unwrap();
        let full = {
            let mut scanner = Scanner::default();
            scanner.advance(&mut bytes.clone()).unwrap();
            scanner.frames()
        };
        assert!(full > 3, "the fixture has several frames");
        let cut = bytes.len() * 2 / 3;
        let mut scanner = Scanner::default();
        scanner.advance(&mut bytes[..cut].to_vec()).unwrap();
        let (frames, end) = (scanner.frames(), scanner.end());
        assert!(frames >= 1 && frames < full && end <= cut as u64);
        let dir = std::env::temp_dir().join(format!("gif-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("a.part");
        std::fs::File::create(&part).unwrap().write_all(&bytes[..cut]).unwrap();
        let part = File::open(&part).unwrap();
        let decoded = decode(prefix_file(&part, end).unwrap(), frames, &gio::Cancellable::new());
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(decoded.unwrap().len() as u32, frames);
    }
}
