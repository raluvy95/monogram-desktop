//! Client-side slash commands: typed in the composer, handled locally and never sent as typed.
//!
//! A command generates message content. `/neofetch` replaces itself with this machine's model,
//! processor, memory, total disk, uptime and distribution plus the Monogram version and commit
//! (see `sysinfo`), as a code block so the columns stay aligned. It is left in the composer for
//! the user to read, edit and send: nothing about their machine leaves it without that step. The
//! report contains no user name or host name.
//!
//! `s/old/new/flags` edits the last message the user sent in this conversation, with sed's syntax
//! (see `sed_edit`). It is a correction like the inline editor's Save: it goes out as an XEP-0308
//! edit and the typed command is never sent as a message.
use crate::{sysinfo, ui::Ui};
use adw::prelude::*;
use gtk::{gio, glib};
use std::rc::Rc;

impl Ui {
    /// Handle `text` if it is a client command. Returns true when it was one, in which case the
    /// caller must not send it; the generated content arrives in the composer a moment later.
    pub fn run_client_command(self: &Rc<Self>, text: &str) -> bool {
        match crate::sed_edit::parse(text) {
            crate::sed_edit::Parsed::NotSed => {}
            crate::sed_edit::Parsed::Invalid(message) => {
                self.notice(&format!("sed: {message}"));
                return true;
            }
            crate::sed_edit::Parsed::Command(sed) => {
                if self.edit_last_message_with(&sed) {
                    self.composer.buffer().set_text("");
                    self.save_draft();
                }
                return true;
            }
        }
        if !sysinfo::is_neofetch(text) {
            return false;
        }
        let (weak, typed) = (Rc::downgrade(self), self.composer_text());
        glib::spawn_future_local(async move {
            // Reading /proc and /sys is quick, but it stays off the GTK thread like other I/O.
            let Ok(report) = gio::spawn_blocking(|| sysinfo::collect().render()).await else {
                return;
            };
            if let Some(ui) = weak.upgrade() {
                ui.fill_composer_with_code(&typed, &report);
            }
        });
        true
    }

    /// Put `text` at the cursor of the message being written, set apart from the words around it
    /// by a space, and give the composer the focus. Nothing is sent.
    pub(crate) fn insert_into_composer(self: &Rc<Self>, text: &str) {
        let buffer = self.composer.buffer();
        let at = buffer.iter_at_mark(&buffer.get_insert());
        let mut before = at.clone();
        let spaced = before.backward_char() && !before.char().is_whitespace();
        buffer.insert_at_cursor(&if spaced { format!(" {text}") } else { text.to_owned() });
        self.composer.grab_focus();
        self.save_draft();
    }

    /// Apply `sed` to the last text message sent here. Returns true when an edit was made (or
    /// queued); otherwise says why and the command stays in the composer to be fixed.
    fn edit_last_message_with(self: &Rc<Self>, sed: &crate::sed_edit::Sed) -> bool {
        let Some(message) = self
            .state
            .borrow()
            .current()
            .messages
            .iter()
            .rev()
            .find(|m| m.own && !m.retracted)
            .cloned()
        else {
            self.notice("sed: you have no message to edit here");
            return false;
        };
        if message.kind != "text" || message.attachment.is_some() || message.poll.is_some() || message.action.is_some() {
            self.notice("sed: your last message is not plain text");
            return false;
        }
        let original = crate::formatting_ui::model(&message);
        // Substituting would leave the style ranges pointing at the wrong characters.
        if !original.ranges.is_empty() || original.spoiler {
            self.notice("sed: your last message has formatting and cannot be edited this way");
            return false;
        }
        let Some(edited) = sed.apply(&message.text) else {
            self.notice("sed: no match in your last message");
            return false;
        };
        if edited.trim().is_empty() {
            self.notice("sed: that would leave the message empty");
            return false;
        }
        if edited.len() > 64 * 1024 {
            self.notice("sed: the edited message is too long");
            return false;
        }
        if self.state.borrow().account.is_empty() {
            if let Some(m) = self.state.borrow_mut().current_mut().messages.iter_mut().find(|m| m.id == message.id) {
                m.text = edited.clone();
                m.formatting = Some(crate::formatting::Markup::plain(&edited).styled());
                m.preview_spoilers = None;
            }
            self.render_messages(false);
            self.refresh_chats(None);
            return true;
        }
        let Some(target) = crate::message_actions::original_wire(&message) else {
            self.notice("sed: your last message cannot be edited yet");
            return false;
        };
        let mut formatting = crate::formatting::Markup { body: edited, markdown: original.markdown, ..Default::default() };
        if formatting.markdown {
            formatting.unstyled = true;
        }
        self.send_formatted_action(&message.id, crate::message_actions::Action::Correct { target }, formatting.styled())
    }

