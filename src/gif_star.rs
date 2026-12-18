// SPDX-License-Identifier: GPL-3.0-or-later
//! The favorite star shown over a GIF. It appears only while the pointer is anywhere over the
//! GIF, as an outline star in the top left corner; hovering the star itself turns it into a
//! yellow filled one, and a saved GIF shows the filled yellow star permanently while hovered.
//! The widget logic is a pure [`StarState`] so the rules are tested without a display.
use gtk::prelude::*;
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct StarState {
    /// The image is a GIF that can be saved (decoded, local file known).
    pub eligible: bool,
    /// Pointer anywhere over the GIF image, including over the star.
    pub over_gif: bool,
    pub over_star: bool,
    pub saved: bool,
}
impl StarState {
    pub fn visible(self) -> bool {
        self.eligible && (self.over_gif || self.over_star)
    }
    /// Filled (and yellow) when saved, or while the star itself is hovered as a preview.
    pub fn filled(self) -> bool {
        self.saved || self.over_star
    }
    pub fn icon_name(self) -> &'static str {
        if self.filled() {
            "starred-symbolic"
        } else {
            "non-starred-symbolic"
        }
    }
    pub fn tooltip(self) -> &'static str {
        if self.saved {
            "Remove from Favorites"
        } else {
            "Add to Favorites"
        }
    }
}

