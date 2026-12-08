//! Embedded webview port and URL safety helpers (`docs/agent-present.md` §2).
//!
//! Platform adapters implement [`crate::Platform::has_webview`], [`crate::Platform::webview_sync`],
//! [`crate::Platform::webview_command`], [`crate::Platform::webview_poll`], and
//! [`crate::Platform::open_external_url`]. All URL validation and YouTube iframe rewriting live
//! here so every platform shares the exact same rules and unit tests run natively.

use taco_render::Rect;
use url::Url;

/// Maximum URL length accepted by the embedded webview and external browser opener.
const MAX_URL_CHARS: usize = 2048;

/// Desired geometry and visibility of the single embedded Web panel view, synchronized per frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WebViewSync {
    /// Inner body rectangle of `Panel::Web` in logical pixels relative to the window content area.
    pub rect: Rect,
    /// Physical pixels per logical pixel.
    pub scale: f32,
    /// Whether the native child webview should be visible on screen.
    pub visible: bool,
}

impl Default for WebViewSync {
    fn default() -> Self {
        Self { rect: Rect::new(0.0, 0.0, 0.0, 0.0), scale: 1.0, visible: false }
    }
}

impl WebViewSync {
    /// Physical integer pixel rectangle `[x, y, width, height]` clamped to non-negative values.
    /// Native adapters compare this before calling OS/JNI APIs so unchanged frames do zero work.
    pub fn physical_rect(&self) -> [i32; 4] {
        let s = if self.scale.is_finite() && self.scale > 0.0 { self.scale } else { 1.0 };
        let x = (self.rect.x * s).round().max(0.0) as i32;
        let y = (self.rect.y * s).round().max(0.0) as i32;
        let w = (self.rect.w * s).round().max(0.0) as i32;
        let h = (self.rect.h * s).round().max(0.0) as i32;
        [x, y, w, h]
    }

    /// Logical CSS integer pixel rectangle `[x, y, width, height]` for browser `<iframe>` layout.
    pub fn logical_rect(&self) -> [i32; 4] {
        let x = self.rect.x.round().max(0.0) as i32;
        let y = self.rect.y.round().max(0.0) as i32;
        let w = self.rect.w.round().max(0.0) as i32;
        let h = self.rect.h.round().max(0.0) as i32;
        [x, y, w, h]
    }
}

/// Lifecycle and navigation commands sent from `taco-app` to the platform webview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebViewCommand {
    /// Open or navigate to a validated `http://` or `https://` URL.
    Navigate(String),
    /// Navigate back one entry in the webview's session history.
    Back,
    /// Reload the current page.
    Reload,
    /// Destroy the webview instance and delete any ephemeral profile data.
    Close,
}

/// Events reported back by the platform webview, drained once per frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WebViewEvent {
    /// The webview navigated or redirected to a new validated `http(s)` URL.
    UrlChanged(String),
    /// A popup / new-window request was blocked; offer "Open in external browser".
    PopupBlocked(String),
    /// A navigation to a disallowed scheme was blocked.
    NavigationBlocked(String),
    /// The embedded webview failed to initialize or load.
    Error(String),
}

/// Parsed URL parts for highlighting scheme and host in the proposal card and address bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayUrl {
    /// `"http://"` or `"https://"`.
    pub scheme: String,
    /// Host (and optional `:port`), e.g. `"www.youtube.com"` or `"127.0.0.1:8080"`.
    pub authority: String,
    /// Path, query, and fragment, e.g. `"/watch?v=abc"`.
    pub rest: String,
    /// Full normalized URL.
    pub full: String,
}

/// Validates that `raw` is a safe `http://` or `https://` URL with a non-empty host and no
/// embedded credentials or ASCII control characters.
pub fn validate_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("URL is empty; only http:// and https:// URLs are allowed".into());
    }
    if trimmed.len() > MAX_URL_CHARS {
        return Err(format!("URL exceeds maximum length of {MAX_URL_CHARS} characters"));
    }
    if trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err("URL must not contain control characters".into());
    }
    let parsed = Url::parse(trimmed).map_err(|e| {
        if let Some((scheme, _)) = trimmed.split_once(':')
            && !scheme.is_empty()
            && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            && !scheme.eq_ignore_ascii_case("http")
            && !scheme.eq_ignore_ascii_case("https")
        {
            return format!("URL scheme `{scheme}:` is not allowed; only http:// and https:// URLs are permitted");
        }
        format!("invalid URL `{trimmed}`: {e}")
    })?;
    match parsed.scheme() {
        "http" | "https" => {}
        scheme => {
            return Err(format!("URL scheme `{scheme}:` is not allowed; only http:// and https:// URLs are permitted"));
        }
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err("URL must include a host name".into());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("URLs containing embedded credentials (user:pass@) are not allowed".into());
    }
    Ok(parsed.to_string())
}

