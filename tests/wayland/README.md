# Headless Wayland input

`input.c` is a test-only device/service for the private KWin virtual compositor.
It is compiled into the harness's throwaway directory, never linked into Monogram.
Window lookup only reports mapped (ready-for-painting) clients; coordinates use
client geometry, not the surface's shadow margins.

The two XML files are adapted from
[KDE plasma-wayland-protocols](https://invent.kde.org/plasma/plasma-wayland-protocols/-/tree/master/src/protocols):
`fake-input.xml` (v6) and `plasma-window-management.xml` (v23). Descriptions,
unused enums and unrelated activation-feedback interfaces were omitted; request
and event wire layouts are unchanged. Copyright notices and the upstream
LGPL-2.1-or-later license identifiers are retained in each file.
See the [LGPL 2.1 license text](https://www.gnu.org/licenses/old-licenses/lgpl-2.1.html).

Only the harness starts the service. It refuses to attach unless its control socket
is in the private runtime directory and the Wayland display has the harness prefix.
It never uses uinput, an X server, real input devices or the user's session bus.
