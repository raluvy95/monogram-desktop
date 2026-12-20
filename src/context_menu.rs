//! Reusable context menu: attach it to any widget with [`attach`].
//!
//! The menu opens on right-click, on touch long-press and from the keyboard
//! (Menu key or Shift+F10). The entries are built each time the menu opens, so
//! they can follow the current state. The popover is a native `GMenu` popover
//! built by `widgets::context_menu_with`, so it follows the GNOME HIG.

use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuSpec {
    /// (title, key): a plain entry; `key` is handed to the activate callback.
    pub items: Vec<(String, String)>,
    /// (title, entries): a native submenu after the plain entries; an empty one is skipped.
    /// An entry is (title, key, icon name); an empty icon name means no icon.
    pub submenus: Vec<(String, Vec<(String, String, String)>)>,
}

impl MenuSpec {
    #[cfg(test)]
    pub fn new(items: Vec<(String, String)>) -> Self {
        Self { items, submenus: Vec::new() }
    }

    #[cfg(test)]
    pub fn with_submenu(mut self, title: &str, entries: Vec<(String, String, String)>) -> Self {
        self.submenus.push((title.to_owned(), entries));
        self
    }

    /// No entry would be shown (no items and every submenu empty).
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.submenus.iter().all(|(_, entries)| entries.is_empty())
    }
}

/// Menu key, or Shift+F10 (the GNOME keyboard routes to a context menu).
pub fn is_menu_key(key: gdk::Key, state: gdk::ModifierType) -> bool {
    if key == gdk::Key::Menu {
        return true;
    }
    let relevant = gdk::ModifierType::SHIFT_MASK
        | gdk::ModifierType::CONTROL_MASK
        | gdk::ModifierType::ALT_MASK
        | gdk::ModifierType::SUPER_MASK
        | gdk::ModifierType::META_MASK;
    key == gdk::Key::F10 && state & relevant == gdk::ModifierType::SHIFT_MASK
}

/// Pops the menu up on `parent` and returns it. `at`: Some((x,y)) in `parent`
/// coordinates (pointer or touch point), None = beside the widget's start edge at
/// its vertical centre (keyboard). An empty spec opens nothing and returns None.
pub fn open(
    parent: &gtk::Widget,
    spec: &MenuSpec,
    activate: impl Fn(&str) + 'static,
    at: Option<(f64, f64)>,
) -> Option<gtk::PopoverMenu> {
    if spec.is_empty() {
        return None;
    }
    let popup = crate::widgets::context_menu_with(&spec.items, &spec.submenus, activate);
    crate::widgets::attach_popover(&popup, parent);
    let (x, y) = at.unwrap_or_else(|| {
        let x = if parent.direction() == gtk::TextDirection::Rtl {
            f64::from(parent.width())
        } else {
            0.0
        };
        (x, f64::from(parent.height()) / 2.0)
    });
    popup.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    popup.popup();
    Some(popup)
}

