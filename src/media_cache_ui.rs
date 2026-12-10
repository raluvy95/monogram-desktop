//! Preferences > Storage: how much space the current account's downloaded media take on this
//! device, and a way to delete them. Only downloaded originals and their thumbnails go
//! (`downloads::forget_media`); messages, unsent media and saved GIFs stay.

use crate::ui::Ui;
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

const DELETE: &str = "delete";
const CANCEL: &str = "cancel";

fn size_text(bytes: u64) -> String {
    glib::format_size(bytes).to_string()
}

/// The "Storage" group for the preferences page.
pub(crate) fn group(ui: &Rc<Ui>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Storage").build();
    let row = adw::ActionRow::builder().title("Downloaded media").subtitle("Calculating…").build();
    let button = gtk::Button::builder().label("Delete…").valign(gtk::Align::Center).sensitive(false).build();
    button.add_css_class("destructive-action");
    button.update_property(&[gtk::accessible::Property::Label("Delete downloaded media")]);
    row.add_suffix(&button);
    group.add(&row);
    refresh(ui, &row, &button);
    let weak = Rc::downgrade(ui);
    let row_weak = row.downgrade();
    button.connect_clicked(move |button| {
        if let (Some(ui), Some(row)) = (weak.upgrade(), row_weak.upgrade()) {
            confirm(&ui, &row, button);
        }
    });
    group
}

/// Measures the account's downloaded media off the main thread and shows it on `row`.
fn refresh(ui: &Rc<Ui>, row: &adw::ActionRow, button: &gtk::Button) {
    let account = ui.state.borrow().account.clone();
    if account.is_empty() {
        row.set_subtitle("Sign in to see downloaded media");
        button.set_sensitive(false);
        return;
    }
    let (row, button) = (row.downgrade(), button.downgrade());
    glib::MainContext::default().spawn_local(async move {
        let usage = gtk::gio::spawn_blocking(move || crate::downloads::media_usage(&account)).await;
        let (Some(row), Some(button)) = (row.upgrade(), button.upgrade()) else { return };
        match usage {
            Ok(Ok(0)) => {
                row.set_subtitle("Nothing downloaded on this device");
                button.set_sensitive(false);
            }
            Ok(Ok(bytes)) => {
                row.set_subtitle(&format!("{} on this device", size_text(bytes)));
                button.set_sensitive(true);
            }
            _ => {
                row.set_subtitle("Could not measure downloaded media");
                button.set_sensitive(false);
            }
        }
    });
}

/// The confirmation: deleting cannot be undone, and media the server no longer has are gone.
/// "Delete Forever" stays disabled until the user ticks that they understand.
pub(crate) fn dialog(account: &str, bytes: u64) -> adw::AlertDialog {
    let dialog = adw::AlertDialog::new(Some("Delete All Downloaded Media?"), None);
    dialog.set_body_use_markup(true);
    dialog.set_body(&format!(
        "This will <b>permanently delete {}</b> of photos, videos, voice messages and files downloaded \
         to this device for {}.\n\n<b>This cannot be undone.</b> Anything the server no longer keeps \
         (expired uploads, deleted files, servers that shut down) will be <b>lost forever</b>. \
         Downloads in progress will stop.\n\nMessages, unsent media and saved GIFs are kept.",
        size_text(bytes),
        glib::markup_escape_text(account)
    ));
    let extra = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
    icon.set_pixel_size(64);
    icon.add_css_class("error");
    icon.set_accessible_role(gtk::AccessibleRole::Presentation);
    let understand = gtk::CheckButton::with_label("I understand this cannot be undone");
    understand.set_halign(gtk::Align::Center);
    extra.append(&icon);
    extra.append(&understand);
    dialog.set_extra_child(Some(&extra));
    dialog.add_responses(&[(CANCEL, "Cancel"), (DELETE, "Delete Forever")]);
    dialog.set_response_appearance(DELETE, adw::ResponseAppearance::Destructive);
    dialog.set_response_enabled(DELETE, false);
    dialog.set_default_response(Some(CANCEL));
    dialog.set_close_response(CANCEL);
    let weak = dialog.downgrade();
    understand.connect_toggled(move |check| {
        if let Some(dialog) = weak.upgrade() {
            dialog.set_response_enabled(DELETE, check.is_active());
        }
    });
    dialog
}

fn confirm(ui: &Rc<Ui>, row: &adw::ActionRow, button: &gtk::Button) {
    let account = ui.state.borrow().account.clone();
    if account.is_empty() {
        return;
    }
    let (weak, row, button_weak) = (Rc::downgrade(ui), row.downgrade(), button.downgrade());
    let parent = button.clone();
    glib::MainContext::default().spawn_local(async move {
        let measured = account.clone();
        let Ok(Ok(bytes)) = gtk::gio::spawn_blocking(move || crate::downloads::media_usage(&measured)).await else { return };
        let Some(parent) = parent.root() else { return };
        let dialog = dialog(&account, bytes);
        if dialog.choose_future(Some(&parent)).await != DELETE {
            return;
        }
        let Some(ui) = weak.upgrade() else { return };
        if ui.state.borrow().account != account {
            return;
        }
        delete(&ui, account).await;
        if let (Some(row), Some(button)) = (row.upgrade(), button_weak.upgrade()) {
            refresh(&ui, &row, &button);
        }
    });
}

/// Stops playback and downloads of `account`, deletes its downloaded media and rebuilds the chat so
/// its bubbles offer the downloads again.
async fn delete(ui: &Rc<Ui>, account: String) {
    ui.progressive.stop_account(&account);
    ui.downloads.borrow_mut().cancel_account(&account);
    let owner = account.clone();
    let result = gtk::gio::spawn_blocking(move || crate::downloads::forget_media(&owner)).await;
    ui.images.borrow_mut().clear();
    if ui.state.borrow().account == account {
        ui.recent_timelines.borrow_mut().clear();
        *ui.rendered_rows.borrow_mut() = Default::default();
        ui.bubbles.borrow_mut().clear();
        while let Some(row) = ui.timeline.first_child() {
            ui.timeline.remove(&row);
        }
        ui.render_messages(false);
    }
    match result {
        Ok(Ok(bytes)) => ui.notice(&format!("Deleted {} of downloaded media", size_text(bytes))),
        Ok(Err(reason)) => ui.notice(reason),
        Err(_) => ui.notice("Downloaded media could not be deleted"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gtk::test]
    fn media_cache_confirmation_needs_the_tick_and_defaults_to_cancel() {
        adw::init().expect("libadwaita initializes");
        let dialog = dialog("me@example.org <script>", 621 * 1024 * 1024);
        assert_eq!(dialog.heading().as_deref(), Some("Delete All Downloaded Media?"));
        let body = dialog.body();
        assert!(body.contains("permanently delete") && body.contains("cannot be undone") && body.contains("lost forever"));
        assert!(body.contains("&lt;script&gt;"), "the address is escaped: {body}");
        assert_eq!(dialog.response_appearance(DELETE), adw::ResponseAppearance::Destructive);
        assert_eq!(dialog.default_response().as_deref(), Some(CANCEL));
        assert_eq!(dialog.close_response(), CANCEL);
        assert!(!dialog.is_response_enabled(DELETE), "disabled until the user ticks the box");
        let check = dialog.extra_child().unwrap().last_child().unwrap().downcast::<gtk::CheckButton>().unwrap();
        check.set_active(true);
        assert!(dialog.is_response_enabled(DELETE));
        check.set_active(false);
        assert!(!dialog.is_response_enabled(DELETE));
    }
}
