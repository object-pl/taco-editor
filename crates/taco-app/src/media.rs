//! Non-text workspace files: content-based binary detection, image decoding (PNG, JPEG, GIF, WebP;
//! SVG stays as UTF-8 text), and the editor views for images and binary placeholders.

use std::path::Path;

use taco_render::{Color, Image, Rect};
use taco_ui::tokens::layout;
use taco_ui::widgets::{ButtonKind, button};
use taco_ui::{Access, Cx, Element, Id, Role, canvas, div, text};

use crate::app::{Msg, send};
use crate::icons::{ExtraIcon, Icon, SIZE, SIZE_SMALL, extra_icon_sized, icon_sized};
use crate::workspace_files::FileMsg;

/// Bytes inspected at the start of a file when detecting binary content by NUL bytes.
pub const BINARY_CHECK_BYTES: usize = 8192;

/// Maximum pixel dimension (width or height) uploaded into the 2048 px GPU atlas for display.
/// Original pixel dimensions are kept separately for the metadata label.
pub const MAX_DISPLAY_EDGE: u32 = 1536;

/// Image formats rendered in the editor's image view. SVG is intentionally handled as text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::Gif => "GIF",
            Self::Webp => "WebP",
        }
    }

    fn to_image_crate(self) -> image::ImageFormat {
        match self {
            Self::Png => image::ImageFormat::Png,
            Self::Jpeg => image::ImageFormat::Jpeg,
            Self::Gif => image::ImageFormat::Gif,
            Self::Webp => image::ImageFormat::WebP,
        }
    }
}

/// Decoded bitmap ready for display plus its original dimensions and file size.
#[derive(Clone, Debug)]
pub struct DecodedImage {
    pub image: Image,
    pub orig_width: u32,
    pub orig_height: u32,
    pub format: ImageFormat,
    pub bytes: usize,
}

/// How an opened workspace file is classified from its bytes and path.
#[derive(Debug)]
pub enum FileContent {
    Text(String),
    Image(DecodedImage),
    Binary { bytes: usize },
}

/// Whether `bytes` looks like binary data: a NUL byte in the first [`BINARY_CHECK_BYTES`] bytes,
/// or bytes that are not valid UTF-8.
pub fn is_binary_content(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(BINARY_CHECK_BYTES)];
    head.contains(&0) || std::str::from_utf8(bytes).is_err()
}

/// Detects PNG, JPEG, GIF, or WebP from magic bytes first, then by file extension.
/// `.svg` returns `None` so SVG files open in the text editor.
pub fn detect_image_format(path: &str, bytes: &[u8]) -> Option<ImageFormat> {
    let ext = Path::new(path).extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    if ext.as_deref() == Some("svg") {
        return None;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(ImageFormat::Png);
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(ImageFormat::Gif);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(ImageFormat::Webp);
    }
    match ext.as_deref() {
        Some("png") => Some(ImageFormat::Png),
        Some("jpg" | "jpeg") => Some(ImageFormat::Jpeg),
        Some("gif") => Some(ImageFormat::Gif),
        Some("webp") => Some(ImageFormat::Webp),
        _ => None,
    }
}

/// Decodes an image in `format` into an RGBA8 [`Image`], downscaling oversized images once so they
/// fit cleanly within the GPU atlas.
pub fn decode_image(format: ImageFormat, bytes: &[u8]) -> Result<DecodedImage, String> {
    let dyn_img = image::load_from_memory_with_format(bytes, format.to_image_crate()).map_err(|e| e.to_string())?;
    let (orig_width, orig_height) = (dyn_img.width(), dyn_img.height());
    let fitted = if orig_width > MAX_DISPLAY_EDGE || orig_height > MAX_DISPLAY_EDGE {
        dyn_img.resize(MAX_DISPLAY_EDGE, MAX_DISPLAY_EDGE, image::imageops::FilterType::Triangle)
    } else {
        dyn_img
    };
    let rgba = fitted.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let image = Image::from_rgba(w, h, rgba.into_raw()).map_err(|e| e.to_string())?;
    Ok(DecodedImage { image, orig_width, orig_height, format, bytes: bytes.len() })
}

/// Classifies a workspace file as text, a decoded image, or a binary file.
pub fn classify_file(path: &str, bytes: &[u8]) -> FileContent {
    if let Some(format) = detect_image_format(path, bytes)
        && let Ok(decoded) = decode_image(format, bytes)
    {
        return FileContent::Image(decoded);
    }
    if is_binary_content(bytes) {
        return FileContent::Binary { bytes: bytes.len() };
    }
    match String::from_utf8(bytes.to_vec()) {
        Ok(text) => FileContent::Text(text),
        Err(_) => FileContent::Binary { bytes: bytes.len() },
    }
}

/// What a non-text tab displays.
#[derive(Clone, Debug)]
pub enum MediaKind {
    Image(DecodedImage),
    Binary { bytes: usize },
}