/// Splits a valid `http(s)` URL into scheme, authority (`host[:port]`), and remainder for display.
pub fn split_display_url(raw: &str) -> Option<DisplayUrl> {
    let full = validate_http_url(raw).ok()?;
    let parsed = Url::parse(&full).ok()?;
    let scheme = format!("{}://", parsed.scheme());
    let host = parsed.host_str()?.to_owned();
    let authority = match parsed.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    };
    let prefix_len = scheme.len() + authority.len();
    let rest = full.get(prefix_len..).unwrap_or("").to_owned();
    Some(DisplayUrl { scheme, authority, rest, full })
}

fn valid_youtube_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Converts a YouTube watch/short/youtu.be URL to a privacy-enhanced embed URL with `autoplay=0`,
/// for use **only** in the browser (`apps/taco-web`) `<iframe>` where standard YouTube pages send
/// `X-Frame-Options: SAMEORIGIN`. Native webviews load the original page URL as-is.
pub fn web_iframe_url(raw: &str) -> Option<String> {
    let valid = validate_http_url(raw).ok()?;
    let parsed = Url::parse(&valid).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();

    let is_yt_main = matches!(host.as_str(), "youtube.com" | "www.youtube.com" | "m.youtube.com");
    let is_yt_short = host == "youtu.be";
    let is_yt_nocookie = matches!(host.as_str(), "youtube-nocookie.com" | "www.youtube-nocookie.com");

    if is_yt_main || is_yt_short || is_yt_nocookie {
        let mut video_id: Option<String> = None;
        let mut start_secs: Option<u64> = None;

        for (k, v) in parsed.query_pairs() {
            if k == "v" && is_yt_main && parsed.path() == "/watch" && valid_youtube_id(&v) {
                video_id = Some(v.into_owned());
            } else if (k == "t" || k == "start") && start_secs.is_none() {
                start_secs = parse_start_seconds(&v);
            }
        }
        if video_id.is_none() {
            let segs: Vec<&str> = parsed.path().trim_matches('/').split('/').filter(|s| !s.is_empty()).collect();
            if is_yt_short && segs.len() == 1 && valid_youtube_id(segs[0]) {
                video_id = Some(segs[0].to_owned());
            } else if segs.len() >= 2 && matches!(segs[0], "embed" | "shorts") && valid_youtube_id(segs[1]) {
                video_id = Some(segs[1].to_owned());
            }
        }
        if let Some(id) = video_id {
            let mut out = format!("https://www.youtube-nocookie.com/embed/{id}?autoplay=0");
            if let Some(secs) = start_secs
                && secs > 0
            {
                out.push_str(&format!("&start={secs}"));
            }
            return Some(out);
        }
    }

    Some(valid)
}

fn parse_start_seconds(raw: &str) -> Option<u64> {
    let trimmed = raw.trim().trim_end_matches('s');
    trimmed.parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_http_url_accepts_http_and_https_and_rejects_other_schemes() {
        assert_eq!(validate_http_url("https://example.test/spec").unwrap(), "https://example.test/spec");
        assert_eq!(validate_http_url("http://127.0.0.1:8080/index.html").unwrap(), "http://127.0.0.1:8080/index.html");

        for bad in [
            "",
            "file:///tmp/a.html",
            "javascript:alert(1)",
            "data:text/html,hi",
            "blob:https://example.test/1",
            "about:blank",
            "chrome://settings",
            "edge://settings",
            "intent://open",
            "https://user:pass@example.test/",
            "https://example.test/a\r\nb",
        ] {
            assert!(validate_http_url(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn split_display_url_separates_scheme_authority_and_rest() {
        let parts = split_display_url("https://docs.example.test:8443/guide?p=1#s").unwrap();
        assert_eq!(parts.scheme, "https://");
        assert_eq!(parts.authority, "docs.example.test:8443");
        assert_eq!(parts.rest, "/guide?p=1#s");
    }

    #[test]
    fn web_iframe_url_rewrites_youtube_urls_without_autoplay_and_leaves_other_urls_alone() {
        assert_eq!(
            web_iframe_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ").as_deref(),
            Some("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?autoplay=0")
        );
        assert_eq!(
            web_iframe_url("https://youtu.be/dQw4w9WgXcQ?t=42s").as_deref(),
            Some("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?autoplay=0&start=42")
        );
        assert_eq!(
            web_iframe_url("https://www.youtube.com/embed/dQw4w9WgXcQ?autoplay=1").as_deref(),
            Some("https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?autoplay=0")
        );
        assert_eq!(
            web_iframe_url("https://m.youtube.com/shorts/abc_123-XYZ").as_deref(),
            Some("https://www.youtube-nocookie.com/embed/abc_123-XYZ?autoplay=0")
        );
        assert_eq!(
            web_iframe_url("https://example.test/video/watch?v=123").as_deref(),
            Some("https://example.test/video/watch?v=123")
        );
        assert_eq!(web_iframe_url("javascript:alert(1)"), None);
    }

    #[test]
    fn webview_sync_computes_physical_and_logical_rects() {
        let s = WebViewSync { rect: Rect::new(10.4, 20.6, 300.0, 200.0), scale: 1.5, visible: true };
        assert_eq!(s.physical_rect(), [16, 31, 450, 300]);
        assert_eq!(s.logical_rect(), [10, 21, 300, 200]);
    }
}
