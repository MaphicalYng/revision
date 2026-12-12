//! The static shell embedded at compile time.
//!
//! `assets/page.html.inc` is generated from `src/page.ts` by
//! `scripts/build-page.mjs`, so the native binary serves the exact Web UI the
//! Node reference renders — with no runtime dependency on Node, `dist/` or the
//! TypeScript sources. `include_str!` keeps the whole document in the binary.
//!
//! The page inlines its CSS, scripts and favicons. Two compatibility asset
//! paths (`/app.js`, `/style.css`) and the favicon paths expose exactly those
//! embedded bytes to clients that still request the split form; the page
//! itself never references them.

use std::sync::OnceLock;

use base64::Engine as _;

const PAGE: &str = include_str!("../assets/page.html.inc");

/// The complete single-page document.
pub fn index_html() -> &'static str {
    PAGE
}

/// All inline `<style>` blocks, concatenated in document order.
pub fn style_css() -> &'static str {
    static CSS: OnceLock<String> = OnceLock::new();
    CSS.get_or_init(|| extract_blocks(PAGE, "<style>", "</style>"))
}

/// All inline `<script>` bodies, concatenated in document order.
pub fn app_js() -> &'static str {
    static JS: OnceLock<String> = OnceLock::new();
    JS.get_or_init(|| extract_blocks(PAGE, "<script>", "</script>"))
}

/// The SVG favicon carried by the document as a data URI.
pub fn favicon_svg() -> &'static [u8] {
    static SVG: OnceLock<Vec<u8>> = OnceLock::new();
    SVG.get_or_init(|| data_uri_payload("data:image/svg+xml,", false).unwrap_or_default())
        .as_slice()
}

/// The PNG fallback favicon carried by the document as a base64 data URI.
pub fn favicon_png() -> &'static [u8] {
    static PNG: OnceLock<Vec<u8>> = OnceLock::new();
    PNG.get_or_init(|| data_uri_payload("data:image/png;base64,", true).unwrap_or_default())
        .as_slice()
}

fn extract_blocks(source: &str, open: &str, close: &str) -> String {
    let mut blocks: Vec<&str> = Vec::new();
    let mut cursor = 0;
    while let Some(start) = source[cursor..].find(open) {
        let content_start = cursor + start + open.len();
        let Some(end) = source[content_start..].find(close) else {
            break;
        };
        blocks.push(&source[content_start..content_start + end]);
        cursor = content_start + end + close.len();
    }
    blocks.join("\n;\n")
}

/// Find `data:<mime>,<payload>` in an `href="..."` attribute and decode it.
fn data_uri_payload(marker: &str, base64_encoded: bool) -> Option<Vec<u8>> {
    let marker_at = PAGE.find(marker)?;
    let payload_start = marker_at + marker.len();
    let payload_end = PAGE[payload_start..].find('"')? + payload_start;
    let payload = &PAGE[payload_start..payload_end];
    if base64_encoded {
        base64::engine::general_purpose::STANDARD
            .decode(payload)
            .ok()
    } else {
        decode_uri_payload(payload)
    }
}

/// Percent-decode a `data:` payload (invalid escapes are kept verbatim).
fn decode_uri_payload(payload: &str) -> Option<Vec<u8>> {
    let bytes = payload.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let high = hex_value(bytes[index + 1]);
            let low = hex_value(bytes[index + 2]);
            if let (Some(high), Some(low)) = (high, low) {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    Some(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_embedded_page_is_the_reference_document() {
        assert!(PAGE.starts_with("<!DOCTYPE html>"));
        assert!(PAGE.contains("<title>revision</title>"));
        assert!(PAGE.contains("id=\"repoDd\""));
        assert!(PAGE.len() > 100_000, "page should carry inline assets");
    }

    #[test]
    fn inline_assets_are_extracted_not_invented() {
        let css = style_css();
        assert!(css.contains("--bg:"), "styles should contain CSS variables");
        assert!(css.len() > 1_000);

        let js = app_js();
        assert!(js.contains("localStorage.getItem(\"revision-theme\")"));
        assert!(
            js.len() > 10_000,
            "scripts include the vendored highlighter"
        );
        assert!(!js.contains("</script>"));
    }

    #[test]
    fn favicons_decode_from_the_document_data_uris() {
        let svg = favicon_svg();
        assert!(svg.starts_with(b"<svg"), "svg favicon should decode");
        let png = favicon_png();
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "png favicon signature");
    }

    #[test]
    fn block_extraction_handles_zero_and_many_blocks() {
        assert_eq!(extract_blocks("nothing here", "<style>", "</style>"), "");
        assert_eq!(
            extract_blocks("<style>a</style><style>b</style>", "<style>", "</style>"),
            "a\n;\nb"
        );
        assert_eq!(extract_blocks("<style>open", "<style>", "</style>"), "");
    }
}