/// An open non-text tab (image view or binary placeholder) in a workspace.
#[derive(Clone, Debug)]
pub struct MediaTab {
    pub id: String,
    pub label: String,
    pub kind: MediaKind,
    pub deleted: bool,
}

impl MediaTab {
    pub fn image(id: &str, label: &str, decoded: DecodedImage) -> MediaTab {
        MediaTab { id: id.to_owned(), label: label.to_owned(), kind: MediaKind::Image(decoded), deleted: false }
    }

    pub fn binary(id: &str, label: &str, bytes: usize) -> MediaTab {
        MediaTab { id: id.to_owned(), label: label.to_owned(), kind: MediaKind::Binary { bytes }, deleted: false }
    }

    /// Short status line shown in the right end of the editor tab strip.
    pub fn status_summary(&self) -> String {
        match &self.kind {
            MediaKind::Image(img) => format!("{} · {} × {} px", img.format.label(), img.orig_width, img.orig_height),
            MediaKind::Binary { bytes } => format!("Binary · {}", human_bytes(*bytes)),
        }
    }
}

pub fn human_bytes(n: usize) -> String {
    if n < 1024 {
        format!("{n} bytes")
    } else if n < 1024 * 1024 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{:.1} MiB", n as f64 / (1024.0 * 1024.0))
    }
}

