use adw::prelude::*;
use gtk::{gio, glib};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
    time::Duration,
};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const WATCHER_INTERFACE: &str = "org.kde.StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
const MENU_PATH: &str = "/Menu";
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
const LAUNCHER_INTERFACE: &str = "com.canonical.Unity.LauncherEntry";
const DESKTOP_URI: &str = "application://com.negzero.MonogramDesktop.desktop";

const ITEM_XML: &str = r#"
<node>
  <interface name="org.kde.StatusNotifierItem">
    <method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
    <method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
    <method name="ContextMenu"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
    <method name="Scroll"><arg type="i" direction="in"/><arg type="s" direction="in"/></method>
    <property name="Category" type="s" access="read"/>
    <property name="Id" type="s" access="read"/>
    <property name="Title" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="WindowId" type="u" access="read"/>
    <property name="IconThemePath" type="s" access="read"/>
    <property name="IconName" type="s" access="read"/>
    <property name="IconPixmap" type="a(iiay)" access="read"/>
    <property name="OverlayIconName" type="s" access="read"/>
    <property name="OverlayIconPixmap" type="a(iiay)" access="read"/>
    <property name="AttentionIconName" type="s" access="read"/>
    <property name="AttentionIconPixmap" type="a(iiay)" access="read"/>
    <property name="AttentionMovieName" type="s" access="read"/>
    <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
    <property name="ItemIsMenu" type="b" access="read"/>
    <property name="Menu" type="o" access="read"/>
    <signal name="NewTitle"/>
    <signal name="NewIcon"/>
    <signal name="NewAttentionIcon"/>
    <signal name="NewOverlayIcon"/>
    <signal name="NewToolTip"/>
    <signal name="NewStatus"><arg type="s"/></signal>
  </interface>
</node>
"#;

const MENU_XML: &str = r#"
<node>
  <interface name="com.canonical.dbusmenu">
    <method name="GetLayout">
      <arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/>
      <arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/>
    </method>
    <method name="GetGroupProperties">
      <arg type="ai" direction="in"/><arg type="as" direction="in"/>
      <arg type="a(ia{sv})" direction="out"/>
    </method>
    <method name="GetProperty">
      <arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/>
    </method>
    <method name="Event">
      <arg type="i" direction="in"/><arg type="s" direction="in"/>
      <arg type="v" direction="in"/><arg type="u" direction="in"/>
    </method>
    <method name="EventGroup">
      <arg type="a(isvu)" direction="in"/><arg type="ai" direction="out"/>
    </method>
    <method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="AboutToShowGroup">
      <arg type="ai" direction="in"/><arg type="ai" direction="out"/><arg type="ai" direction="out"/>
    </method>
    <property name="Version" type="u" access="read"/>
    <property name="TextDirection" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="IconThemePath" type="as" access="read"/>
    <signal name="ItemsPropertiesUpdated"><arg type="a(ia{sv})"/><arg type="a(ias)"/></signal>
    <signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal>
    <signal name="ItemActivationRequested"><arg type="i"/><arg type="u"/></signal>
  </interface>
</node>
"#;

