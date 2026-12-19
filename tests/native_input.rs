//! Shared real-input driver for ignored GTK acceptance tests.
pub struct InputCommand(std::process::Command);

pub fn command() -> InputCommand {
    let driver = std::env::var_os("MONOGRAM_NATIVE_INPUT")
        .expect("real input requires tools/headless-gtk-test.sh with HEADLESS_BACKEND=kwin");
    let mut command = std::process::Command::new("python3");
    command.arg(driver);
    InputCommand(command)
}

impl InputCommand {
    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.0.args(args);
        self
    }

    pub fn arg(&mut self, arg: impl AsRef<std::ffi::OsStr>) -> &mut Self {
        self.0.arg(arg);
        self
    }

    pub fn output(&mut self) -> std::io::Result<std::process::Output> {
        let mut child = self
            .0
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()?;
        while child.try_wait()?.is_none() {
            // Wayland configure/focus/clipboard handshakes need the client to keep dispatching.
            // Worker threads must never acquire GTK's main context.
            if gtk::is_initialized_main_thread() {
                let context = gtk::glib::MainContext::default();
                for _ in 0..100 {
                    if !context.pending() {
                        break;
                    }
                    context.iteration(false);
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        child.wait_with_output()
    }

    pub fn status(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.output().map(|out| out.status)
    }

    /// Only for a mapped-window input race that must not dispatch GTK before injection.
    pub fn status_blocking(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.0.status()
    }

    pub async fn status_async(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.output_async().await.map(|out| out.status)
    }

    pub async fn output_async(&mut self) -> std::io::Result<std::process::Output> {
        let mut child = self
            .0
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()?;
        while child.try_wait()?.is_none() {
            // Yield instead of nesting a main loop inside GLib's future executor.
            gtk::glib::timeout_future(std::time::Duration::from_millis(3)).await;
        }
        child.wait_with_output()
    }
}

pub fn capture(widget: &impl gtk::prelude::IsA<gtk::Widget>, path: impl AsRef<std::path::Path>) {
    use gtk::prelude::*;
    let widget = widget.as_ref();
    let snapshot = gtk::Snapshot::new();
    gtk::WidgetPaintable::new(Some(widget)).snapshot(
        &snapshot,
        widget.width() as f64,
        widget.height() as f64,
    );
    let node = snapshot
        .to_node()
        .expect("mapped widget has no render node");
    widget
        .native()
        .and_then(|native| native.renderer())
        .expect("mapped widget has no renderer")
        .render_texture(&node, None)
        .save_to_png(path)
        .unwrap();
}

/// Convert widget-local coordinates to the toplevel's client area, including native popups.
pub fn point(widget: &impl gtk::prelude::IsA<gtk::Widget>, x: f32, y: f32) -> (f32, f32) {
    use gtk::prelude::*;
    let widget = widget.as_ref();
    let native = widget.native().expect("input target is not native/mapped");
    let native_widget = native.clone().dynamic_cast::<gtk::Widget>().unwrap();
    let local = widget
        .compute_point(&native_widget, &gtk::graphene::Point::new(x, y))
        .unwrap();
    let (tx, ty) = native.surface_transform();
    let (mut x, mut y) = (local.x() + tx as f32, local.y() + ty as f32);
    let mut surface = native.surface().unwrap();
    while let Ok(popup) = surface.clone().dynamic_cast::<gtk::gdk::Popup>() {
        x += popup.position_x() as f32;
        y += popup.position_y() as f32;
        surface = popup.parent().unwrap();
    }
    let root = widget
        .root()
        .unwrap()
        .dynamic_cast::<gtk::Native>()
        .unwrap();
    assert_eq!(
        root.surface().as_ref(),
        Some(&surface),
        "target belongs to another toplevel"
    );
    let (tx, ty) = root.surface_transform();
    (x - tx as f32, y - ty as f32)
}

#[gtk::test]
#[ignore = "requires tools/headless-gtk-test.sh with KWin"]
fn wayland_input_reaches_real_widgets() {
    use gtk::prelude::*;
    use std::{
        cell::RefCell,
        rc::Rc,
        time::{Duration, Instant},
    };
    fn wait(mut ready: impl FnMut() -> bool) {
        let context = gtk::glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline {
            for _ in 0..100 {
                if !context.pending() {
                    break;
                }
                context.iteration(false);
            }
            if ready() {
                return;
            }
            std::thread::sleep(Duration::from_millis(3));
        }
        assert!(ready(), "native Wayland input did not settle");
    }
    fn run(args: &[&str]) -> String {
        let out = command().args(args).output().unwrap();
        assert!(out.status.success(), "input failed: {args:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }
    assert_eq!(
        gtk::gdk::Display::default().unwrap().type_().name(),
        "GdkWaylandDisplay"
    );
    assert!(std::env::var_os("DISPLAY").is_none());
    adw::init().unwrap();
    let window = adw::Window::builder()
        .title("Wayland input fixture")
        .default_width(600)
        .default_height(400)
        .build();
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let entry = gtk::Entry::new();
    // A small target catches accidental addition of the native surface's shadow offset.
    let button = gtk::Button::builder()
        .width_request(24)
        .height_request(24)
        .halign(gtk::Align::Start)
        .build();
    let area = gtk::DrawingArea::builder()
        .hexpand(true)
        .vexpand(true)
        .build();
    for widget in [
        entry.upcast_ref::<gtk::Widget>(),
        button.upcast_ref(),
        area.upcast_ref(),
    ] {
        layout.append(widget);
    }
    use adw::prelude::*;
    window.set_content(Some(&layout));
    let clicks = Rc::new(std::cell::Cell::new(0));
    let count = clicks.clone();
    button.connect_clicked(move |_| count.set(count.get() + 1));
    let drags = Rc::new(RefCell::new(Vec::new()));
    let result = drags.clone();
    let drag = gtk::GestureDrag::new();
    drag.connect_drag_end(move |_, x, y| result.borrow_mut().push((x, y)));
    area.add_controller(drag);
    let scrolls = Rc::new(std::cell::Cell::new(0));
    let result = scrolls.clone();
    let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    scroll.connect_scroll(move |_, _, _| {
        result.set(result.get() + 1);
        gtk::glib::Propagation::Stop
    });
    area.add_controller(scroll);
    window.present();
    wait(|| window.is_mapped() && area.width() > 0);
    let wid = run(&[
        "search",
        "--onlyvisible",
        "--pid",
        &std::process::id().to_string(),
        "--name",
        "^Wayland input fixture$",
    ]);
    assert!(!wid.is_empty());
    run(&["windowfocus", "--sync", &wid]);
    wait(|| window.is_active());
    assert!(entry.grab_focus());
    run(&["key", "a", "b", "shift+c"]);
    wait(|| entry.text() == "abC");
    run(&["key", "--clearmodifiers", "ctrl+a", "BackSpace"]);
    wait(|| entry.text().is_empty());
    gtk::glib::MainContext::default().block_on(async {
        entry.clipboard().set_text("Wayland clipboard");
        assert!(
            command()
                .args(["key", "ctrl+v"])
                .status_async()
                .await
                .unwrap()
                .success()
        );
        let deadline = Instant::now() + Duration::from_secs(8);
        while entry.text() != "Wayland clipboard" {
            assert!(
                Instant::now() < deadline,
                "native clipboard paste did not arrive"
            );
            gtk::glib::timeout_future(Duration::from_millis(5)).await;
        }
    });
    let center = |widget: &gtk::Widget| {
        let (x, y) = point(
            widget,
            widget.width() as f32 / 2.,
            widget.height() as f32 / 2.,
        );
        (x.round().to_string(), y.round().to_string())
    };
    let (x, y) = center(button.upcast_ref());
    run(&[
        "mousemove",
        "--sync",
        "--window",
        &wid,
        &x,
        &y,
        "click",
        "--repeat",
        "2",
        "--delay",
        "90",
        "1",
    ]);
    wait(|| clicks.get() == 2);
    let (x, y) = center(area.upcast_ref());
    run(&["mousemove", "--window", &wid, &x, &y, "mousedown", "1"]);
    run(&["mousemove_relative", "--sync", "40", "25"]);
    run(&["mouseup", "1"]);
    wait(|| !drags.borrow().is_empty());
    let (dx, dy) = drags.borrow()[0];
    assert!(
        (dx - 40.).abs() <= 1. && (dy - 25.).abs() <= 1.,
        "drag: {dx}, {dy}"
    );
    run(&["click", "5"]);
    wait(|| scrolls.get() > 0);
    let path = std::env::temp_dir().join(format!("wayland-input-{}.png", std::process::id()));
    capture(&window, &path);
    assert!(std::fs::metadata(&path).unwrap().len() > 100);
    std::fs::remove_file(path).unwrap();
    let popup = gtk::Popover::new();
    popup.set_parent(&button);
    let choice = gtk::Button::with_label("Popup choice");
    popup.set_child(Some(&choice));
    let chosen = Rc::new(std::cell::Cell::new(false));
    let result = chosen.clone();
    choice.connect_clicked(move |_| result.set(true));
    popup.popup();
    wait(|| choice.is_mapped() && choice.width() > 0);
    let (x, y) = point(
        &choice,
        choice.width() as f32 / 2.,
        choice.height() as f32 / 2.,
    );
    run(&[
        "mousemove",
        "--window",
        &wid,
        &x.round().to_string(),
        &y.round().to_string(),
        "click",
        "1",
    ]);
    wait(|| chosen.get());
    popup.popdown();
    popup.unparent();
    assert!(!command().arg("not-a-command").status().unwrap().success());
    window.close();
}
