# Background service, tray icon and client-server split

**Status: Milestone 1 in progress; Milestone 3 partial and unverified; milestones 2, 4 and 5 not implemented.** The GTK process still owns
the XMPP backend; closing the window ends its session and stops uploads. A StatusNotifierItem tray
MVP now registers when a host is present, with conversation/settings shortcuts, current-account
notification mute and connection status, Open/Quit actions, and runtime host detection;
native host acceptance is still unverified. `src/wire.rs` now provides a versioned in-process command/reply/event adapter with
handshake checks, and `Session::start_with_rooms` uses it. Its protocol tests and the non-native
transport test suite pass. This does **not** yet satisfy the full security boundary: an incoming
protected-room invitation still serializes its room password toward the client, which currently
stores it in the keyring. Password custody must move to the service before Milestone 1 can be
declared complete or the adapter can be exposed on a Unix socket. The GTK client now has the
default-on background preference, explicit Quit/Ctrl+Q, close-to-hide only with a registered tray
host, hide cleanup, and durable one-time notice code. If the host disappears while hidden, the
window is restored; without a host, closing quits normally. Real GTK notification acceptance
remains unverified. Secure Unix runtime directory, lock, peer authentication, and newline-delimited
frame helpers are now tested, including primary-instance/attach behavior, but no service process
consumes the socket yet.

Tray menu serialization and Open/Quit dispatch are checked over a private D-Bus session:

```sh
dbus-run-session -- cargo test --offline --bin monogram-desktop tray::tests -- --include-ignored
```

This covers the exported native menu contract, not visual acceptance on a desktop panel.
Unread dot, launcher badge, account mute, and read-state transitions have a private GTK/D-Bus test:

```sh
tools/headless-gtk-test.sh --bin monogram-desktop -- --ignored --exact ui::blade_todo_tests::unread_badges_follow_unmuted_dms_rooms_read_state_and_account_mute
```

## Requirements

### 1. Closing the window keeps Monogram running

- Closing the main window hides it. Accounts stay connected, messages keep arriving, notifications
  keep firing, uploads, downloads and OMEMO key work continue.
- Monogram only stops when the user chooses **Quit** from the application menu or the tray menu
  (also Ctrl+Q). The window's close button, Escape and the window manager never quit it.
- Logging out of the desktop session, a system shutdown and `SIGTERM` still end it cleanly.
- A preference, **Keep running in the background when closed** (Preferences → General), is on by
  default. Turning it off restores today's behaviour: closing the window quits.
- Anything tied to the visible window is still cleaned up on hide: drafts are saved, open viewers and
  the voice recorder are closed, and decoded images and avatars are released, so a hidden window does
  not keep its memory.

### 2. One-time notice

- The first time the window is closed with background mode on, show a notification and an in-app
  toast: *"Monogram is still running in the background. To quit it, choose Quit from the tray icon or
  the application menu."*
- It is shown **once per installation**, never again, including after updates, after re-login and for
  other accounts. The flag is stored in the local preferences store (`background-notice-shown`) and
  is written before the notice is shown, so a crash cannot make it repeat.
- It is not shown if the user turned the preference off first, nor when Monogram quits instead of
  hiding. Turning the preference off and on again does not reset it.
- Every later close hides the window silently.

### 3. Tray icon

- A StatusNotifierItem (`org.kde.StatusNotifierItem` on the session bus; GTK 4 has no tray API of its
  own). The current MVP publishes the icon while the application runs when a host is available.
- Left click toggles the window. The menu provides **Open Monogram**, **New Conversation…**,
  read-only current-account connection status, a **Mute Notifications (Current Account)** checkbox,
  **Preferences…**, and **Quit**, grouped with separators. Mute uses the same durable account
  preference as Preferences; it does not change individual chats' notification rules.
  New Conversation and Mute are disabled when no account is selected. Native tray hosts receive
  layout updates when connection/account/notification state changes; the fallback menu uses the
  same entries and action handlers.
- The icon uses a compact filled speech bubble that follows symbolic-icon foreground color and adds
  a red dot at the top-right for unread messages in the current account. The same count drives the
  taskbar/launcher application's numeric badge through `com.canonical.Unity.LauncherEntry`, using
  the canonical URI-hashed signal path and installed desktop-entry ID. Plasma and compatible docks
  support this protocol; stock GNOME does not render launcher badges without optional integration.
  The app icon asset itself is not replaced.
- Per-chat mute and account-level notification mute suppress notification delivery, not unread
  indicators. Muted chats show a theme-provided muted-audio glyph next to the conversation name.
  Saved Messages and a manual "mark unread" without unread messages do not contribute. Unread
  archived chats still count.
  Counts come from the existing chat read state, not the current sidebar filter or message window.
  Read/mute/account changes update the indicators within one second. Zero, logout, and normal
  shutdown clear the launcher badge. Launcher-host restarts re-publish the current count.
- **Still planned:** a disconnected icon state. The current item has an accessible name and tooltip;
  its tooltip includes the eligible unread count. Neither the dot nor the launcher badge blinks.
- Where no tray host exists (stock GNOME without an AppIndicator extension), the background mode
  still works, the one-time notice names the application menu as the way to quit, and Monogram does
  not hide a window it cannot bring back: with no tray host **and** no way to reopen it from the
  shell, closing quits instead.
