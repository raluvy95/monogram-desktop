/* Test-only KWin input device. Never installed or linked into the application.
 * The device lives across CLI invocations so press/move/release is a real drag.
 */
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <poll.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <unistd.h>
#include <wayland-client.h>
#include <xkbcommon/xkbcommon.h>
#include "fake-input.h"
#include "plasma-window-management.h"

static struct wl_display *display;
static struct org_kde_kwin_fake_input *input;
static struct org_kde_plasma_window_management *manager;
static struct xkb_keymap *keymap;
struct window {
    struct org_kde_plasma_window *proxy;
    char *uuid, *title;
    uint32_t pid, state;
    int x, y, live;
    struct window *next;
};
static struct window *windows;

static void die(const char *message) { perror(message); exit(1); }
static void sync_display(void) {
    if (wl_display_roundtrip(display) < 0) die("Wayland compositor disconnected");
}

static int window_event(const void *data, void *target, uint32_t opcode,
                        const struct wl_message *message, union wl_argument *args) {
    (void)target; (void)opcode;
    struct window *w = (struct window *)data;
    if (!strcmp(message->name, "title_changed")) {
        free(w->title);
        w->title = strdup(args[0].s);
        /* Keep the private line-oriented control protocol unambiguous. */
        for (char *p = w->title; *p; ++p) if (*p == '\n' || *p == '\t') *p = ' ';
    } else if (!strcmp(message->name, "state_changed")) w->state = args[0].u;
    else if (!strcmp(message->name, "unmapped")) w->live = 0;
    else if (!strcmp(message->name, "mapped")) w->live = 1;
    else if (!strcmp(message->name, "pid_changed")) w->pid = args[0].u;
    else if (!strcmp(message->name, "client_geometry")) { w->x = args[0].i; w->y = args[1].i; }
    return 0;
}

static int manager_event(const void *data, void *target, uint32_t opcode,
                         const struct wl_message *message, union wl_argument *args) {
    (void)data; (void)target; (void)opcode;
    if (!strcmp(message->name, "window_with_uuid")) {
        struct window *w = calloc(1, sizeof(*w));
        if (!w) die("calloc");
        w->uuid = strdup(args[1].s);
        w->title = strdup("");
        /* Announcement is not mapping: GTK may still be allocating its first frame. */
        w->proxy = org_kde_plasma_window_management_get_window_by_uuid(manager, w->uuid);
        wl_proxy_add_dispatcher((struct wl_proxy *)w->proxy, window_event, w, NULL);
        w->next = windows;
        windows = w;
    }
    return 0;
}

static void global(void *data, struct wl_registry *registry, uint32_t name,
                   const char *interface, uint32_t version) {
    (void)data;
    if (!strcmp(interface, "org_kde_kwin_fake_input") && version >= 4)
        input = wl_registry_bind(registry, name, &org_kde_kwin_fake_input_interface, 4);
    if (!strcmp(interface, "org_kde_plasma_window_management") && version >= 21) {
        manager = wl_registry_bind(registry, name, &org_kde_plasma_window_management_interface, 21);
        wl_proxy_add_dispatcher((struct wl_proxy *)manager, manager_event, NULL, NULL);
    }
}
static void removed(void *data, struct wl_registry *registry, uint32_t name) {
    (void)data; (void)registry; (void)name;
}
static const struct wl_registry_listener registry_listener = {global, removed};

static struct window *find(const char *uuid) {
    for (struct window *w = windows; w; w = w->next)
        if (w->live && !strcmp(w->uuid, uuid)) return w;
    return NULL;
}

