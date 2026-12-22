// SPDX-License-Identifier: GPL-3.0-or-later
//! Enhanced preview: how X and Instagram posts get their full-size picture and video.
//!
//! Both sites show link-card data only to crawlers, so `link_previews` asks their pages the way
//! Telegram does. X posts also have a video file that the page does not mention. FxEmbed's "direct
//! media" address (`d.fxtwitter.com/user/status/id`) answers with a redirect to that file. That
//! service learns the post's address and the asker's IP address, so it is used only after the
//! user turned Enhanced preview on and explicitly allowed that source, and whatever it answers
//! is accepted only if it names one of
//! the platform's own media servers.
use crate::link_previews::{Permit, public_address};
use reqwest::{Url, header};
use std::{net::SocketAddr, time::Duration};

/// Pages Enhanced preview reads directly: X, Twitter and Instagram. Third-party embed helpers
/// such as kkinstagram.com are deliberately not included: they are proxies.
pub(crate) fn platform_page(host: &str) -> bool {
    matches!(
        host.strip_prefix("www.").unwrap_or(host),
        "x.com" | "twitter.com" | "mobile.twitter.com" | "instagram.com"
    )
}

/// Where those platforms keep their pictures and videos: their own domains.
pub(crate) fn platform_media_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    platform_page(&host)
        || ["x.com", "twitter.com", "instagram.com", "twimg.com", "cdninstagram.com", "fbcdn.net"]
            .iter()
            .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

/// FxEmbed's direct-media address for an X post, or `None` for any other address.
fn endpoint(page: &Url) -> Option<Url> {
    let host = page.host_str()?;
    if !matches!(host.strip_prefix("www.").unwrap_or(host), "x.com" | "twitter.com" | "mobile.twitter.com") {
        return None;
    }
    let mut parts = page.path_segments()?;
    let (user, status, id) = (parts.next()?, parts.next()?, parts.next()?);
    let valid = status == "status"
        && (1..=15).contains(&user.len())
        && user.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && (1..=20).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_digit());
    valid.then(|| Url::parse(&format!("https://d.fxtwitter.com/{user}/status/{id}")).ok())?
}

/// The video file a direct-media redirect points to. FxEmbed wraps it as `…/2/go?url=<file>`.
/// The answer is accepted only if it is an HTTPS video file on the platform's own media servers,
/// so the helper can say where the file is but cannot send this device anywhere else.
fn target(location: &str) -> Option<Url> {
    let location = Url::parse("https://d.fxtwitter.com/").ok()?.join(location).ok()?;
    let file = if location.host_str() == Some("api.fxtwitter.com") && location.path() == "/2/go" {
        location.query_pairs().find(|(name, _)| name == "url")?.1.into_owned()
    } else {
        location.to_string()
    };
    let url = crate::link_previews::safe_url(&file).ok()?;
    let path = percent_encoding::percent_decode_str(url.path())
        .decode_utf8_lossy()
        .to_ascii_lowercase();
    (platform_media_host(url.host_str()?) && (path.ends_with(".mp4") || path.ends_with(".webm")))
        .then_some(url)
}

/// A client that connects only to the address just checked, never through a proxy, and does not
/// follow redirects by itself.
async fn pinned_client(host: &str, total: Duration) -> Option<reqwest::Client> {
    let addresses = tokio::net::lookup_host((host, 443)).await.ok()?.collect::<Vec<_>>();
    if addresses.is_empty() || addresses.iter().any(|a| !public_address(a.ip())) {
        return None;
    }
    crate::downloads::client_builder()
        .no_proxy()
        .tls_backend_native()
        .http1_only()
        .resolve(host, SocketAddr::new(addresses[0].ip(), 443))
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(5))
        .timeout(total)
        .build()
        .ok()
}