pub(crate) fn should_hide_on_close(
    background_enabled: bool,
    tray_host_available: bool,
    quitting: bool,
) -> bool {
    background_enabled && tray_host_available && !quitting
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuAction {
    Open,
    Quit,
    NewConversation,
    MuteNotifications,
    Preferences,
}

impl MenuAction {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Open => "tray-open",
            Self::Quit => "tray-quit",
            Self::NewConversation => "tray-new-chat",
            Self::MuteNotifications => "tray-mute",
            Self::Preferences => "tray-preferences",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MenuState {
    pub account: String,
    pub status: String,
    pub notifications_muted: bool,
    pub unread_count: u64,
}

impl Default for MenuState {
    fn default() -> Self {
        Self {
            account: String::new(),
            status: "Disconnected".into(),
            notifications_muted: false,
            unread_count: 0,
        }
    }
}

struct MenuEntry {
    id: i32,
    label: String,
    action: Option<MenuAction>,
    enabled: bool,
    checked: Option<bool>,
}

impl MenuState {
    fn entries(&self) -> Vec<MenuEntry> {
        use MenuAction::*;
        [
            (1, "Open Monogram".into(), Some(Open), true, None),
            (
                3,
                "New Conversation…".into(),
                Some(NewConversation),
                !self.account.is_empty(),
                None,
            ),
            (7, String::new(), None, false, None),
            (6, self.status.clone(), None, false, None),
            (
                4,
                "Mute Notifications (Current Account)".into(),
                Some(MuteNotifications),
                !self.account.is_empty(),
                Some(self.notifications_muted),
            ),
            (8, String::new(), None, false, None),
            (5, "Preferences…".into(), Some(Preferences), true, None),
            (2, "Quit".into(), Some(Quit), true, None),
        ]
        .into_iter()
        .map(|(id, label, action, enabled, checked)| MenuEntry {
            id,
            label,
            action,
            enabled,
            checked,
        })
        .collect()
    }

    pub(crate) fn model(&self) -> gio::Menu {
        let menu = gio::Menu::new();
        let mut section = gio::Menu::new();
        for entry in self.entries() {
            if entry.label.is_empty() {
                menu.append_section(None, &section);
                section = gio::Menu::new();
            } else {
                let action = entry.action.map_or("tray-status", MenuAction::name);
                section.append(Some(&entry.label), Some(&format!("win.{action}")));
            }
        }
        menu.append_section(None, &section);
        menu
    }
}

struct Menu {
    state: RefCell<MenuState>,
    revision: Cell<u32>,
    read_state: Box<dyn Fn() -> MenuState>,
    action: Box<dyn Fn(MenuAction)>,
}

impl Menu {
    fn refresh(&self, connection: &gio::DBusConnection) -> bool {
        let state = (self.read_state)();
        let previous = self.state.borrow();
        let previous_count = previous.unread_count;
        let menu_changed = previous.account != state.account
            || previous.status != state.status
            || previous.notifications_muted != state.notifications_muted;
        let count = state.unread_count;
        drop(previous);
        self.state.replace(state);
        if menu_changed {
            self.revision.set(self.revision.get().wrapping_add(1));
            let _ = connection.emit_signal(
                None,
                MENU_PATH,
                MENU_INTERFACE,
                "LayoutUpdated",
                Some(&(self.revision.get(), 0i32).to_variant()),
            );
        }
        if previous_count != count {
            publish_launcher_badge(connection, count);
            if (previous_count > 0) != (count > 0) {
                let _ = connection.emit_signal(None, ITEM_PATH, ITEM_INTERFACE, "NewIcon", None);
            }
            let _ = connection.emit_signal(None, ITEM_PATH, ITEM_INTERFACE, "NewToolTip", None);
        }
        menu_changed
    }

    fn event(&self, id: i32, event: &str) -> bool {
        let action = {
            let state = (self.read_state)();
            let Some(entry) = state.entries().into_iter().find(|entry| entry.id == id) else {
                return false;
            };
            if event == "clicked" && entry.enabled {
                entry.action
            } else {
                None
            }
        };
        if let Some(action) = action {
            (self.action)(action);
        }
        true
    }
}

pub(crate) struct Tray {
    connection: gio::DBusConnection,
    registrations: Vec<gio::RegistrationId>,
    _watcher_subscription: gio::SignalSubscription,
    _launcher_subscription: gio::SignalSubscription,
    _name: String,
    menu_refresh: Option<glib::SourceId>,
}

impl Tray {
    pub(crate) fn install(
        on_activate: impl Fn() + 'static,
        on_action: impl Fn(MenuAction) + 'static,
        on_context_menu: impl Fn() + 'static,
        read_state: impl Fn() -> MenuState + 'static,
        host_changed: impl Fn(bool) + 'static,
    ) -> Result<Self, glib::Error> {
        let connection = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)?;
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        request_name(&connection, &name)?;

        let activate = Rc::new(on_activate);
        let context_menu = Rc::new(on_context_menu);
        let menu = Rc::new(Menu {
            state: RefCell::new(read_state()),
            revision: Cell::new(1),
            read_state: Box::new(read_state),
            action: Box::new(on_action),
        });

        let item_info = gio::DBusNodeInfo::for_xml(ITEM_XML)?
            .lookup_interface(ITEM_INTERFACE)
            .expect("StatusNotifierItem interface is in its introspection XML");
        let activate_method = activate.clone();
        let context_menu_method = context_menu.clone();
        let item_menu = menu.clone();
        let item_registration = connection
            .register_object(ITEM_PATH, &item_info)
            .method_call(move |_, _, _, _, method, _, invocation| {
                dispatch_item_method(method, || activate_method(), || context_menu_method());
                invocation.return_value(None);
            })
            .property(move |_, _, _, _, property| {
                item_property(property, &item_menu.state.borrow())
            })
            .build()?;

        let menu_info = gio::DBusNodeInfo::for_xml(MENU_XML)?
            .lookup_interface(MENU_INTERFACE)
            .expect("DBusMenu interface is in its introspection XML");
        let menu_method = menu.clone();
        let menu_registration = connection
            .register_object(MENU_PATH, &menu_info)
            .method_call(move |connection, _, _, _, method, parameters, invocation| {
                let changed = menu_method.refresh(&connection);
                match method {
                    "GetLayout" => {
                        let (parent, depth, properties) = parameters
                            .get::<(i32, i32, Vec<String>)>()
                            .unwrap_or_default();
                        let Some(layout) =
                            menu_layout(&menu_method.state.borrow(), parent, depth, &properties)
                        else {
                            invocation.return_dbus_error(
                                "com.canonical.dbusmenu.Error.InvalidMenuItem",
                                "Unknown menu item",
                            );
                            return;
                        };
                        let reply = glib::Variant::tuple_from_iter([
                            menu_method.revision.get().to_variant(),
                            layout,
                        ]);
                        invocation.return_value(Some(&reply));
                    }
                    "GetGroupProperties" => {
                        let (ids, properties) = parameters
                            .get::<(Vec<i32>, Vec<String>)>()
                            .unwrap_or_default();
                        let items = ids
                            .into_iter()
                            .map(|id| {
                                (
                                    id,
                                    menu_properties(&menu_method.state.borrow(), id, &properties),
                                )
                            })
                            .collect::<Vec<_>>();
                        invocation.return_value(Some(&(items,).to_variant()));
                    }
                    "GetProperty" => {
                        let (id, property) = parameters.get::<(i32, String)>().unwrap_or_default();
                        let value = menu_properties(
                            &menu_method.state.borrow(),
                            id,
                            std::slice::from_ref(&property),
                        )
                        .remove(&property)
                        .unwrap_or_else(|| "".to_variant());
                        invocation.return_value(Some(&(value,).to_variant()));
                    }
                    "Event" => {
                        let Some((id, event, _, _)) =
                            parameters.get::<(i32, String, glib::Variant, u32)>()
                        else {
                            invocation.return_dbus_error(
                                "org.freedesktop.DBus.Error.InvalidArgs",
                                "Malformed DBusMenu event",
                            );
                            return;
                        };
                        menu_method.event(id, &event);
                        menu_method.refresh(&connection);
                        invocation.return_value(None);
                    }
                    "EventGroup" => {
                        let (events,) = parameters
                            .get::<(Vec<(i32, String, glib::Variant, u32)>,)>()
                            .unwrap_or_default();
                        let errors: Vec<i32> = events
                            .into_iter()
                            .filter_map(|(id, event, _, _)| {
                                (!menu_method.event(id, &event)).then_some(id)
                            })
                            .collect();
                        menu_method.refresh(&connection);
                        invocation.return_value(Some(&(errors,).to_variant()));
                    }
                    "AboutToShow" => invocation.return_value(Some(&(changed,).to_variant())),
                    "AboutToShowGroup" => {
                        let (ids,) = parameters.get::<(Vec<i32>,)>().unwrap_or_default();
                        let (valid, errors): (Vec<_>, Vec<_>) = ids.into_iter().partition(|id| {
                            *id == 0
                                || menu_method
                                    .state
                                    .borrow()
                                    .entries()
                                    .iter()
                                    .any(|entry| entry.id == *id)
                        });
                        invocation.return_value(Some(
                            &(if changed { valid } else { Vec::new() }, errors).to_variant(),
                        ));
                    }
                    _ => invocation.return_dbus_error(
                        "org.freedesktop.DBus.Error.UnknownMethod",
                        "Unknown DBusMenu method",
                    ),
                }
            })
            .property(|_, _, _, _, property| match property {
                "Version" => 3u32.to_variant(),
                "TextDirection" => "ltr".to_variant(),
                "Status" => "normal".to_variant(),
                "IconThemePath" => Vec::<String>::new().to_variant(),
                _ => "".to_variant(),
            })
            .build()?;

        let registrations = vec![item_registration, menu_registration];
        let host_changed = Rc::new(host_changed);
        let changed_for_signal = host_changed.clone();
        let name_for_signal = name.clone();
        let watcher_subscription = connection.subscribe_to_signal(
            Some("org.freedesktop.DBus"),
            Some("org.freedesktop.DBus"),
            Some("NameOwnerChanged"),
            Some("/org/freedesktop/DBus"),
            Some(WATCHER),
            gio::DBusSignalFlags::NONE,
            move |signal| {
                let Some((_, _, new_owner)) = signal.parameters.get::<(String, String, String)>()
                else {
                    return;
                };
                let available = if new_owner.is_empty() {
                    false
                } else {
                    register_with_watcher(signal.connection, &name_for_signal).is_ok()
                };
                changed_for_signal(available);
            },
        );

        let available =
            watcher_present(&connection) && register_with_watcher(&connection, &name).is_ok();
        host_changed(available);
        let launcher_menu = menu.clone();
        let launcher_subscription = connection.subscribe_to_signal(
            Some("org.freedesktop.DBus"),
            Some("org.freedesktop.DBus"),
            Some("NameOwnerChanged"),
            Some("/org/freedesktop/DBus"),
            Some("com.canonical.Unity"),
            gio::DBusSignalFlags::NONE,
            move |signal| {
                if signal
                    .parameters
                    .get::<(String, String, String)>()
                    .is_some_and(|(_, _, owner)| !owner.is_empty())
                {
                    launcher_menu.refresh(signal.connection);
                    publish_launcher_badge(
                        signal.connection,
                        launcher_menu.state.borrow().unread_count,
                    );
                }
            },
        );
        publish_launcher_badge(&connection, menu.state.borrow().unread_count);
        // Hosts cache layouts. Publish changes made through Preferences, account switching,
        // or connection events even while the menu stays open.
        let refresh_connection = connection.clone();
        let menu_refresh = glib::timeout_add_local(Duration::from_secs(1), move || {
            menu.refresh(&refresh_connection);
            glib::ControlFlow::Continue
        });

        Ok(Self {
            connection,
            registrations,
            _watcher_subscription: watcher_subscription,
            _launcher_subscription: launcher_subscription,
            _name: name,
            menu_refresh: Some(menu_refresh),
        })
    }

    pub(crate) fn clear_badge(&self) {
        publish_launcher_badge(&self.connection, 0);
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.clear_badge();
        if let Some(source) = self.menu_refresh.take() {
            source.remove();
        }
        for registration in self.registrations.drain(..) {
            let _ = self.connection.unregister_object(registration);
        }
    }
}

fn request_name(connection: &gio::DBusConnection, name: &str) -> Result<(), glib::Error> {
    let reply = connection.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "RequestName",
        Some(&(name, 0u32).to_variant()),
        Some(glib::VariantTy::new("(u)").unwrap()),
        gio::DBusCallFlags::NONE,
        5000,
        None::<&gio::Cancellable>,
    )?;
    let (result,) = reply.get::<(u32,)>().unwrap_or_default();
    if result == 1 || result == 4 {
        Ok(())
    } else {
        Err(glib::Error::new(
            gio::IOErrorEnum::AddressInUse,
            "Could not own the StatusNotifierItem bus name",
        ))
    }
}

