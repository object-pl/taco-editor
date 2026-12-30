//! The rounded corners of a window that Windows 11 draws.
//!
//! There is no call that returns the radius. DWM rounds a top-level window by policy: 8 px at 96 DPI
//! (the value `DWMWCP_DEFAULT` and `DWMWCP_ROUND` give), 4 px for `DWMWCP_ROUNDSMALL`, none for
//! `DWMWCP_DONOTROUND`, none when the window is maximized or fullscreen, and none before Windows 11
//! (build 22000), which does not know the attribute at all: asking for it fails there, and that
//! failure is how this module tells Windows 10 from Windows 11. The radius scales linearly with the
//! DPI of the window (Microsoft's guidance for rounded display bezels lists 8, 12 and 16 px at 100,
//! 150 and 200 percent), so in the logical pixels of the window it is the same number at every DPI.
//! A window that is snapped is not rounded either; Windows tells nothing about that, so it is not
//! detected and its content keeps the radius.

/// The values of `DWM_WINDOW_CORNER_PREFERENCE`.
const DEFAULT: i32 = 0;
const DO_NOT_ROUND: i32 = 1;
const ROUND: i32 = 2;
const ROUND_SMALL: i32 = 3;

/// The radius in px at 96 DPI that DWM draws, given the corner preference of the window (`None` when
/// the attribute is not there: Windows 10, or no window handle) and its state.
pub fn radius_at_96_dpi(preference: Option<i32>, maximized: bool, fullscreen: bool) -> f32 {
    if maximized || fullscreen {
        return 0.0;
    }
    match preference {
        Some(DEFAULT | ROUND) => 8.0,
        Some(ROUND_SMALL) => 4.0,
        Some(DO_NOT_ROUND) | Some(_) | None => 0.0,
    }
}

/// The radius in the logical pixels of the UI, which is `ui_scale` physical pixels each; `os_scale` is
/// the DPI scale of the window (physical pixels per 96 DPI pixel). `ui_scale` differs from `os_scale`
/// by the user's text size.
pub fn logical_radius(radius_at_96: f32, os_scale: f32, ui_scale: f32) -> f32 {
    if ui_scale <= 0.0 { 0.0 } else { radius_at_96 * os_scale / ui_scale }
}

/// The corner preference DWM holds for the window, `None` before Windows 11.
#[cfg(windows)]
pub fn preference(window: &winit::window::Window) -> Option<i32> {
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else { return None };
    let hwnd = handle.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    let mut value: i32 = DEFAULT;
    // SAFETY: `hwnd` is the live window of `window`, and `value` is a writable i32, the size the
    // attribute has; DwmGetWindowAttribute writes at most that many bytes.
    let hr = unsafe {
        windows_sys::Win32::Graphics::Dwm::DwmGetWindowAttribute(
            hwnd,
            windows_sys::Win32::Graphics::Dwm::DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&mut value as *mut i32).cast(),
            size_of::<i32>() as u32,
        )
    };
    (hr >= 0).then_some(value)
}

#[cfg(not(windows))]
pub fn preference(_window: &winit::window::Window) -> Option<i32> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_and_round_preferences_are_8_px_and_round_small_is_4() {
        assert_eq!(radius_at_96_dpi(Some(DEFAULT), false, false), 8.0);
        assert_eq!(radius_at_96_dpi(Some(ROUND), false, false), 8.0);
        assert_eq!(radius_at_96_dpi(Some(ROUND_SMALL), false, false), 4.0);
    }

    #[test]
    fn no_rounding_when_asked_not_to_before_windows_11_maximized_or_fullscreen() {
        assert_eq!(radius_at_96_dpi(Some(DO_NOT_ROUND), false, false), 0.0);
        assert_eq!(radius_at_96_dpi(None, false, false), 0.0, "the attribute is unknown to Windows 10");
        assert_eq!(radius_at_96_dpi(Some(ROUND), true, false), 0.0);
        assert_eq!(radius_at_96_dpi(Some(DEFAULT), false, true), 0.0);
        assert_eq!(radius_at_96_dpi(Some(99), false, false), 0.0, "a value from the future is not guessed");
    }

    #[test]
    fn the_radius_in_logical_pixels_does_not_depend_on_the_dpi_but_on_the_text_size() {
        // 8 px at 96 DPI is 12 physical px at 150 percent: 8 logical px when the UI scale is the DPI scale.
        assert_eq!(logical_radius(8.0, 1.5, 1.5), 8.0);
        assert_eq!(logical_radius(8.0, 2.0, 2.0), 8.0);
        // A larger text size makes a logical pixel larger, so fewer of them fit in the same corner.
        assert_eq!(logical_radius(8.0, 1.0, 2.0), 4.0);
        assert_eq!(logical_radius(8.0, 1.0, 0.0), 0.0);
    }
}