/// Makes `widget` open the menu. `spec` is called each time the menu opens, so
/// entries can follow the current state; `activate` receives the chosen key.
pub fn attach(
    widget: &impl IsA<gtk::Widget>,
    spec: impl Fn() -> MenuSpec + 'static,
    activate: impl Fn(&str) + 'static,
) {
    let widget = widget.upcast_ref::<gtk::Widget>();
    let spec: Rc<dyn Fn() -> MenuSpec> = Rc::new(spec);
    let activate: Rc<dyn Fn(&str)> = Rc::new(activate);
    let show = {
        let weak = widget.downgrade();
        move |at: Option<(f64, f64)>| -> bool {
            let Some(parent) = weak.upgrade() else { return false };
            let activate = activate.clone();
            open(&parent, &spec(), move |key| activate(key), at).is_some()
        }
    };
    let show = Rc::new(show);

    let click = gtk::GestureClick::new();
    click.set_button(gdk::BUTTON_SECONDARY);
    click.connect_pressed({
        let show = show.clone();
        move |gesture, _, x, y| {
            if show(Some((x, y))) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
        }
    });
    widget.add_controller(click);

    let long_press = gtk::GestureLongPress::new();
    long_press.set_touch_only(true);
    long_press.connect_pressed({
        let show = show.clone();
        move |gesture, x, y| {
            if show(Some((x, y))) {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
        }
    });
    widget.add_controller(long_press);

    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed(move |_, key, _, state| {
        if is_menu_key(key, state) && show(None) {
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    widget.add_controller(keys);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(a: &str, b: &str) -> (String, String) {
        (a.to_owned(), b.to_owned())
    }

    #[test]
    fn menu_key_and_shift_f10_open_the_menu() {
        let none = gdk::ModifierType::empty();
        assert!(is_menu_key(gdk::Key::Menu, none));
        assert!(is_menu_key(gdk::Key::F10, gdk::ModifierType::SHIFT_MASK));
        assert!(!is_menu_key(gdk::Key::F10, none));
        assert!(!is_menu_key(
            gdk::Key::F10,
            gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::CONTROL_MASK
        ));
        assert!(!is_menu_key(gdk::Key::a, none));
        assert!(!is_menu_key(gdk::Key::Shift_L, gdk::ModifierType::SHIFT_MASK));
    }

    #[test]
    fn lock_modifiers_do_not_block_shift_f10() {
        assert!(is_menu_key(
            gdk::Key::F10,
            gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::LOCK_MASK
        ));
    }

    #[test]
    fn menu_spec_emptiness() {
        assert!(MenuSpec::default().is_empty());
        assert!(MenuSpec::new(vec![]).is_empty());
        assert!(!MenuSpec::new(vec![pair("Open", "open")]).is_empty());
        assert!(MenuSpec::new(vec![]).with_submenu("More", vec![]).is_empty());
        assert!(!MenuSpec::new(vec![])
            .with_submenu("More", vec![("Pin".into(), "pin".into(), String::new())])
            .is_empty());
    }

    #[test]
    fn with_submenu_appends_in_order() {
        let spec = MenuSpec::new(vec![pair("Open", "open")])
            .with_submenu("A", vec![("One".into(), "1".into(), String::new())])
            .with_submenu("B", vec![]);
        assert_eq!(spec.items, vec![pair("Open", "open")]);
        assert_eq!(spec.submenus.len(), 2);
        assert_eq!(spec.submenus[0].0, "A");
        assert_eq!(spec.submenus[1].0, "B");
    }
}

#[cfg(test)]
mod gtk_tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn settle() {
        let main = glib::MainContext::default();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(300);
        while std::time::Instant::now() < until {
            main.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn pair(a: &str, b: &str) -> (String, String) {
        (a.to_owned(), b.to_owned())
    }

    fn fixture() -> (gtk::Window, gtk::Button) {
        adw::init().unwrap();
        let button = gtk::Button::with_label("Anchor");
        let window = gtk::Window::builder()
            .default_width(300)
            .default_height(200)
            .child(&button)
            .build();
        window.present();
        settle();
        (window, button)
    }

    fn controllers<T: IsA<glib::Object>>(widget: &gtk::Widget) -> Vec<T> {
        let list = widget.observe_controllers();
        (0..list.n_items())
            .filter_map(|i| list.item(i))
            .filter_map(|item| item.downcast::<T>().ok())
            .collect()
    }

    fn right_click(widget: &gtk::Widget) {
        let click = controllers::<gtk::GestureClick>(widget)
            .into_iter()
            .find(|c| c.button() == 3)
            .expect("right-click gesture");
        click.emit_by_name::<()>("pressed", &[&1i32, &5.0f64, &5.0f64]);
    }

    fn long_press(widget: &gtk::Widget) {
        let press = controllers::<gtk::GestureLongPress>(widget)
            .into_iter()
            .next()
            .expect("long-press gesture");
        press.emit_by_name::<()>("pressed", &[&5.0f64, &5.0f64]);
    }

    /// True when any key controller on the widget handled the key.
    fn key(widget: &gtk::Widget, key: gdk::Key, state: gdk::ModifierType) -> bool {
        controllers::<gtk::EventControllerKey>(widget)
            .into_iter()
            .map(|c| c.emit_by_name::<bool>("key-pressed", &[&key, &0u32, &state]))
            .fold(false, |any, handled| any || handled)
    }

    fn menus(widget: &gtk::Widget) -> Vec<gtk::PopoverMenu> {
        let mut out = Vec::new();
        let mut child = widget.first_child();
        while let Some(c) = child {
            if let Ok(menu) = c.clone().downcast::<gtk::PopoverMenu>() {
                if menu.is_visible() {
                    out.push(menu);
                }
            }
            child = c.next_sibling();
        }
        out
    }

    fn close_all(widget: &gtk::Widget) {
        for menu in menus(widget) {
            menu.popdown();
        }
        settle();
    }

    fn labels(menu: &gtk::PopoverMenu) -> Vec<String> {
        let model = menu.menu_model().expect("menu model");
        (0..model.n_items())
            .map(|i| {
                model
                    .item_attribute_value(i, "label", None)
                    .and_then(|v| v.str().map(str::to_owned))
                    .unwrap_or_default()
            })
            .collect()
    }

    fn attach_simple(button: &gtk::Button, spec: MenuSpec) {
        attach(button, move || spec.clone(), |_| {});
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn right_click_opens_the_menu() {
        let (_window, button) = fixture();
        attach_simple(&button, MenuSpec::new(vec![pair("Open", "open"), pair("Pin", "pin")]));
        let widget = button.upcast_ref::<gtk::Widget>();
        right_click(widget);
        settle();
        let open = menus(widget);
        assert_eq!(open.len(), 1);
        assert_eq!(labels(&open[0]), vec!["Open", "Pin"]);
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn long_press_opens_the_menu() {
        let (_window, button) = fixture();
        attach_simple(&button, MenuSpec::new(vec![pair("Open", "open")]));
        let widget = button.upcast_ref::<gtk::Widget>();
        long_press(widget);
        settle();
        let open = menus(widget);
        assert_eq!(open.len(), 1);
        assert_eq!(labels(&open[0]), vec!["Open"]);
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn menu_key_and_shift_f10_open_the_menu_and_letters_do_not() {
        let (_window, button) = fixture();
        attach_simple(&button, MenuSpec::new(vec![pair("Open", "open")]));
        let widget = button.upcast_ref::<gtk::Widget>();
        assert!(!key(widget, gdk::Key::a, gdk::ModifierType::empty()));
        settle();
        assert!(menus(widget).is_empty());
        assert!(key(widget, gdk::Key::Menu, gdk::ModifierType::empty()));
        settle();
        assert_eq!(menus(widget).len(), 1);
        close_all(widget);
        assert!(menus(widget).is_empty());
        assert!(key(widget, gdk::Key::F10, gdk::ModifierType::SHIFT_MASK));
        settle();
        assert_eq!(menus(widget).len(), 1);
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn a_submenu_is_added_when_the_spec_has_one() {
        let (_window, button) = fixture();
        attach_simple(
            &button,
            MenuSpec::new(vec![pair("Open", "open")])
                .with_submenu("Move to", vec![("Work".into(), "work".into(), String::new())])
                .with_submenu("Empty", vec![]),
        );
        let widget = button.upcast_ref::<gtk::Widget>();
        right_click(widget);
        settle();
        let open = menus(widget);
        assert_eq!(open.len(), 1);
        let model = open[0].menu_model().unwrap();
        assert_eq!(labels(&open[0]), vec!["Open", "Move to"]);
        assert!(model.item_link(1, "submenu").is_some());
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn activating_an_entry_calls_back_once_with_its_key() {
        let (_window, button) = fixture();
        let chosen = Rc::new(RefCell::new(Vec::<String>::new()));
        let sink = chosen.clone();
        attach(
            &button,
            || MenuSpec::new(vec![pair("Open", "open"), pair("Pin", "pin")]),
            move |key| sink.borrow_mut().push(key.to_owned()),
        );
        let widget = button.upcast_ref::<gtk::Widget>();
        right_click(widget);
        settle();
        let menu = menus(widget).pop().expect("open menu");
        menu.activate_action("context.activate", Some(&"pin".to_variant()))
            .unwrap();
        settle();
        assert_eq!(*chosen.borrow(), vec!["pin".to_owned()]);
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn an_empty_spec_opens_nothing_on_any_route() {
        let (_window, button) = fixture();
        attach_simple(&button, MenuSpec::new(vec![]).with_submenu("More", vec![]));
        let widget = button.upcast_ref::<gtk::Widget>();
        right_click(widget);
        long_press(widget);
        assert!(!key(widget, gdk::Key::Menu, gdk::ModifierType::empty()));
        assert!(!key(widget, gdk::Key::F10, gdk::ModifierType::SHIFT_MASK));
        settle();
        assert!(menus(widget).is_empty());
        let mut child = widget.first_child();
        while let Some(c) = child {
            assert!(!c.is::<gtk::PopoverMenu>());
            child = c.next_sibling();
        }
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn the_spec_is_evaluated_each_time_the_menu_opens() {
        let (_window, button) = fixture();
        let flag = Rc::new(Cell::new(false));
        let seen = flag.clone();
        attach(
            &button,
            move || {
                if seen.get() {
                    MenuSpec::new(vec![pair("Second", "2")])
                } else {
                    MenuSpec::new(vec![pair("First", "1")])
                }
            },
            |_| {},
        );
        let widget = button.upcast_ref::<gtk::Widget>();
        right_click(widget);
        settle();
        assert_eq!(labels(&menus(widget)[0]), vec!["First"]);
        close_all(widget);
        flag.set(true);
        right_click(widget);
        settle();
        let open = menus(widget);
        assert_eq!(open.len(), 1);
        assert_eq!(labels(&open[0]), vec!["Second"]);
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn destroying_the_anchor_while_open_is_safe() {
        let (window, button) = fixture();
        let chosen = Rc::new(Cell::new(0));
        let count = chosen.clone();
        attach(
            &button,
            || MenuSpec::new(vec![pair("Open", "open")]),
            move |_| count.set(count.get() + 1),
        );
        let menu = menus_after_right_click(&button);
        let weak = button.downgrade();
        drop(button);
        window.set_child(None::<&gtk::Widget>);
        settle();
        assert!(weak.upgrade().is_none());
        let _ = menu.activate_action("context.activate", Some(&"open".to_variant()));
        settle();
        assert!(chosen.get() <= 1);
    }

    fn menus_after_right_click(button: &gtk::Button) -> gtk::PopoverMenu {
        let widget = button.upcast_ref::<gtk::Widget>();
        right_click(widget);
        settle();
        menus(widget).pop().expect("open menu")
    }
}