fn watcher_present(connection: &gio::DBusConnection) -> bool {
    connection
        .call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            Some(&(WATCHER,).to_variant()),
            Some(glib::VariantTy::new("(b)").unwrap()),
            gio::DBusCallFlags::NONE,
            1000,
            None::<&gio::Cancellable>,
        )
        .ok()
        .and_then(|reply| reply.get::<(bool,)>())
        .is_some_and(|(present,)| present)
}

fn register_with_watcher(connection: &gio::DBusConnection, name: &str) -> Result<(), glib::Error> {
    connection.call_sync(
        Some(WATCHER),
        WATCHER_PATH,
        WATCHER_INTERFACE,
        "RegisterStatusNotifierItem",
        Some(&(name,).to_variant()),
        Some(glib::VariantTy::UNIT),
        gio::DBusCallFlags::NONE,
        1000,
        None::<&gio::Cancellable>,
    )?;
    Ok(())
}

/// Notification-eligible unread messages, independent of sidebar folders and archives.
pub(crate) fn notification_unread(chats: &[crate::model::Chat], enabled: bool) -> u64 {
    if !enabled {
        return 0;
    }
    chats
        .iter()
        .filter(|chat| chat.id != "saved")
        .map(|chat| u64::from(chat.unread))
        .fold(0u64, u64::saturating_add)
}