static void request(FILE *stream, char *line) {
    char name[128], uuid[128], extra;
    double x, y;
    unsigned code, state;
    sync_display();
    /* A second round trip receives the initial state for newly announced windows. */
    sync_display();
    if (!strcmp(line, "list\n")) {
        fprintf(stream, "OK\n");
        for (struct window *w = windows; w; w = w->next)
            if (w->live)
                fprintf(stream, "%s\t%u\t%d\t%d\t%u\t%s\n",
                        w->uuid, w->pid, w->x, w->y, w->state, w->title);
        return;
    }
    if (sscanf(line, "focus %127s %c", uuid, &extra) == 1) {
        struct window *w = find(uuid);
        if (!w) { fprintf(stream, "ERROR window no longer exists\n"); return; }
        org_kde_plasma_window_set_state(w->proxy, 1, 1);
    } else if (sscanf(line, "move %lf %lf %c", &x, &y, &extra) == 2) {
        org_kde_kwin_fake_input_pointer_motion_absolute(input, wl_fixed_from_double(x), wl_fixed_from_double(y));
    } else if (sscanf(line, "relative %lf %lf %c", &x, &y, &extra) == 2) {
        org_kde_kwin_fake_input_pointer_motion(input, wl_fixed_from_double(x), wl_fixed_from_double(y));
    } else if (sscanf(line, "button %u %u %c", &code, &state, &extra) == 2 && state <= 1) {
        org_kde_kwin_fake_input_button(input, code, state);
    } else if (sscanf(line, "axis %u %lf %c", &code, &x, &extra) == 2 && code <= 1) {
        org_kde_kwin_fake_input_axis(input, code, wl_fixed_from_double(x));
    } else if (sscanf(line, "key %127s %u %c", name, &state, &extra) == 2 && state <= 1) {
        xkb_keysym_t symbol = xkb_keysym_from_name(name, XKB_KEYSYM_CASE_INSENSITIVE);
        xkb_keycode_t key = 0;
        for (xkb_keycode_t k = xkb_keymap_min_keycode(keymap); k <= xkb_keymap_max_keycode(keymap); ++k) {
            const xkb_keysym_t *symbols;
            int count = xkb_keymap_key_get_syms_by_level(keymap, k, 0, 0, &symbols);
            if (count == 1 && symbols[0] == symbol) { key = k; break; }
        }
        if (!key) { fprintf(stream, "ERROR unsupported key %s\n", name); return; }
        org_kde_kwin_fake_input_keyboard_key(input, key - 8, state);
    } else {
        fprintf(stream, "ERROR invalid input request\n");
        return;
    }
    sync_display();
    fprintf(stream, "OK\n");
}

int main(void) {
    const char *path = getenv("MONOGRAM_HEADLESS_INPUT_SOCKET");
    const char *runtime = getenv("XDG_RUNTIME_DIR");
    const char *wayland = getenv("WAYLAND_DISPLAY");
    if (!path || !runtime || !wayland || strncmp(wayland, "monogram-headless-", 18) ||
        strncmp(path, runtime, strlen(runtime)) || path[strlen(runtime)] != '/') {
        fputs("Refusing input outside the private headless compositor\n", stderr);
        return 1;
    }
    signal(SIGPIPE, SIG_IGN);
    struct xkb_context *context = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
    struct xkb_rule_names rules = {.layout = "us"};
    keymap = xkb_keymap_new_from_names(context, &rules, XKB_KEYMAP_COMPILE_NO_FLAGS);
    if (!keymap) die("US keymap");
    display = wl_display_connect(NULL);
    if (!display) die("Wayland connection");
    struct wl_registry *registry = wl_display_get_registry(display);
    wl_registry_add_listener(registry, &registry_listener, NULL);
    sync_display();
    if (!input || !manager) {
        fputs("KWin fake-input v4 and plasma-window-management v21 (mapped windows) are required\n", stderr);
        return 1;
    }
    org_kde_kwin_fake_input_authenticate(input, "Monogram GTK tests", "Private headless acceptance tests");
    sync_display();
    int server = socket(AF_UNIX, SOCK_STREAM, 0);
    if (server < 0) die("socket");
    struct sockaddr_un address = {.sun_family = AF_UNIX};
    if (strlen(path) >= sizeof(address.sun_path)) { fputs("Input socket path too long\n", stderr); return 1; }
    strcpy(address.sun_path, path);
    if (bind(server, (struct sockaddr *)&address, sizeof(address)) || listen(server, 8)) die("input socket");
    for (;;) {
        /* Dispatch unsolicited window events while no command is running. */
        sync_display();
        struct pollfd fds[] = {{server, POLLIN, 0}, {wl_display_get_fd(display), POLLIN, 0}};
        if (poll(fds, 2, -1) < 0) { if (errno == EINTR) continue; die("poll"); }
        if (fds[1].revents) {
            if (wl_display_dispatch(display) < 0) die("Wayland dispatch");
        }
        if (fds[0].revents & POLLIN) {
            int client = accept(server, NULL, NULL);
            if (client < 0) die("accept");
            struct timeval timeout = {.tv_sec = 5};
            setsockopt(client, SOL_SOCKET, SO_RCVTIMEO, &timeout, sizeof(timeout));
            FILE *reader = fdopen(dup(client), "r");
            FILE *stream = fdopen(client, "w");
            if (!reader || !stream) die("fdopen");
            char line[512];
            if (fgets(line, sizeof(line), reader)) {
                request(stream, line);
                fflush(stream);
            }
            fclose(reader);
            fclose(stream);
        }
    }
}