    /// Replace the command in the composer with `content` as a code block. If the user changed
    /// the composer while it was being generated, their text wins and nothing is replaced.
    fn fill_composer_with_code(self: &Rc<Self>, expected: &str, content: &str) {
        if self.composer_text() != expected {
            return;
        }
        let buffer = self.composer.buffer();
        buffer.set_text(content);
        if let Some(tag) = buffer.tag_table().lookup("format-pre") {
            buffer.apply_tag(&tag, &buffer.start_iter(), &buffer.end_iter());
        }
        buffer.place_cursor(&buffer.end_iter());
        self.composer.grab_focus();
        self.save_draft();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formatting::Style;
    use std::time::{Duration, Instant};

    fn settle(milliseconds: u64) {
        let context = glib::MainContext::default();
        let until = Instant::now() + Duration::from_millis(milliseconds);
        while Instant::now() < until {
            while context.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn find<T: IsA<gtk::Widget>>(widget: &gtk::Widget, test: &dyn Fn(&gtk::Widget) -> bool) -> Option<T> {
        if test(widget) {
            if let Ok(found) = widget.clone().downcast::<T>() {
                return Some(found);
            }
        }
        let mut child = widget.first_child();
        while let Some(current) = child {
            if let Some(found) = find::<T>(&current, test) {
                return Some(found);
            }
            child = current.next_sibling();
        }
        None
    }

    /// A sent code block must be as wide as its content (up to the bubble limit), not as wide as
    /// its "Code" caption: the bubble used to shrink to the labels and hide every value.
    #[gtk::test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn a_sent_report_code_block_shows_its_values_not_just_the_first_column() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.CodeBlockWidthFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.set_default_size(1380, 900);
        ui.window.present();
        settle(300);
        ui.composer.buffer().set_text("/neofetch");
        ui.send();
        settle(500);
        ui.send();
        settle(1200);
        let id = ui.state.borrow().current().messages.last().unwrap().id.clone();
        let bubble = ui.bubbles.borrow().get(&id).cloned().expect("the message was rendered");
        let label = find::<gtk::Label>(&bubble, &|w| w.has_css_class("monospace") && w.is::<gtk::Label>()).expect("the code block");
        let scroll = find::<gtk::ScrolledWindow>(&bubble, &|w| w.is::<gtk::ScrolledWindow>()).expect("its scroller");
        let wanted = label.measure(gtk::Orientation::Horizontal, -1).1;
        let longest_row = label.text().lines().map(|l| l.chars().count()).max().unwrap_or(0);
        eprintln!("code block: scroller {} px, content wants {wanted} px, longest row {longest_row} chars", scroll.width());
        // "Monogram" is 8 characters; the values start after the label column and must be visible.
        let label_column = 8 * (wanted / longest_row.max(1) as i32);
        assert!(
            scroll.width() >= (label_column * 2).min(wanted),
            "the code block is {} px wide but its content needs {wanted} px: values are cut off",
            scroll.width()
        );
        ui.window.close();
    }

    /// A link from the GIF tab lands in the message being written, set apart from its words.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn a_gif_link_is_inserted_at_the_cursor_with_a_space_and_never_sent() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.GifLinkFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.present();
        settle(300);
        let before = ui.state.borrow().current().messages.len();
        let link = "https://media.giphy.com/media/abc/giphy.gif";
        ui.composer.buffer().set_text("");
        ui.insert_into_composer(link);
        assert_eq!(ui.composer_text(), link, "an empty box gets the bare link");
        ui.composer.buffer().set_text("look");
        ui.composer.buffer().place_cursor(&ui.composer.buffer().end_iter());
        ui.insert_into_composer(link);
        assert_eq!(ui.composer_text(), format!("look {link}"), "a word before it gets a space");
        ui.composer.buffer().set_text("look ");
        ui.composer.buffer().place_cursor(&ui.composer.buffer().end_iter());
        ui.insert_into_composer(link);
        assert_eq!(ui.composer_text(), format!("look {link}"), "an existing space is not doubled");
        ui.composer.buffer().set_text("a\n");
        ui.composer.buffer().place_cursor(&ui.composer.buffer().end_iter());
        ui.insert_into_composer(link);
        assert_eq!(ui.composer_text(), format!("a\n{link}"), "a new line counts as a space");
        assert_eq!(ui.state.borrow().current().messages.len(), before, "nothing was sent");
        ui.window.close();
    }

    /// `s/old/new/` in the composer edits the last message that was sent and is never sent itself.
    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn a_sed_command_edits_the_last_sent_message_instead_of_being_sent() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.SedEditFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.present();
        settle(300);
        let add = |id: &str, text: &str, own: bool| {
            ui.state.borrow_mut().current_mut().messages.push(crate::model::Message {
                id: id.into(),
                wire_id: id.into(),
                text: text.into(),
                own,
                kind: "text".into(),
                ..Default::default()
            });
        };
        add("a", "their message, cat", false);
        add("b", "my cat sat on a cat", true);
        add("c", "their reply, cat", false);
        let seeded = ui.state.borrow().current().messages.len() - 3;
        let texts = |ui: &Rc<Ui>| {
            ui.state.borrow().current().messages[seeded..].iter().map(|m| m.text.clone()).collect::<Vec<_>>()
        };

        ui.composer.buffer().set_text("s/cat/dog/g");
        ui.send();
        settle(500);
        assert_eq!(texts(&ui), ["their message, cat", "my dog sat on a dog", "their reply, cat"]);
        assert_eq!(ui.composer_text(), "", "a done edit clears the command");

        ui.composer.buffer().set_text("s/zebra/x/");
        ui.send();
        settle(200);
        assert_eq!(texts(&ui)[1], "my dog sat on a dog");
        assert_eq!(ui.composer_text(), "s/zebra/x/", "a command that did nothing stays to be fixed");
        assert_eq!(ui.state.borrow().current().messages.len(), seeded + 3, "the command was not sent");
        ui.window.close();
    }