- Tray availability is determined at runtime from a usable StatusNotifierItem host, not inferred
  from the desktop name alone. Do not require users to install a shell extension or change their
  desktop configuration to avoid being stranded with a hidden window.
- Keep a tested desktop-environment / window-manager support matrix in this document. It must
  distinguish environments with a tray host by default from those that need optional user-installed
  integration, and state the actual fallback behavior for each. In particular, stock GNOME without
  an AppIndicator host is a no-tray case; the application menu and normal close behavior remain
  available without an extension.

### 4. Client-server architecture

Monogram is split into a long-lived **service** and one or more **clients**.

- **Service** (`monogram-service`, no GTK): owns everything that must outlive a window: the XMPP
  connections, Legacy/OMEMO2/PQ sessions and key material, the local store, the send queue and
  retries, MAM/archive sync, uploads and downloads, notifications, the tray icon and device sync.
- **Client** (the GTK app): presents state and sends commands. It holds no keys and no connection.
  It can be closed, crash or restart without affecting delivery.
- **Transport:** a Unix socket in `$XDG_RUNTIME_DIR` (mode 0600, directory 0700), authenticated with
  `SO_PEERCRED` so only the same user connects. The protocol is the existing `Command` and
  `BackendEvent` in `src/protocol.rs`, serialised and versioned; the client never gets raw keys,
  passwords or other accounts' data.
- **Lifecycle:** the first client starts the service (D-Bus activation or a user systemd unit, with a
  lock file so exactly one runs per user and profile). A client that finds a service attaches and
  asks it to show the window. Opening Monogram while it runs in the background raises the existing
  window instead of starting a second copy.
- **Reconnect and versions:** a client that loses the service shows a clear disconnected state and
  retries. A client and service with incompatible protocol versions refuse to talk and say which one
  to restart; an update restarts the service only when no send, upload or key operation is in flight.
- **Sandbox:** Flatpak and AppImage need the service to survive the window. Flatpak requests the
  Background portal (`org.freedesktop.portal.Background`) and uses the portal's autostart and
  notification APIs; the tray needs the SNI bus name in the sandbox permissions. The existing
  confined helpers (`SANDBOXED_HELPERS.md`) stay confined.
- **Security:** background running must not weaken anything. Locking, trust decisions and consent
  prompts stay in the client (they need a user) and the service waits, never decides on their behalf;
  unlocking a password-protected profile is only possible from a client; no message content leaves the
  service for a notification unless the user enabled previews.

## Migration plan

Deliver these milestones in order. Each milestone must leave the application usable and have
focused automated coverage before the next begins.

1. **Stabilise the client-service boundary in-process.**
   - Define a serialisable, versioned protocol from `Command` and `BackendEvent`.
   - Route the existing backend through the protocol over an in-process channel without changing
     user-visible behavior.
   - Add round-trip, version-rejection and sensitive-data-boundary tests; keep existing backend
     tests running against this adapter.
2. **Extract and launch the service.**
   - Move long-lived backend ownership into `monogram-service`; keep GTK and window-only state in
     the client.
   - Add the authenticated per-user Unix socket, single-instance lock, startup/attach behavior,
     disconnect handling and client retry.
   - Verify that a second launch attaches to the running instance, another user is rejected, and
     client loss does not stop queued work. Preserve the in-process adapter where useful for tests.
3. **Implement background window lifecycle.**
   - Add the default-on background preference and explicit Quit action / `Ctrl+Q`.
   - Hide only when background mode is enabled and there is a supported way to reopen the app;
     otherwise preserve quit-on-close.
   - Clean up window-bound resources on hide and add the installation-wide one-time notice.
   - Verify close, reopen, preference toggling, repeated closes, second-account behavior and service
     continuity.
4. **Add the StatusNotifierItem.** (MVP implemented; native host integration still needs acceptance.)
   - Register the SNI while the service is running, wire its actions to client show/hide, notification
     mute and service quit, and publish connection/unread state with accessible metadata.
   - Detect a registered, usable host at runtime and enforce the no-stranded-window close behavior;
     do not use a desktop-name allowlist as a substitute for host detection.
   - Maintain and test a support matrix across representative DE/WM combinations, including KDE
     Plasma, XFCE, Cinnamon, and stock GNOME without extensions. Record whether each has a host by
     default, whether optional integration is needed, and the behavior when it is absent.
   - Verify tray actions and state updates with a test host, plus no-host fallback and reopen paths
     on each supported environment. The feature must remain usable on environments without a host.
5. **Add distribution background integration.**
   - Add autostart/service activation and the Flatpak Background portal flow, including required
     notification and SNI permissions; verify AppImage behavior as well.
   - Confirm logout, shutdown, `SIGTERM` and update handling stop or restart the service safely,
     without interrupting in-flight sends, uploads or key operations.

Update this document's status and the `FEATURE_PARITY.md` row as each milestone is verified. Do not
mark a milestone complete from fixtures alone; record any host or distribution acceptance still
outstanding.

## Verification (to add as it ships)

- Closing hides the window and the service keeps receiving; Quit from both menus stops it.
- The notice appears exactly once across repeated closes, restarts and a second account.
- No tray host: closing quits, as described above.
- Killing the client leaves queued messages sending; killing the service shows a disconnected client
  that recovers.
- A second launch raises the first window; a different user cannot connect to the socket.
- Memory after hiding a window with many images open drops back.