fn launcher_path(uri: &str) -> String {
    let hash = uri.bytes().fold(5381u32, |hash, byte| {
        hash.wrapping_mul(33) ^ u32::from(byte)
    });
    format!("/com/canonical/unity/launcherentry/{hash}")
}

fn publish_launcher_badge(connection: &gio::DBusConnection, count: u64) {
    let properties = HashMap::from([
        (
            "count",
            count.min(i64::MAX as u64).cast_signed().to_variant(),
        ),
        ("count-visible", (count > 0).to_variant()),
    ]);
    let _ = connection.emit_signal(
        None,
        &launcher_path(DESKTOP_URI),
        LAUNCHER_INTERFACE,
        "Update",
        Some(&(DESKTOP_URI, properties).to_variant()),
    );
}

fn tray_icon_path(unread: bool) -> String {
    let path = crate::widgets::asset(if unread {
        "icons/monogram-chat-unread-symbolic.svg"
    } else {
        "icons/monogram-chat-symbolic.svg"
    });
    std::path::absolute(&path)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

fn tray_icon(unread: bool) -> &'static str {
    if unread {
        "monogram-chat-unread-symbolic"
    } else {
        "monogram-chat-symbolic"
    }
}

fn item_property(property: &str, state: &MenuState) -> glib::Variant {
    match property {
        "Category" => "Communications".to_variant(),
        "Id" => "monogram-desktop".to_variant(),
        "Title" => "Monogram".to_variant(),
        "Status" => "Active".to_variant(),
        "WindowId" => 0u32.to_variant(),
        "IconThemePath" => std::path::Path::new(&tray_icon_path(false))
            .parent()
            .unwrap()
            .to_string_lossy()
            .into_owned()
            .to_variant(),
        "IconName" => tray_icon(state.unread_count > 0).to_variant(),
        "IconPixmap" | "OverlayIconPixmap" | "AttentionIconPixmap" => {
            Vec::<(i32, i32, Vec<u8>)>::new().to_variant()
        }
        "OverlayIconName" | "AttentionIconName" | "AttentionMovieName" => "".to_variant(),
        "ToolTip" => (
            tray_icon(state.unread_count > 0),
            Vec::<(i32, i32, Vec<u8>)>::new(),
            "Monogram",
            if state.unread_count == 0 {
                "Open Monogram".into()
            } else {
                format!("{} unread messages", state.unread_count)
            },
        )
            .to_variant(),
        "ItemIsMenu" => false.to_variant(),
        "Menu" => glib::variant::ObjectPath::try_from(MENU_PATH)
            .expect("static DBus menu path is valid")
            .to_variant(),
        _ => "".to_variant(),
    }
}