/// The post's video file, if `page` is an X post that has one. One request that is not followed:
/// only the `Location` header is read.
pub(crate) async fn direct_media(page: &Url, permit: &Permit) -> Option<Url> {
    permit.check_url(page).ok()?;
    let endpoint = endpoint(page)?;
    permit.check_url(&endpoint).ok()?;
    let client = pinned_client(endpoint.host_str()?, Duration::from_secs(8)).await?;
    permit.check_url(&endpoint).ok()?;
    let response = client
        .get(endpoint)
        .header(header::USER_AGENT, "Monogram-LinkPreview/1")
        .header(header::ACCEPT_ENCODING, "identity")
        .send()
        .await
        .ok()?;
    permit.check().ok()?;
    if ![301, 302, 303, 307, 308].contains(&response.status().as_u16()) {
        return None;
    }
    permitted_target(response.headers().get(header::LOCATION)?.to_str().ok()?, permit)
}

fn permitted_target(location: &str, permit: &Permit) -> Option<Url> {
    let url = target(location)?;
    permit.check_url(&url).ok()?;
    Some(url)
}

/// The address the player should open for `video`: follows redirects itself, so each hop is
/// checked (HTTPS, one of the platform's own media servers, a public address), and confirms the
/// file is there with a one-byte range request. The player then makes its own connection to the
/// final address.
pub(crate) async fn resolve_stream_with_sources(video: &Url, permit: &Permit) -> Option<Url> {
    tokio::select! {
        biased;
        _ = permit.cancellation() => None,
        result = resolve_stream_inner(video, Some(permit)) => result,
    }
}

#[cfg(test)]
pub(crate) async fn resolve_stream(video: &Url) -> Option<Url> {
    resolve_stream_inner(video, None).await
}