/// Builds the editor body for an open [`MediaTab`] (image view or binary placeholder).
pub(crate) fn media_view(
    cx: &mut Cx,
    pane: &str,
    tab: &MediaTab,
    queue: taco_ui::Entity<crate::app::Queue>,
) -> Element {
    let t = cx.theme.clone();
    let container_id = crate::app::ids::media_in(pane, &tab.id);
    let mut root = div()
        .id(container_id)
        .focusable()
        .col()
        .grow(1.0)
        .bg(t.paper)
        .focus_ring(Color::TRANSPARENT)
        .access(Access::new(Role::Group).label(&tab.id));

    if tab.deleted {
        let close_pane = pane.to_owned();
        let close_id = tab.id.clone();
        let banner = div()
            .row()
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(layout::TEXT_INSET)
            .py(6.0)
            .bg(t.raised)
            .no_shrink()
            .child(
                div()
                    .row()
                    .items_center()
                    .gap(6.0)
                    .grow(1.0)
                    .child(extra_icon_sized(ExtraIcon::Warning, t.note, SIZE_SMALL))
                    .child(text("This file was deleted on disk.", t.ui_text(), t.note).wrapped()),
            )
            .child(button(cx, Id::new("media-deleted-close").with(pane), "Close tab", ButtonKind::Ghost, move |cx| {
                send(cx, queue, Msg::CloseIn(close_pane.clone(), close_id.clone()))
            }));
        root = root.child(banner).child(div().h(1.0).bg(t.line).no_shrink());
    }

    match &tab.kind {
        MediaKind::Image(decoded) => {
            let meta = format!(
                "{} · {} × {} px · {}",
                decoded.format.label(),
                decoded.orig_width,
                decoded.orig_height,
                human_bytes(decoded.bytes),
            );
            let open_id = tab.id.clone();
            let bar = div()
                .row()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(layout::TEXT_INSET)
                .py(6.0)
                .bg(t.raised)
                .no_shrink()
                .child(
                    text(&meta, t.small_mono(), t.text_muted)
                        .wrapped()
                        .grow(1.0)
                        .access(Access::new(Role::Label).label(meta.clone())),
                )
                .child(button(
                    cx,
                    Id::new("media-open-system").with(pane),
                    "Open with system app",
                    ButtonKind::Secondary,
                    move |cx| send(cx, queue, Msg::Files(FileMsg::OpenSystemApp(open_id.clone()))),
                ));
            let image = decoded.image.clone();
            let orig_w = decoded.orig_width as f32;
            let orig_h = decoded.orig_height as f32;
            let frame_color = t.line;
            let backdrop = t.raised;
            let checker = t.paper;
            let img_label = format!(
                "{}, {} image, {} by {} pixels",
                tab.label,
                decoded.format.label(),
                decoded.orig_width,
                decoded.orig_height
            );
            let viewer = canvas(move |rect: Rect, scene, cx| {
                let pad = 16.0;
                let avail_w = (rect.w - pad * 2.0).max(1.0);
                let avail_h = (rect.h - pad * 2.0).max(1.0);
                // Fit within the viewport and within the GPU atlas physical pixel limit.
                let max_logical = (MAX_DISPLAY_EDGE as f32 / cx.scale.max(1.0)).max(64.0);
                let cap_w = avail_w.min(max_logical);
                let cap_h = avail_h.min(max_logical);
                let fit = (cap_w / orig_w.max(1.0)).min(cap_h / orig_h.max(1.0)).min(1.0);
                let draw_w = (orig_w * fit).max(1.0).round();
                let draw_h = (orig_h * fit).max(1.0).round();
                let x = (rect.x + (rect.w - draw_w) * 0.5).floor();
                let y = (rect.y + (rect.h - draw_h) * 0.5).floor();
                let target = Rect::new(x, y, draw_w, draw_h);
                // Subtle framed backdrop behind transparent images.
                let frame = Rect::new(x - 1.0, y - 1.0, draw_w + 2.0, draw_h + 2.0);
                scene.quad(frame, frame_color);
                scene.quad(target, backdrop);
                let tile = 8.0;
                let cols = (draw_w / tile).ceil() as usize;
                let rows = (draw_h / tile).ceil() as usize;
                if cols * rows <= 4096 {
                    for row in 0..rows {
                        for col in 0..cols {
                            if (row + col) % 2 == 0 {
                                let tx = x + col as f32 * tile;
                                let ty = y + row as f32 * tile;
                                let tw = tile.min(target.right() - tx);
                                let th = tile.min(target.bottom() - ty);
                                if tw > 0.0 && th > 0.0 {
                                    scene.quad(Rect::new(tx, ty, tw, th), checker);
                                }
                            }
                        }
                    }
                }
                scene.image(target, &image);
            })
            .grow(1.0)
            .access(Access::new(Role::Image).label(img_label));
            root = root.child(bar).child(div().h(1.0).bg(t.line).no_shrink()).child(viewer);
        }
        MediaKind::Binary { bytes } => {
            let summary = format!("Binary file, {bytes} bytes");
            let open_id = tab.id.clone();
            let center = div()
                .col()
                .grow(1.0)
                .items_center()
                .justify_center()
                .gap(10.0)
                .p(16.0)
                .child(icon_sized(Icon::Files, t.text_muted, SIZE * 1.5))
                .child(text(&tab.label, t.ui_text().weight(600), t.text).wrapped())
                .child(
                    text(&summary, t.ui_text(), t.text_muted)
                        .wrapped()
                        .access(Access::new(Role::Label).label(summary.clone())),
                )
                .child(button(
                    cx,
                    Id::new("binary-open-system").with(pane),
                    "Open with system app",
                    ButtonKind::Primary,
                    move |cx| send(cx, queue, Msg::Files(FileMsg::OpenSystemApp(open_id.clone()))),
                ));
            root = root.child(center);
        }
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png() -> Vec<u8> {
        let mut out = Vec::new();
        let img = image::RgbaImage::from_fn(4, 3, |x, y| image::Rgba([(x * 60) as u8, (y * 80) as u8, 200, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    fn sample_jpeg() -> Vec<u8> {
        let mut out = Vec::new();
        let img = image::RgbImage::from_pixel(4, 4, image::Rgb([120, 180, 60]));
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Jpeg)
            .unwrap();
        out
    }

    fn sample_gif() -> Vec<u8> {
        let mut out = Vec::new();
        let img = image::RgbaImage::from_pixel(3, 2, image::Rgba([20, 40, 240, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Gif)
            .unwrap();
        out
    }

    fn sample_webp() -> Vec<u8> {
        let mut out = Vec::new();
        let img = image::RgbaImage::from_pixel(5, 4, image::Rgba([220, 140, 30, 255]));
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::WebP)
            .unwrap();
        out
    }

    #[test]
    fn binary_is_detected_by_nul_bytes_regardless_of_extension() {
        assert!(is_binary_content(b"hello\0world"));
        assert!(matches!(classify_file("looks-like-text.txt", b"abc\0def"), FileContent::Binary { bytes: 7 }));
        assert!(matches!(classify_file("raw.bin", &[0xFF, 0xFE, 0x80]), FileContent::Binary { bytes: 3 }));
        assert!(matches!(classify_file("plain.dat", b"just utf-8 text\n"), FileContent::Text(_)));
    }

    #[test]
    fn png_jpeg_gif_webp_decode_and_svg_stays_text() {
        for (name, bytes, expected_fmt, dims) in [
            ("pic.png", sample_png(), ImageFormat::Png, (4, 3)),
            ("photo.jpg", sample_jpeg(), ImageFormat::Jpeg, (4, 4)),
            ("anim.gif", sample_gif(), ImageFormat::Gif, (3, 2)),
            ("hero.webp", sample_webp(), ImageFormat::Webp, (5, 4)),
            ("noext", sample_png(), ImageFormat::Png, (4, 3)),
        ] {
            match classify_file(name, &bytes) {
                FileContent::Image(d) => {
                    assert_eq!(d.format, expected_fmt, "{name}");
                    assert_eq!((d.orig_width, d.orig_height), dims, "{name}");
                }
                other => panic!("{name} classified as {other:?}"),
            }
        }
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"10\" height=\"10\"></svg>";
        assert!(matches!(classify_file("icon.svg", svg), FileContent::Text(_)));
    }
}