#[derive(Clone)]
pub(crate) struct Star {
    button: gtk::ToggleButton,
    /// Slides the star in from the top edge and back out (overlay stars only).
    revealer: Option<gtk::Revealer>,
    state: Rc<Cell<StarState>>,
    silent: Rc<Cell<bool>>,
}
impl Star {
    /// A standalone star for a toolbar: no overlay, shown whenever it is eligible.
    pub fn toolbar() -> Self {
        let button = gtk::ToggleButton::builder().valign(gtk::Align::Center).visible(false).build();
        button.add_css_class("flat");
        button.add_css_class("gif-star-toolbar");
        let star = Self {
            button,
            revealer: None,
            state: Rc::new(Cell::new(StarState { over_gif: true, ..Default::default() })),
            silent: Rc::new(Cell::new(false)),
        };
        star.apply();
        let hot = gtk::EventControllerMotion::new();
        let (on, off) = (star.clone(), star.clone());
        hot.connect_enter(move |_, _, _| on.update(|s| s.over_star = true));
        hot.connect_leave(move |_| off.update(|s| s.over_star = false));
        star.button.add_controller(hot);
        star
    }
    /// Put a star in the top left corner of `host` and track the pointer over the whole host.
    pub fn attach(host: &gtk::Overlay) -> Self {
        let button = gtk::ToggleButton::builder()
            .margin_top(6)
            .margin_start(6)
            .margin_end(6)
            .margin_bottom(6)
            .build();
        button.add_css_class("flat");
        button.add_css_class("circular");
        button.add_css_class("gif-star");
        button.add_css_class("gif-favorite");
        // The margins live on the button so the slide travels its full height and the icon shadow
        // is not clipped. Moving, not fading: the star comes down from the top edge.
        let revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .transition_duration(160)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .reveal_child(false)
            .child(&button)
            .build();
        revealer.add_css_class("gif-star-slide");
        // The star's margin ring belongs to the revealer, not the button. A GIF in a link card sits
        // inside a LinkButton, so a click on that ring used to bubble up and open the link in
        // another app. The revealer takes every press on its own area.
        let swallow = gtk::GestureClick::new();
        swallow.connect_pressed(|gesture, _, _, _| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
        });
        revealer.add_controller(swallow);
        host.add_overlay(&revealer);
        let star = Self {
            button,
            revealer: Some(revealer),
            state: Rc::new(Cell::new(StarState::default())),
            silent: Rc::new(Cell::new(false)),
        };
        star.apply();
        let over = gtk::EventControllerMotion::new();
        let (on, off) = (star.clone(), star.clone());
        over.connect_enter(move |_, _, _| on.update(|s| s.over_gif = true));
        over.connect_leave(move |_| off.update(|s| s.over_gif = false));
        host.add_controller(over);
        let hot = gtk::EventControllerMotion::new();
        let (on, off) = (star.clone(), star.clone());
        hot.connect_enter(move |_, _, _| on.update(|s| s.over_star = true));
        hot.connect_leave(move |_| off.update(|s| s.over_star = false));
        star.button.add_controller(hot);
        star
    }
    pub fn button(&self) -> &gtk::ToggleButton {
        &self.button
    }
    /// Whether the star is (sliding) into view.
    pub fn shown(&self) -> bool {
        match &self.revealer {
            Some(revealer) => revealer.reveals_child(),
            None => self.button.is_visible(),
        }
    }
    pub fn state(&self) -> StarState {
        self.state.get()
    }
    fn update(&self, change: impl FnOnce(&mut StarState)) {
        let mut state = self.state.get();
        change(&mut state);
        self.state.set(state);
        self.apply();
    }
    fn apply(&self) {
        let state = self.state.get();
        match &self.revealer {
            Some(revealer) => revealer.set_reveal_child(state.visible()),
            None => self.button.set_visible(state.visible()),
        }
        self.button.set_icon_name(state.icon_name());
        self.button.set_tooltip_text(Some(state.tooltip()));
        if state.filled() {
            self.button.add_css_class("gif-star-hot");
        } else {
            self.button.remove_css_class("gif-star-hot");
        }
    }
    /// Allow the star once the image is known to be a savable GIF.
    pub fn set_eligible(&self, eligible: bool) {
        self.update(|s| s.eligible = eligible);
    }
    /// Reflect the stored state without running the click handler.
    pub fn set_saved(&self, saved: bool) {
        self.silent.set(true);
        self.button.set_active(saved);
        self.silent.set(false);
        self.update(|s| s.saved = saved);
    }
    pub fn set_busy(&self, busy: bool) {
        self.button.set_sensitive(!busy);
    }
    /// Called with the requested state only for clicks, never for [`Star::set_saved`].
    pub fn connect_requested(&self, handler: impl Fn(&Star, bool) + 'static) {
        let star = self.clone();
        self.button.connect_toggled(move |button| {
            if star.silent.get() {
                return;
            }
            let want = button.is_active();
            star.update(|s| s.saved = want);
            handler(&star, want);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gtk::glib;

    fn state(eligible: bool, over_gif: bool, over_star: bool, saved: bool) -> StarState {
        StarState {
            eligible,
            over_gif,
            over_star,
            saved,
        }
    }

    #[test]
    fn star_is_hidden_until_the_pointer_is_over_a_savable_gif() {
        assert!(!state(true, false, false, false).visible(), "idle");
        assert!(!state(true, false, false, true).visible(), "saved but idle");
        assert!(state(true, true, false, false).visible(), "hover anywhere");
        assert!(state(true, false, true, false).visible(), "pointer on the star");
        assert!(!state(false, true, false, false).visible(), "not a GIF yet");
    }

    #[test]
    fn star_is_an_outline_until_hovered_or_saved_and_then_filled() {
        assert_eq!(state(true, true, false, false).icon_name(), "non-starred-symbolic");
        assert_eq!(state(true, true, true, false).icon_name(), "starred-symbolic");
        assert_eq!(state(true, true, false, true).icon_name(), "starred-symbolic");
        assert_eq!(state(true, true, false, true).tooltip(), "Remove from Favorites");
        assert_eq!(state(true, true, false, false).tooltip(), "Add to Favorites");
    }

    #[test]
    #[ignore = "requires an isolated native display (tools/headless-gtk-test.sh)"]
    fn star_widget_follows_the_pointer_and_clicks_request_changes() {
        gtk::init().unwrap();
        let host = gtk::Overlay::new();
        host.set_child(Some(&gtk::Label::new(Some("gif"))));
        let star = Star::attach(&host);
        let button = star.button().clone();
        assert!(!star.shown(), "hidden before the GIF is known");
        star.set_eligible(true);
        assert!(!star.shown(), "hidden while the pointer is away");
        assert!(host.first_child().is_some());
        let motion = |widget: &gtk::Widget| {
            widget
                .observe_controllers()
                .into_iter()
                .flatten()
                .find_map(|c| c.downcast::<gtk::EventControllerMotion>().ok())
                .expect("motion controller")
        };
        motion(host.upcast_ref()).emit_by_name::<()>("enter", &[&10.0f64, &10.0f64]);
        assert!(star.shown(), "shown while hovering the image");
        let revealer = button.parent().and_downcast::<gtk::Revealer>().expect("slides in a revealer");
        assert_eq!(revealer.transition_type(), gtk::RevealerTransitionType::SlideDown, "it moves, it does not fade");
        assert_eq!((revealer.halign(), revealer.valign()), (gtk::Align::Start, gtk::Align::Start), "top left");
        assert_eq!(button.icon_name().as_deref(), Some("non-starred-symbolic"));
        assert!(!button.has_css_class("gif-star-hot"));
        motion(button.upcast_ref()).emit_by_name::<()>("enter", &[&1.0f64, &1.0f64]);
        assert_eq!(button.icon_name().as_deref(), Some("starred-symbolic"));
        assert!(button.has_css_class("gif-star-hot"), "yellow filled star on hover");
        motion(button.upcast_ref()).emit_by_name::<()>("leave", &[]);
        assert_eq!(button.icon_name().as_deref(), Some("non-starred-symbolic"));
        let requests = Rc::new(Cell::new(None));
        let seen = requests.clone();
        star.connect_requested(move |_, want| seen.set(Some(want)));
        star.set_saved(true);
        assert_eq!(requests.get(), None, "programmatic changes do not request");
        assert_eq!(button.icon_name().as_deref(), Some("starred-symbolic"));
        button.set_active(false);
        assert_eq!(requests.get(), Some(false), "a click requests removal");
        motion(host.upcast_ref()).emit_by_name::<()>("leave", &[]);
        assert!(!star.shown(), "hidden again when the pointer leaves");
        toolbar_star_is_a_separate_button_shown_only_for_savable_gifs();
        the_star_area_does_not_leak_presses_to_an_enclosing_link_button();
        a_star_inside_a_link_button_takes_its_own_clicks_but_a_hidden_one_takes_none();
    }

    // GTK may only be initialised on one thread, so the toolbar check runs from the test above.
    fn toolbar_star_is_a_separate_button_shown_only_for_savable_gifs() {
        let star = Star::toolbar();
        let button = star.button().clone();
        assert!(!button.is_visible(), "hidden until a downloaded GIF is shown");
        star.set_eligible(true);
        assert!(button.is_visible(), "no hover needed in the toolbar");
        assert_eq!(button.icon_name().as_deref(), Some("non-starred-symbolic"));
        star.set_saved(true);
        assert_eq!(button.icon_name().as_deref(), Some("starred-symbolic"));
        assert!(button.has_css_class("gif-star-hot"));
        star.set_eligible(false);
        assert!(!button.is_visible(), "hidden again on a non-GIF");
    }

    /// A press on the star's own area (margin ring included) must never reach an ancestor such as
    /// the link card's LinkButton, which would open the link in another app.
    fn the_star_area_does_not_leak_presses_to_an_enclosing_link_button() {
        let overlay = gtk::Overlay::new();
        let star = Star::attach(&overlay);
        let revealer = star.revealer.clone().unwrap();
        let swallowing = revealer
            .observe_controllers()
            .into_iter()
            .filter_map(|c| c.ok()?.downcast::<gtk::GestureClick>().ok())
            .count();
        assert_eq!(swallowing, 1, "the revealer claims presses on its margin ring");
    }

    #[test]
    fn the_star_rules_hold_for_all_sixteen_states() {
        for bits in 0..16u8 {
            let s = state(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0);
            assert!(!s.visible() || s.eligible, "never visible before the image is a savable GIF: {s:?}");
            assert_eq!(s.visible(), s.eligible && (s.over_gif || s.over_star), "{s:?}");
            assert_eq!(s.filled(), s.saved || s.over_star, "{s:?}");
            assert_eq!(s.icon_name() == "starred-symbolic", s.filled(), "{s:?}");
            assert_eq!(s.tooltip(), if s.saved { "Remove from Favorites" } else { "Add to Favorites" }, "{s:?}");
        }
    }

    /// The star must also work inside a LinkButton (a GIF link card): toggling it must not
    /// activate the link, and the hidden star must not take presses meant for the card.
    fn a_star_inside_a_link_button_takes_its_own_clicks_but_a_hidden_one_takes_none() {
        let overlay = gtk::Overlay::builder().child(&gtk::Label::new(Some("gif"))).build();
        let star = Star::attach(&overlay);
        let link = gtk::LinkButton::builder().uri("https://example.invalid/").child(&overlay).build();
        let activated = Rc::new(Cell::new(false));
        let flag = activated.clone();
        link.connect_activate_link(move |_| {
            flag.set(true);
            glib::Propagation::Stop
        });
        let requested = Rc::new(Cell::new(None::<bool>));
        let seen = requested.clone();
        star.connect_requested(move |_, want| seen.set(Some(want)));
        // Not eligible yet: nothing is revealed, so the star cannot be pressed at all.
        assert!(!star.shown());
        star.set_eligible(true);
        assert!(!star.shown(), "eligible but the pointer is elsewhere");
        // Saving from code (the saved state loading) is silent and never activates the link.
        star.set_saved(true);
        assert_eq!(requested.get(), None);
        assert!(!activated.get());
        // A real press on the star toggles it and requests the change, still without a link.
        star.button().set_active(false);
        assert_eq!(requested.get(), Some(false));
        assert!(!activated.get(), "toggling the star never opens the link");
        // Every star host swallows presses on its own area: exactly one claiming gesture.
        let claims = |w: &gtk::Widget| w.observe_controllers().into_iter().filter(|c| c.as_ref().is_ok_and(|c| c.is::<gtk::GestureClick>())).count();
        assert_eq!(claims(star.revealer.as_ref().unwrap().upcast_ref()), 1);
    }
}
