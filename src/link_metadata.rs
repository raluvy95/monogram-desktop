// SPDX-License-Identifier: GPL-3.0-or-later
//! XEP-0511 link metadata: the sender looks up a link and attaches its title, description and a
//! small thumbnail to the message. The recipient only displays what arrived, so showing a preview
//! makes no network request and no server or proxy learns the link. The thumbnail travels inside
//! the message as a `data:` URI, never as a URL the recipient would have to fetch.
//!
//! The sender can write anything here. The card therefore always shows the link's real host, and
//! metadata is only used for the link it names (see `link_preview_logic`).
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use tokio_xmpp::minidom::Element;

pub const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
pub const OG: &str = "https://ogp.me/ns#";
/// Advertised in service discovery: this client accepts XEP-0511 metadata, including inside
/// encrypted content. Senders check it before putting metadata in an encrypted message.
pub const FEATURE: &str = "urn:xmpp:link-metadata:0";
/// Largest thumbnail this client sends. Base64 and then encryption grow it by about 1.8 times.
pub const IMAGE_SEND_LIMIT: usize = 24 * 1024;
const IMAGE_RECEIVE_LIMIT: usize = 64 * 1024;
const ELEMENT_LIMIT: usize = 160 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkMetadata {
    /// The link this describes, in the form `link_previews::candidate` produces.
    pub url: String,
    pub title: String,
    pub description: String,
    /// `data:image/{png,jpeg,webp};base64,…`, already checked for size and encoding.
    #[serde(default)]
    pub image: Option<String>,
}

fn data_image(value: &str, limit: usize) -> Option<Vec<u8>> {
    let encoded = ["png", "jpeg", "webp"]
        .iter()
        .find_map(|kind| value.strip_prefix(&format!("data:image/{kind};base64,")))?;
    if encoded.is_empty() || encoded.len() > limit * 2 {
        return None;
    }
    let bytes = STANDARD.decode(encoded).ok()?;
    (!bytes.is_empty() && bytes.len() <= limit).then_some(bytes)
}

impl LinkMetadata {
    /// The thumbnail bytes. They still go through the sandboxed image loader before display.
    pub fn image_bytes(&self) -> Option<Vec<u8>> {
        data_image(self.image.as_deref()?, IMAGE_RECEIVE_LIMIT)
    }
}

/// The first `<Description>` of a message, if it is well formed and about an HTTPS link. Any
/// image that is not an embedded `data:` URI is ignored: remote images are never fetched.
pub fn parse(message: &Element) -> Option<LinkMetadata> {
    let description = message.children().find(|child| child.is("Description", RDF))?;
    crate::crypto::bundle::xml(description, ELEMENT_LIMIT).ok()?;
    let url = crate::link_previews::safe_url(description.attr_ns(RDF, "about")?)
        .ok()?
        .to_string();
    let text = |name: &str, limit: usize| {
        description
            .children()
            .find(|child| child.is(name, OG) && child.children().next().is_none())
            .map(|child| crate::link_previews::clean(&child.text(), limit))
            .unwrap_or_default()
    };
    let title = text("title", 160);
    if title.is_empty() {
        return None;
    }
    let image = description
        .children()
        .filter(|child| child.is("image", OG))
        .map(|child| child.text().trim().to_owned())
        .find(|value| data_image(value, IMAGE_RECEIVE_LIMIT).is_some());
    Some(LinkMetadata {
        url,
        title,
        description: text("description", 600),
        image,
    })
}

/// The element to append to an outgoing message.
pub fn element(metadata: &LinkMetadata) -> Element {
    let mut description = Element::builder("Description", RDF).build();
    description.set_attr(RDF.into(), "about".try_into().unwrap(), metadata.url.as_str());
    let mut add = |name: &str, value: &str| {
        description.append_child(Element::builder(name, OG).append(value).build());
    };
    add("title", &metadata.title);
    if !metadata.description.is_empty() {
        add("description", &metadata.description);
    }
    add("url", &metadata.url);
    if let Some(image) = &metadata.image {
        add("image", image);
    }
    description
}

