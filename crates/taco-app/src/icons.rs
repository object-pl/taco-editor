//! Icons and fonts: re-exports the kit's icon set and adds Phosphor Thin glyphs from the
//! bundled `Phosphor-Thin` font that are not yet variants of `taco_ui::icons::Icon`.

use taco_render::{Color, Family, TextStyle};
use taco_ui::{Cx, Element, canvas};

pub use taco_ui::icons::{Icon, SIZE, SIZE_SMALL, icon, icon_sized};

const FAMILY: &str = "Phosphor-Thin";

/// Additional Phosphor Thin glyphs present in the bundled font (`Phosphor-Thin.ttf`) used by the
/// editor's toolbars and dialogs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtraIcon {
    Play,
    Stop,
    Plus,
    Refresh,
    Undo,
    Send,
    Columns,
    Folders,
    GitBranch,
    QrCode,
    Pencil,
    SignOut,
    Trash,
    Crosshair,
    External,
    Warning,
    CheckCircle,
    XCircle,
    ArrowLeft,
    Globe,
    ListBullets,
    Copy,
    Info,
    PushPin,
}

impl ExtraIcon {
    pub const fn glyph(self) -> char {
        match self {
            // ph-play-thin
            Self::Play => '\u{e3d0}',
            // ph-stop-thin
            Self::Stop => '\u{e46c}',
            // ph-plus-thin
            Self::Plus => '\u{e3d4}',
            // ph-arrows-clockwise-thin
            Self::Refresh => '\u{e094}',
            // ph-arrow-counter-clockwise-thin
            Self::Undo => '\u{e038}',
            // ph-paper-plane-right-thin
            Self::Send => '\u{e396}',
            // ph-columns-thin
            Self::Columns => '\u{e546}',
            // ph-folders-thin
            Self::Folders => '\u{e260}',
            // ph-git-branch-thin
            Self::GitBranch => '\u{e278}',
            // ph-qr-code-thin
            Self::QrCode => '\u{e3e6}',
            // ph-pencil-simple-thin
            Self::Pencil => '\u{e3b4}',
            // ph-sign-out-thin
            Self::SignOut => '\u{e42a}',
            // ph-trash-thin
            Self::Trash => '\u{e4a6}',
            // ph-crosshair-thin
            Self::Crosshair => '\u{e1d6}',
            // ph-arrow-square-out-thin
            Self::External => '\u{e5de}',
            // ph-warning-thin
            Self::Warning => '\u{e4e0}',
            // ph-check-circle-thin
            Self::CheckCircle => '\u{e184}',
            // ph-x-circle-thin
            Self::XCircle => '\u{e4f8}',
            // ph-arrow-left-thin
            Self::ArrowLeft => '\u{e058}',
            // ph-globe-thin
            Self::Globe => '\u{e288}',
            // ph-list-bullets-thin
            Self::ListBullets => '\u{e2f0}',
            // ph-copy-simple-thin
            Self::Copy => '\u{e1cc}',
            // ph-info-thin
            Self::Info => '\u{e2ce}',
            // ph-push-pin-thin
            Self::PushPin => '\u{e3e2}',
        }
    }

    #[cfg(test)]
    const ALL: [Self; 24] = [
        Self::Play,
        Self::Stop,
        Self::Plus,
        Self::Refresh,
        Self::Undo,
        Self::Send,
        Self::Columns,
        Self::Folders,
        Self::GitBranch,
        Self::QrCode,
        Self::Pencil,
        Self::SignOut,
        Self::Trash,
        Self::Crosshair,
        Self::External,
        Self::Warning,
        Self::CheckCircle,
        Self::XCircle,
        Self::ArrowLeft,
        Self::Globe,
        Self::ListBullets,
        Self::Copy,
        Self::Info,
        Self::PushPin,
    ];
}

pub fn glyph_style(size: f32) -> TextStyle {
    TextStyle { family: Family::Named(FAMILY.into()), ..TextStyle::sans(size) }.line_height(size)
}

/// A square element of the default size (16 px) that draws `kind` in `color`.
pub fn extra_icon(kind: ExtraIcon, color: Color) -> Element {
    extra_icon_sized(kind, color, SIZE)
}

/// A square element of `size` px that draws `kind` in `color`.
pub fn extra_icon_sized(kind: ExtraIcon, color: Color, size: f32) -> Element {
    canvas(move |rect, scene, cx| {
        let mut buf = [0u8; 4];
        let shaped = cx.text.shape(kind.glyph().encode_utf8(&mut buf), &glyph_style(size), None);
        scene.text(&shaped, (rect.x + (rect.w - shaped.width) / 2.0, rect.y + (rect.h - size) / 2.0), color);
    })
    .size(size, size)
    .no_shrink()
}

/// Makes the bundled fonts (icons, wordmark and, off the web, IBM Plex) known to the text
/// system. Call once, before the first frame.
pub fn register(cx: &mut Cx) {
    taco_ui::fonts::register(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_extra_icon_resolves_to_a_one_em_glyph_in_phosphor_thin() {
        let mut cx = Cx::new(<taco_ui::Theme as taco_ui::ThemeExt>::dark());
        register(&mut cx);
        let mut seen = std::collections::HashSet::new();
        for kind in ExtraIcon::ALL {
            assert!(seen.insert(kind.glyph()), "{kind:?} shares a glyph");
            for size in [SIZE, SIZE_SMALL] {
                let mut buf = [0u8; 4];
                let shaped = cx.text.shape(kind.glyph().encode_utf8(&mut buf), &glyph_style(size), None);
                assert!((shaped.width - size).abs() < 0.5, "{kind:?} at {size} shaped to {}", shaped.width);
            }
        }
    }
}
