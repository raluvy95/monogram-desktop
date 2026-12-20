# Testing

Run `tools/test-xmpp-archive.sh` to test archive recovery after reconnect.
To run one case, pass its name, for example `tools/test-xmpp-archive.sh room-pq`.

| Conversation | Plaintext | Classic OMEMO 2 | Legacy OMEMO | PQ OMEMO |
|---|---|---|---|---|
| Direct | `direct` | `omemo` | `legacy` | `pq` |
| Members-only room | `room` | Unsupported | `room-legacy` | `room-pq` |

Install Docker Compose, Python 3 and a [headless GTK display](#headless-display)
(Weston or KWin). Every case except `direct` also needs `gnome-keyring-daemon`
on `PATH` and D-Bus. Each gets a temporary keyring on a private session bus.

The runner builds `xmpp-test-prosody:latest` if missing. Each scenario
gets a fresh server on a random loopback port and trusts its temporary CA.
In the direct test, a second client receives 123 messages while desktop is
disconnected. The room server sends no history on join. Desktop must fetch
the missed messages using XMPP Message Archive Management (MAM). The encrypted
tests check that messages decrypt after reconnect and retain their unread
counts on replay. The runner removes each container
and network on exit.

Measured before/after results and rejected experiments are recorded in
[PERF.md](../PERF.md). The full Nix gate is `nix build .#checks.x86_64-linux.prototype`;
the ordinary package build does not enable `doCheck`. This gate runs unit tests,
the isolated keyring/history checks, native UI smoke, real Wayland input regression
and the local XMPP fixture.
Its private Weston display, HOME and runtime directory start in `preCheck`, before
Cargo runs its ordinary GTK test. Removing DISPLAY alone is not a headless test:
GTK can discover the user's Wayland socket through `XDG_RUNTIME_DIR`.
The check fixture also supplies Glycin loader configs, the shared MIME database
and a pinned timezone database. The DST subprocess uses the explicit timezone
file when `TZDIR` is supplied; descriptor tests use `/dev/null` rather than
assuming `/etc/hostname` exists in the build sandbox.

```
cargo test --bin monogram-desktop            # unit tests; no display needed
cargo build --bins                           # the sandboxed helpers are separate binaries
tools/headless-gtk-test.sh --bin monogram-desktop -- --ignored <test name>
```

Many tests are `#[ignore]`d because they need a display, GStreamer decoders, bubblewrap or the
built helpers. Run those through `tools/headless-gtk-test.sh`, one test (or one module) per
process, because GTK can only be owned by one thread per process.

## Headless display

`tools/headless-gtk-test.sh` starts KWin's `--virtual` compositor, a real Wayland compositor with
no output, inside a private D-Bus session. No window appears on a screen, and the tests do not
touch your session bus (so no portals, keyring or thumbnailers are started). The compositor
provides the frame clock and mapping that timeline rendering and animation depend on.
Everything the session prints goes to a log that is shown when it ends, so a leftover process the
private bus started cannot hold the caller's pipe open.

- `HEADLESS_BACKEND=broadway` uses GTK's in-memory Broadway display instead. It is fine for
  widget-only tests, but with no viewer it does not tick the frame clock, so tests that wait for
  timeline rows to render stall.
- `HEADLESS_BACKEND=weston` uses Weston's headless backend (pixman renderer, no GPU or X server).
  It is picked automatically when `kwin_wayland` is missing, and it is what `default.nix` starts
  before the ordinary Nix tests. Weston does not provide the KWin input protocols.
- Broadway is explicit-only: without a real headless compositor, the harness fails rather than
  silently running animation tests without a frame clock.
- Input acceptance uses `tests/native_input.rs` and `tools/native-input.py`. The command vocabulary
  (search, focus, clicks, key chords, drags and wheel events) is retained, but window IDs are Wayland
  UUIDs and the implementation uses **KWin's fake-input and Plasma window-management protocols**.
  No `xdotool`, Xvfb, Xorg, Xwayland, `/dev/uinput`, root or host input devices are needed.
  A persistent private input device preserves held buttons/modifiers between command processes.
- KWin input needs a C compiler, `pkg-config`, `wayland-scanner`, Wayland client development files,
  libxkbcommon development files (including its US keymap data), Python 3 and D-Bus. The protocol XML
  is checked in under `tests/wayland/`, so no download is needed at test time. KWin must advertise
  fake-input v4 and window-management v21 (including the ready-for-painting `mapped` event);
  older versions fail explicitly rather than injecting into an unpainted window.
- Synchronous test input dispatches GTK while waiting; tests inside GLib futures must use
  `status_async().await` / `output_async().await` instead, avoiding nested future executors.
  Pointer coordinates are relative to the window's client area, **without** adding surface shadows.
  Use `native_input::point` for widget coordinates: native popovers can be repositioned by the
  compositor, so `compute_bounds(window)` alone is not sufficient. `status_blocking` is reserved
  for the wheel/queued-scroll race that must inject input before dispatching GTK.
- Screenshot helpers snapshot GTK widgets directly, not the X11 root window. They capture the
  requested widget (pass a popover/dialog explicitly for that surface), not a whole desktop.
- The script stops and reaps only its own compositor/input service, including on startup failure,
  removes the temporary HOME/runtime, preserves the test exit status, and prints startup diagnostics.

Run the end-to-end input regression (also run by the Nix check):

```sh
HEADLESS_BACKEND=kwin tools/headless-gtk-test.sh --bin monogram-desktop -- \
  --ignored --exact native_input::wayland_input_reaches_real_widgets --nocapture
python3 tests/headless_harness.py  # startup failure, isolation, exit status and cleanup
```

`--command <program> [args...]` runs an already-built test binary or fixture without Cargo:

```sh
tools/headless-gtk-test.sh --command bash tests/keyring_fixture.sh \
  target/debug/deps/monogram_desktop-<hash> /usr/share/dbus-1/session.conf \
  picker_actions_native::double_click_defaults_and_preferences_apply_to_real_messages
```

Install `gnome-keyring-daemon` for Secret Service fixtures. The keyring fixture retains the
private compositor's absolute socket path when it creates a new runtime directory.
Set `MONOGRAM_INPUT_TRACE=1` for input/window-coordinate diagnostics.