/// Metadata for `url` from a preview this device just fetched. Blocking: decodes and shrinks the
/// cached thumbnail through the sandboxed image loader.
pub fn from_preview(
    url: &str,
    preview: &crate::link_previews::Preview,
    cancel: &gtk::gio::Cancellable,
) -> Option<LinkMetadata> {
    let title = crate::link_previews::clean(&preview.title, 160);
    if title.is_empty() {
        return None;
    }
    let image = preview
        .thumbnail
        .as_ref()
        .and_then(|thumbnail| std::fs::read(&thumbnail.path).ok())
        .and_then(|bytes| crate::image_loader::shrink_png(bytes, IMAGE_SEND_LIMIT, cancel))
        .map(|png| format!("data:image/png;base64,{}", STANDARD.encode(png)));
    Some(LinkMetadata {
        url: url.to_owned(),
        title,
        description: crate::link_previews::clean(&preview.description, 600),
        image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://example.com/article";
    fn metadata(image: Option<&str>) -> LinkMetadata {
        LinkMetadata {
            url: URL.into(),
            title: "The Best Webpage".into(),
            description: "You will like it".into(),
            image: image.map(Into::into),
        }
    }
    fn message(child: Element) -> Element {
        let mut message = Element::builder("message", "jabber:client").build();
        message.append_child(child);
        message
    }
    /// Through the wire format, as a recipient sees it.
    fn on_the_wire(child: Element) -> Element {
        let mut bytes = Vec::new();
        message(child).write_to(&mut bytes).unwrap();
        String::from_utf8(bytes).unwrap().parse().unwrap()
    }

    #[test]
    fn metadata_survives_the_wire_with_a_namespaced_about() {
        let png = format!("data:image/png;base64,{}", STANDARD.encode([1u8; 100]));
        let sent = metadata(Some(&png));
        let wire = on_the_wire(element(&sent));
        let text = {
            let mut bytes = Vec::new();
            wire.write_to(&mut bytes).unwrap();
            String::from_utf8(bytes).unwrap()
        };
        assert!(text.contains(URL) && text.contains("rdf-syntax-ns#"), "{text}");
        assert_eq!(parse(&wire), Some(sent));
    }

    #[test]
    fn only_embedded_images_are_kept_and_remote_ones_are_never_used() {
        let mut description = element(&metadata(None));
        description.append_child(
            Element::builder("image", OG).append("https://tracker.example/pixel.png").build(),
        );
        description.append_child(Element::builder("image", OG).append("cid:sha-256+abc@example.org").build());
        description.append_child(Element::builder("image", OG).append("data:image/svg+xml;base64,AAAA").build());
        description.append_child(Element::builder("image", OG).append("data:image/png;base64,!!!").build());
        assert_eq!(parse(&on_the_wire(description)).unwrap().image, None);
    }

    #[test]
    fn oversized_images_wrong_namespaces_and_unsafe_links_are_refused() {
        let large = format!("data:image/png;base64,{}", STANDARD.encode(vec![0u8; IMAGE_RECEIVE_LIMIT + 1]));
        assert_eq!(parse(&on_the_wire(element(&metadata(Some(&large))))).unwrap().image, None);
        for about in ["http://example.com/", "https://user@example.com/", "javascript:alert(1)", "file:///etc/passwd"] {
            let mut unsafe_link = metadata(None);
            unsafe_link.url = about.into();
            assert!(parse(&on_the_wire(element(&unsafe_link))).is_none(), "{about}");
        }
        let mut wrong = element(&metadata(None));
        wrong.set_attr("".into(), "about".try_into().unwrap(), URL);
        wrong.set_attr(RDF.into(), "about".try_into().unwrap(), "");
        assert!(parse(&on_the_wire(wrong)).is_none(), "an empty about is no link");
        let other = Element::builder("Description", "urn:example:other").build();
        assert!(parse(&message(other)).is_none());
    }

    #[test]
    fn a_description_without_a_title_is_not_a_preview() {
        let mut bare = metadata(None);
        bare.title.clear();
        assert!(parse(&on_the_wire(element(&bare))).is_none());
    }

    #[test]
    fn control_characters_and_markup_in_text_are_flattened() {
        let mut hostile = metadata(None);
        hostile.title = "Title\u{202e}\nwith <b>markup</b>".into();
        let parsed = parse(&on_the_wire(element(&hostile))).unwrap();
        assert!(!parsed.title.contains(['\n', '\u{202e}', '<']), "{:?}", parsed.title);
    }
}