fn dispatch_item_method(method: &str, activate: impl FnOnce(), context_menu: impl FnOnce()) {
    match method {
        "Activate" | "SecondaryActivate" => activate(),
        "ContextMenu" => context_menu(),
        _ => {}
    }
}

fn menu_properties(
    state: &MenuState,
    id: i32,
    requested: &[String],
) -> HashMap<String, glib::Variant> {
    let mut properties = if id == 0 {
        HashMap::from([("children-display".into(), "submenu".to_variant())])
    } else if let Some(entry) = state.entries().into_iter().find(|entry| entry.id == id) {
        if entry.label.is_empty() {
            HashMap::from([("type".into(), "separator".to_variant())])
        } else {
            let mut properties = HashMap::from([
                ("label".into(), entry.label.to_variant()),
                ("enabled".into(), entry.enabled.to_variant()),
                ("visible".into(), true.to_variant()),
            ]);
            if let Some(checked) = entry.checked {
                properties.insert("toggle-type".into(), "checkmark".to_variant());
                properties.insert("toggle-state".into(), i32::from(checked).to_variant());
            }
            properties
        }
    } else {
        HashMap::new()
    };
    if !requested.is_empty() {
        properties.retain(|key, _| requested.contains(key));
    }
    properties
}

fn menu_node(
    id: i32,
    properties: HashMap<String, glib::Variant>,
    children: Vec<glib::Variant>,
) -> glib::Variant {
    glib::Variant::tuple_from_iter([
        id.to_variant(),
        properties.to_variant(),
        children.to_variant(),
    ])
}

