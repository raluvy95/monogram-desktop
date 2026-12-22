use adw::prelude::*;
use gtk::{gio, glib};
use std::{collections::HashMap, rc::Rc};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const WATCHER_INTERFACE: &str = "org.kde.StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
const MENU_PATH: &str = "/Menu";
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";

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
      <arg type="a(isvu)" direction="in"/><arg type="a(isvu)" direction="out"/>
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

pub(crate) struct Tray {
    connection: gio::DBusConnection,
    registrations: Vec<gio::RegistrationId>,
    _watcher_subscription: gio::SignalSubscription,
    _name: String,
}

impl Tray {
    pub(crate) fn install(
        on_activate: impl Fn() + 'static,
        on_open: impl Fn() + 'static,
        on_quit: impl Fn() + 'static,
        on_context_menu: impl Fn() + 'static,
        host_changed: impl Fn(bool) + 'static,
    ) -> Result<Self, glib::Error> {
        let connection = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)?;
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        request_name(&connection, &name)?;

        let activate = Rc::new(on_activate);
        let open = Rc::new(on_open);
        let quit = Rc::new(on_quit);
        let context_menu = Rc::new(on_context_menu);

        let item_info = gio::DBusNodeInfo::for_xml(ITEM_XML)?
            .lookup_interface(ITEM_INTERFACE)
            .expect("StatusNotifierItem interface is in its introspection XML");
        let activate_method = activate.clone();
        let context_menu_method = context_menu.clone();
        let item_registration = connection
            .register_object(ITEM_PATH, &item_info)
            .method_call(move |_, _, _, _, method, _, invocation| {
                dispatch_item_method(
                    method,
                    || activate_method(),
                    || context_menu_method(),
                );
                invocation.return_value(None);
            })
            .property(|_, _, _, _, property| item_property(property))
            .build()?;

        let menu_info = gio::DBusNodeInfo::for_xml(MENU_XML)?
            .lookup_interface(MENU_INTERFACE)
            .expect("DBusMenu interface is in its introspection XML");
        let menu_open = open.clone();
        let menu_quit = quit.clone();
        let menu_registration = connection
            .register_object(MENU_PATH, &menu_info)
            .method_call(
                move |_, _, _, _, method, parameters, invocation| match method {
                    "GetLayout" => {
                        let layout = menu_layout();
                        let reply = glib::Variant::tuple_from_iter([1u32.to_variant(), layout]);
                        invocation.return_value(Some(&reply));
                    }
                    "GetGroupProperties" => {
                        let (ids, properties) = parameters
                            .get::<(Vec<i32>, Vec<String>)>()
                            .unwrap_or_default();
                        let items = ids
                            .into_iter()
                            .map(|id| (id, menu_properties(id, &properties)))
                            .collect::<Vec<_>>();
                        invocation.return_value(Some(&(items,).to_variant()));
                    }
                    "GetProperty" => {
                        let (id, property) = parameters.get::<(i32, String)>().unwrap_or_default();
                        let value = menu_properties(id, std::slice::from_ref(&property))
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
                        if event == "clicked" {
                            match id {
                                1 => menu_open(),
                                2 => menu_quit(),
                                _ => {}
                            }
                        }
                        invocation.return_value(None);
                    }
                    "EventGroup" => {
                        let reply = glib::Variant::tuple_from_iter([Vec::<(
                            i32,
                            String,
                            glib::Variant,
                            u32,
                        )>::new(
                        )
                        .to_variant()]);
                        invocation.return_value(Some(&reply));
                    }
                    "AboutToShow" => invocation.return_value(Some(&(false,).to_variant())),
                    "AboutToShowGroup" => {
                        invocation.return_value(Some(
                            &(Vec::<i32>::new(), Vec::<i32>::new()).to_variant(),
                        ));
                    }
                    _ => invocation.return_dbus_error(
                        "org.freedesktop.DBus.Error.UnknownMethod",
                        "Unknown DBusMenu method",
                    ),
                },
            )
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

        Ok(Self {
            connection,
            registrations,
            _watcher_subscription: watcher_subscription,
            _name: name,
        })
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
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

fn item_property(property: &str) -> glib::Variant {
    match property {
        "Category" => "Communications".to_variant(),
        "Id" => "monogram-desktop".to_variant(),
        "Title" => "Monogram".to_variant(),
        "Status" => "Active".to_variant(),
        "WindowId" => 0u32.to_variant(),
        "IconName" => "mail-message-new-symbolic".to_variant(),
        "IconPixmap" | "OverlayIconPixmap" | "AttentionIconPixmap" => {
            Vec::<(i32, i32, Vec<u8>)>::new().to_variant()
        }
        "OverlayIconName" | "AttentionIconName" | "AttentionMovieName" => "".to_variant(),
        "ToolTip" => (
            "com.negzero.MonogramDesktop",
            Vec::<(i32, i32, Vec<u8>)>::new(),
            "Monogram",
            "Open Monogram",
        )
            .to_variant(),
        "ItemIsMenu" => false.to_variant(),
        "Menu" => glib::variant::ObjectPath::try_from(MENU_PATH)
            .expect("static DBus menu path is valid")
            .to_variant(),
        _ => "".to_variant(),
    }
}

fn dispatch_item_method(
    method: &str,
    activate: impl FnOnce(),
    context_menu: impl FnOnce(),
) {
    match method {
        "Activate" | "SecondaryActivate" => activate(),
        "ContextMenu" => context_menu(),
        _ => {}
    }
}

fn menu_properties(id: i32, requested: &[String]) -> HashMap<String, glib::Variant> {
    let label = match id {
        1 => "Open Monogram",
        2 => "Quit",
        _ => "",
    };
    let mut properties = HashMap::new();
    for property in requested {
        match property.as_str() {
            "label" => {
                properties.insert(property.clone(), label.to_variant());
            }
            "enabled" | "visible" => {
                properties.insert(property.clone(), (id == 1 || id == 2).to_variant());
            }
            _ => {}
        }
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

fn menu_layout() -> glib::Variant {
    let child = |id: i32, label: &str| {
        let properties = HashMap::from([
            ("label".to_string(), label.to_variant()),
            ("enabled".to_string(), true.to_variant()),
            ("visible".to_string(), true.to_variant()),
        ]);
        menu_node(id, properties, Vec::new())
    };
    let children = vec![
        child(1, "Open Monogram").to_variant(),
        child(2, "Quit").to_variant(),
    ];
    menu_node(0, HashMap::new(), children)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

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
        assert_eq!(
            item_property("IconName").get::<String>().as_deref(),
            Some("mail-message-new-symbolic")
        );
        let menu = item_property("Menu");
        assert_eq!(menu.type_(), glib::VariantTy::OBJECT_PATH);
        assert_eq!(
            menu.get::<glib::variant::ObjectPath>().as_deref(),
            Some(MENU_PATH)
        );
    }

    #[test]
    fn menu_layout_contains_open_and_quit_actions() {
        let layout = menu_layout();
        assert_eq!(layout.type_().as_str(), "(ia{sv}av)");
        assert_eq!(layout.child_value(2).n_children(), 2);
    }
}