    #[test]
    #[ignore = "requires a private GTK display and D-Bus"]
    fn neofetch_becomes_an_editable_code_block_that_is_sent_only_when_the_user_sends_it() {
        adw::init().unwrap();
        let app = adw::Application::builder()
            .application_id("com.negzero.ClientCommandFixture")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(None::<&gio::Cancellable>).unwrap();
        let ui = Ui::new(&app, true);
        ui.window.present();
        settle(300);
        let sent = |ui: &Rc<Ui>| ui.state.borrow().current().messages.len();
        let before = sent(&ui);

        ui.composer.buffer().set_text("/neofetch");
        ui.send();
        settle(500);
        // Sending the command generated the content; it did not send anything.
        assert_eq!(sent(&ui), before, "the command itself is never sent");
        let report = ui.composer_text();
        assert!(report.starts_with("Model") || report.starts_with("Motherboard"), "{report}");
        assert!(report.lines().count() == 7 && report.contains("Monogram"), "{report}");
        assert!(!report.contains("/neofetch"));
        let markup = ui.composer_formatting();
        let length = report.chars().count();
        assert!(
            markup.ranges.iter().any(|r| r.has(Style::Pre) && r.start == 0 && r.end == length),
            "the whole report is a code block so the columns stay aligned"
        );

        // The user reviews it and sends it; now it is an ordinary message with that body.
        ui.send();
        settle(300);
        assert_eq!(sent(&ui), before + 1);
        let message = ui.state.borrow().current().messages.last().cloned().unwrap();
        // Code blocks are stored with XEP-0393 fences so other clients show them monospaced.
        assert_eq!(message.text, format!("```\n{report}\n```"));
        assert!(message.formatting.as_ref().is_some_and(|m| m.ranges.iter().any(|r| r.has(Style::Pre))));

        // Text typed while a command is being generated is never overwritten.
        ui.composer.buffer().set_text("/neofetch");
        ui.send();
        ui.composer.buffer().set_text("changed my mind");
        settle(500);
        assert_eq!(ui.composer_text(), "changed my mind");
        ui.window.close();
    }
}