fn menu_layout(
    state: &MenuState,
    parent: i32,
    depth: i32,
    requested: &[String],
) -> Option<glib::Variant> {
    if parent != 0 && !state.entries().iter().any(|entry| entry.id == parent) {
        return None;
    }
    // Vec<Variant>::to_variant already wraps each child in the required `v`.
    let children = if parent == 0 && depth != 0 {
        state
            .entries()
            .iter()
            .map(|entry| {
                menu_node(
                    entry.id,
                    menu_properties(state, entry.id, requested),
                    Vec::new(),
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    Some(menu_node(
        parent,
        menu_properties(state, parent, requested),
        children,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn unread_totals_ignore_notification_mute_but_exclude_saved_and_manual_marks() {
        use crate::model::Chat;
        let chats = vec![
            Chat {
                id: "dm".into(),
                unread: 2,
                notifications: "all".into(),
                ..Default::default()
            },
            Chat {
                id: "room".into(),
                group: true,
                archived: true,
                unread: 3,
                ..Default::default()
            },
            Chat {
                id: "mentions".into(),
                group: true,
                unread: 10,
                unread_mentions: 2,
                notifications: "mentions".into(),
                ..Default::default()
            },
            Chat {
                id: "stale-mentions".into(),
                unread: 0,
                unread_mentions: 5,
                notifications: "mentions".into(),
                ..Default::default()
            },
            Chat {
                id: "saved".into(),
                unread: 7,
                ..Default::default()
            },
            Chat {
                id: "marked".into(),
                unread_mark: true,
                notifications: "all".into(),
                ..Default::default()
            },
            Chat {
                id: "muted".into(),
                unread: 99,
                notifications: "forever".into(),
                ..Default::default()
            },
            Chat {
                id: "timed".into(),
                group: true,
                unread: 99,
                notifications: "1h".into(),
                ..Default::default()
            },
        ];
        assert_eq!(notification_unread(&chats, true), 213);
        assert_eq!(notification_unread(&chats, false), 0);
    }

    #[test]
    fn launcher_badges_use_the_canonical_hashed_launcher_entry_path() {
        let path = launcher_path(DESKTOP_URI);
        assert!(path.starts_with("/com/canonical/unity/launcherentry/"));
        assert!(path.rsplit('/').next().unwrap().parse::<u32>().is_ok());
        assert_eq!(path, "/com/canonical/unity/launcherentry/4036278878");
    }

    #[test]
    fn tray_menu_connection_row_shows_status_without_account_identity() {
        let state = MenuState {
            account: "user@example.org".into(),
            status: "Connected · TLS".into(),
            ..MenuState::default()
        };
        let status = state
            .entries()
            .into_iter()
            .find(|entry| entry.id == 6)
            .unwrap();
        assert_eq!(status.label, "Connected · TLS");
        assert!(!status.label.contains("user@example.org"));
    }

    #[test]
    fn bundled_tray_icons_keep_twelve_pixels_of_artwork_on_a_sixteen_pixel_canvas() {
        let view_box = "viewBox=\"-2.667 -2.667 21.333 21.333\"";
        for unread in [false, true] {
            let svg = std::fs::read_to_string(tray_icon_path(unread)).unwrap();
            assert!(svg.contains("width=\"16\" height=\"16\""));
            assert!(svg.contains(view_box));
        }
    }

    #[test]
    fn unread_icon_keeps_the_bubble_and_adds_red_at_the_top_right() {
        let normal =
            gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(tray_icon_path(false), 32, 32, false)
                .unwrap();
        let unread =
            gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(tray_icon_path(true), 32, 32, false)
                .unwrap();
        assert_eq!(unread.n_channels(), 4);
        let pixels = unread.read_pixel_bytes();
        let original = normal.read_pixel_bytes();
        let stride = unread.rowstride() as usize;
        let red_dot_visible = (0..14usize).any(|y| {
            (20..32usize).any(|x| {
                let offset = y * stride + x * 4;
                let dot = &pixels[offset..offset + 4];
                dot[0] > 200 && dot[1] < 60 && dot[2] < 60 && dot[3] > 240
            })
        });
        assert!(
            red_dot_visible,
            "red dot should stay visible at the top-right"
        );
        for y in 0..32usize {
            for x in 0..32usize {
                if x < 18 || y >= 14 {
                    let offset = y * stride + x * 4;
                    assert_eq!(&pixels[offset..offset + 4], &original[offset..offset + 4]);
                }
            }
        }
    }

    #[test]
    fn status_notifier_context_menu_dispatches_instead_of_being_ignored() {
        let context_menu_calls = Rc::new(Cell::new(0));
        let calls = context_menu_calls.clone();
        dispatch_item_method("ContextMenu", || {}, move || calls.set(calls.get() + 1));
        assert_eq!(context_menu_calls.get(), 1);
    }

    #[test]
    fn status_notifier_and_menu_interfaces_have_valid_introspection() {
        let item = gio::DBusNodeInfo::for_xml(ITEM_XML).unwrap();
        let menu = gio::DBusNodeInfo::for_xml(MENU_XML).unwrap();
        assert!(item.lookup_interface(ITEM_INTERFACE).is_some());
        assert!(menu.lookup_interface(MENU_INTERFACE).is_some());
    }

    #[test]
    fn status_item_uses_a_default_chat_icon() {
        let icon = item_property("IconName", &MenuState::default())
            .get::<String>()
            .unwrap();
        assert_eq!(icon, "monogram-chat-symbolic");
        let theme_path = item_property("IconThemePath", &MenuState::default())
            .get::<String>()
            .unwrap();
        assert!(theme_path.ends_with("/assets/icons"));
        assert!(
            std::path::Path::new(&theme_path)
                .join(format!("{icon}.svg"))
                .is_file(),
            "the tray host must be able to load the bundled themed icon"
        );
        for unread in [false, true] {
            let svg = std::fs::read_to_string(tray_icon_path(unread)).unwrap();
            assert!(svg.contains("width=\"16\" height=\"16\""));
            assert!(
                svg.contains("fill=\"currentColor\""),
                "tray glyph should follow theme foreground"
            );
            assert!(
                svg.contains("class=\"ColorScheme-Text\""),
                "Plasma symbolic SVGs need the theme text-color class"
            );
        }
        let menu = item_property("Menu", &MenuState::default());
        assert_eq!(menu.type_(), glib::VariantTy::OBJECT_PATH);
        assert_eq!(
            menu.get::<glib::variant::ObjectPath>().as_deref(),
            Some(MENU_PATH)
        );
    }

    #[test]
    fn menu_offers_shortcuts_notification_toggle_and_connection_status() {
        let layout = menu_layout(&MenuState::default(), 0, -1, &[]).unwrap();
        let labels: Vec<String> = layout
            .child_value(2)
            .iter()
            .filter_map(|child| {
                let node = child.as_variant().unwrap();
                let properties = node
                    .child_value(1)
                    .get::<HashMap<String, glib::Variant>>()
                    .unwrap();
                properties
                    .get("label")
                    .and_then(|label| label.get::<String>())
            })
            .collect();
        assert_eq!(
            labels,
            [
                "Open Monogram",
                "New Conversation…",
                "Disconnected",
                "Mute Notifications (Current Account)",
                "Preferences…",
                "Quit",
            ]
        );
        let model = MenuState::default().model();
        let mut fallback_labels = Vec::new();
        let mut fallback_actions = Vec::new();
        for index in 0..model.n_items() {
            let section = model.item_link(index, "section").unwrap();
            for item in 0..section.n_items() {
                fallback_labels.push(
                    section
                        .item_attribute_value(item, "label", None)
                        .unwrap()
                        .get::<String>()
                        .unwrap(),
                );
                fallback_actions.push(
                    section
                        .item_attribute_value(item, "action", None)
                        .unwrap()
                        .get::<String>()
                        .unwrap(),
                );
            }
        }
        assert_eq!(
            fallback_labels,
            [
                "Open Monogram",
                "New Conversation…",
                "Disconnected",
                "Mute Notifications (Current Account)",
                "Preferences…",
                "Quit",
            ]
        );
        assert_eq!(
            fallback_actions,
            [
                "win.tray-open",
                "win.tray-new-chat",
                "win.tray-status",
                "win.tray-mute",
                "win.tray-preferences",
                "win.tray-quit",
            ]
        );
    }

    #[test]
    fn menu_layout_contains_open_and_quit_actions() {
        let layout = menu_layout(&MenuState::default(), 0, -1, &[]).unwrap();
        assert_eq!(layout.type_().as_str(), "(ia{sv}av)");
        assert_eq!(layout.child_value(2).n_children(), 8);
        for (index, label) in [(0, "Open Monogram"), (7, "Quit")] {
            let child = layout
                .child_value(2)
                .child_value(index)
                .as_variant()
                .unwrap();
            assert_eq!(child.type_().as_str(), "(ia{sv}av)");
            let properties = child
                .child_value(1)
                .get::<HashMap<String, glib::Variant>>()
                .unwrap();
            assert_eq!(properties["label"].get::<String>().as_deref(), Some(label));
        }
    }

    #[test]
    #[ignore = "requires a private session bus (dbus-run-session)"]
    fn native_menu_round_trip_over_dbus() {
        let context = glib::MainContext::new();
        context
            .with_thread_default(|| {
                let actions = Rc::new(RefCell::new(Vec::new()));
                let action_calls = actions.clone();
                let state = Rc::new(RefCell::new(MenuState {
                    account: "alice@example.org".into(),
                    status: "Connected".into(),
                    notifications_muted: false,
                    unread_count: 0,
                }));
                let read_state = state.clone();
                let action_state = state.clone();
                let tray = Tray::install(
                    || {},
                    move |action| {
                        action_calls.borrow_mut().push(action);
                        if action == MenuAction::MuteNotifications {
                            let muted = action_state.borrow().notifications_muted;
                            action_state.borrow_mut().notifications_muted = !muted;
                        }
                    },
                    || {},
                    move || read_state.borrow().clone(),
                    |_| {},
                )
                .unwrap();
                context.block_on(async {
                    let call = |method: &'static str, parameters: glib::Variant| {
                        tray.connection.call_future(
                            Some(&tray._name),
                            MENU_PATH,
                            MENU_INTERFACE,
                            method,
                            Some(&parameters),
                            None,
                            gio::DBusCallFlags::NONE,
                            2000,
                        )
                    };
                    let reply = call(
                        "GetLayout",
                        (0i32, -1i32, Vec::<String>::new()).to_variant(),
                    )
                    .await
                    .unwrap();
                    assert_eq!(reply.type_().as_str(), "(u(ia{sv}av))");
                    let children = reply.child_value(1).child_value(2);
                    for (index, id, label) in [
                        (0, 1, "Open Monogram"),
                        (1, 3, "New Conversation…"),
                        (4, 4, "Mute Notifications (Current Account)"),
                        (6, 5, "Preferences…"),
                        (7, 2, "Quit"),
                    ] {
                        let node = children.child_value(index).as_variant().unwrap();
                        assert_eq!(node.type_().as_str(), "(ia{sv}av)");
                        assert_eq!(node.child_value(0).get::<i32>(), Some(id));
                        let properties = node
                            .child_value(1)
                            .get::<HashMap<String, glib::Variant>>()
                            .unwrap();
                        assert_eq!(properties["label"].get::<String>().as_deref(), Some(label));
                        call(
                            "Event",
                            (id, "clicked", 0i32.to_variant(), 0u32).to_variant(),
                        )
                        .await
                        .unwrap();
                    }
                    assert_eq!(
                        *actions.borrow(),
                        [
                            MenuAction::Open,
                            MenuAction::NewConversation,
                            MenuAction::MuteNotifications,
                            MenuAction::Preferences,
                            MenuAction::Quit,
                        ]
                    );
                    let reply = call("GetProperty", (4i32, "toggle-state").to_variant())
                        .await
                        .unwrap();
                    assert_eq!(
                        reply.child_value(0).as_variant().unwrap().get::<i32>(),
                        Some(1)
                    );
                    state.borrow_mut().account.clear();
                    state.borrow_mut().status = "Disconnected".into();
                    let reply = call("AboutToShow", (0i32,).to_variant()).await.unwrap();
                    assert_eq!(reply.get::<(bool,)>(), Some((true,)));
                    for id in [3i32, 4, 6] {
                        call(
                            "Event",
                            (id, "clicked", 0i32.to_variant(), 0u32).to_variant(),
                        )
                        .await
                        .unwrap();
                    }
                    assert_eq!(
                        actions.borrow().len(),
                        5,
                        "disabled entries must not dispatch"
                    );
                    let reply = call(
                        "GetGroupProperties",
                        (vec![3i32, 4, 6], Vec::<String>::new()).to_variant(),
                    )
                    .await
                    .unwrap();
                    let (items,) = reply
                        .get::<(Vec<(i32, HashMap<String, glib::Variant>)>,)>()
                        .unwrap();
                    for (_, properties) in items {
                        assert_eq!(properties["enabled"].get::<bool>(), Some(false));
                    }
                    let reply = call(
                        "EventGroup",
                        (vec![
                            (5i32, "clicked", 0i32.to_variant(), 0u32),
                            (999i32, "clicked", 0i32.to_variant(), 0u32),
                        ],)
                            .to_variant(),
                    )
                    .await
                    .unwrap();
                    assert_eq!(reply.get::<(Vec<i32>,)>(), Some((vec![999],)));
                    assert_eq!(actions.borrow().last(), Some(&MenuAction::Preferences));
                    let reply = call("GetLayout", (6i32, 0i32, vec!["label"]).to_variant())
                        .await
                        .unwrap();
                    let node = reply.child_value(1);
                    assert!(reply.child_value(0).get::<u32>().unwrap() > 1);
                    assert_eq!(node.child_value(2).n_children(), 0);
                    let properties = node
                        .child_value(1)
                        .get::<HashMap<String, glib::Variant>>()
                        .unwrap();
                    assert_eq!(properties.len(), 1);
                    assert_eq!(
                        properties["label"].get::<String>().as_deref(),
                        Some("Disconnected")
                    );
                });
            })
            .unwrap();
    }
}