async fn resolve_stream_inner(video: &Url, permit: Option<&Permit>) -> Option<Url> {
    let mut url = video.clone();
    for _ in 0..=3 {
        if let Some(permit) = permit {
            permit.check_url(&url).ok()?;
        }
        if url.scheme() != "https" || !platform_media_host(url.host_str()?) {
            return None;
        }
        let client = pinned_client(url.host_str()?, Duration::from_secs(10)).await?;
        if let Some(permit) = permit {
            permit.check_url(&url).ok()?;
        }
        let response = client
            .get(url.clone())
            .header(header::USER_AGENT, "Monogram-LinkPreview/1")
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::RANGE, "bytes=0-0")
            .send()
            .await
            .ok()?;
        let status = response.status().as_u16();
        if [301, 302, 303, 307, 308].contains(&status) {
            let location = response.headers().get(header::LOCATION)?.to_str().ok()?;
            url = crate::link_previews::safe_url(url.join(location).ok()?.as_str()).ok()?;
            continue;
        }
        let kind = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let video = kind.starts_with("video/") || kind.starts_with("application/octet-stream");
        return (matches!(status, 200 | 206) && video).then_some(url);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stream_source_denials_happen_before_dns() {
        use crate::link_preview_sources::{Action, Rules};
        let mut rules = Rules::default();
        rules.set("video.twimg.com", Action::Block).unwrap();
        let policy = crate::link_previews::Privacy::new("alice", true, true);
        let permit = policy.ticket(false).unwrap().with_sources(rules, None);
        let video = Url::parse("https://video.twimg.com/a.mp4").unwrap();
        assert!(resolve_stream_with_sources(&video, &permit).await.is_none());
        let unknown = Url::parse("https://unknown.invalid/a.mp4").unwrap();
        assert!(resolve_stream_with_sources(&unknown, &permit).await.is_none());
    }

    #[tokio::test]
    async fn revoked_stream_permits_cannot_resolve_allowed_media() {
        let policy = crate::link_previews::Privacy::new("alice", true, true);
        let permit = policy.ticket(false).unwrap()
            .with_sources(crate::link_preview_sources::Rules::default(), None);
        let video = Url::parse("https://video.twimg.com/a.mp4").unwrap();
        assert!(permit.check_url(&video).is_ok());
        policy.cancel();
        assert!(resolve_stream_with_sources(&video, &permit).await.is_none());
    }

    #[tokio::test]
    async fn direct_media_requires_explicit_helper_permission() {
        let privacy = crate::link_previews::Privacy::new("alice", true, true);
        let permit = privacy.ticket(false).unwrap()
            .with_sources(crate::link_preview_sources::Rules::default(), None);
        let page = Url::parse("https://x.com/user/status/1").unwrap();
        assert!(direct_media(&page, &permit).await.is_none());
        assert!(permit.check_url(&endpoint(&page).unwrap()).is_err());
    }

    #[test]
    fn direct_media_target_obeys_source_blocks() {
        use crate::link_preview_sources::{Action, Rules};
        let mut rules = Rules::default();
        rules.set("twimg.com", Action::Block).unwrap();
        let privacy = crate::link_previews::Privacy::new("alice", true, true);
        let permit = privacy.ticket(false).unwrap().with_sources(rules, None);
        assert!(permitted_target("https://video.twimg.com/a.mp4", &permit).is_none());
    }

    #[test]
    fn hosts_match_whole_domains_only() {
        for page in ["x.com", "www.x.com", "twitter.com", "mobile.twitter.com", "instagram.com"] {
            assert!(platform_page(page), "{page}");
        }
        for page in ["kkinstagram.com", "kkclip.com", "evilx.com", "x.com.evil.org", "notinstagram.com", "t.co", "example.com"] {
            assert!(!platform_page(page), "{page}");
        }
        for media in ["jf.x.com", "pbs.twimg.com", "video.twimg.com", "scontent.cdninstagram.com", "instagram.fbcdn.net", "twimg.com"] {
            assert!(platform_media_host(media), "{media}");
        }
        for media in ["evil-x.com", "jf.x.com.evil.org", "evil-twimg.com", "twimg.com.evil.org", "fbcdn.net.evil.org", "cdninstagram.com.attacker.example", "example.com"] {
            assert!(!platform_media_host(media), "{media}");
        }
    }

    #[test]
    fn only_x_posts_get_a_direct_media_address() {
        let post = |text: &str| endpoint(&Url::parse(text).unwrap()).map(|url| url.to_string());
        assert_eq!(
            post("https://x.com/fishnarcc/status/2129622279369765340?s=19").as_deref(),
            Some("https://d.fxtwitter.com/fishnarcc/status/2129622279369765340")
        );
        assert!(post("https://twitter.com/a_b/status/1/video/1").is_some());
        for refused in [
            "https://x.com/home",
            "https://x.com/user/likes/5",
            "https://x.com/us er/status/1",
            "https://x.com/user/status/abc",
            "https://example.com/user/status/1",
            "https://x.com.evil.org/user/status/1",
            "https://instagram.com/user/status/1",
        ] {
            assert!(post(refused).is_none(), "{refused}");
        }
    }

    #[test]
    fn a_redirect_is_accepted_only_when_it_names_an_x_video() {
        let video = "https://video.twimg.com/amplify_video/1/vid/avc1/720x850/a.mp4?tag=29";
        let wrapped = "https://api.fxtwitter.com/2/go?url=https%3A%2F%2Fvideo.twimg.com%2Famplify_video%2F1%2Fvid%2Favc1%2F720x850%2Fa.mp4%3Ftag%3D29";
        assert_eq!(target(wrapped).unwrap().as_str(), video);
        assert_eq!(target(video).unwrap().as_str(), video);
        for refused in [
            "https://api.fxtwitter.com/2/go?url=https%3A%2F%2Fevil.example%2Fa.mp4",
            "https://api.fxtwitter.com/2/go?url=http%3A%2F%2Fvideo.twimg.com%2Fa.mp4",
            "https://api.fxtwitter.com/2/go?url=https%3A%2F%2Fvideo.twimg.com.evil.org%2Fa.mp4",
            "https://api.fxtwitter.com/2/go?url=https%3A%2F%2Fvideo.twimg.com%2Fa.html",
            "https://api.fxtwitter.com/2/go?url=javascript%3Aalert(1)",
            "https://api.fxtwitter.com/2/go",
            "https://evil.example/a.mp4",
            "//evil.example/a.mp4",
            "/relative/a.mp4",
        ] {
            assert!(target(refused).is_none(), "{refused}");
        }
    }
}
