//! The window of "Pair a device": the QR code of the pairing code, the code and the instructions as
//! text, a button that copies the code and a button that closes the window. The tray has no other
//! window, so this is a plain Win32 window with its own message loop on the calling thread; the
//! caller keeps the [`PairHost`] alive for as long as the window is open.
//!
//! The window checks for the joined device every 300 ms and then says so in the text box. Closing
//! the window ends the listener (the caller drops the host).
//!
//! When the device that joins looks like one that was in the group before (the same machine under a
//! new key), a question box asks whether to replace the old entry: Yes, the default, revokes the old
//! key and keeps its name; No adds the device as a new one.

use std::ptr::{null, null_mut};

use taco_node_runner::log::Logger;
use taco_pair::pair::PairHost;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, COLOR_WINDOW, DEFAULT_GUI_FONT, DIB_RGB_COLORS, EndPaint,
    GetStockObject, HBRUSH, PAINTSTRUCT, SRCCOPY, StretchDIBits,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, BS_DEFPUSHBUTTON, BS_PUSHBUTTON, CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA, GetMessageW, GetSystemMetrics,
    GetWindowLongPtrW, IDC_ARROW, IsDialogMessageW, KillTimer, LoadCursorW, MSG, PostQuitMessage, RegisterClassExW,
    SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowTextW,
    ShowWindow, TranslateMessage, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_NCCREATE, WM_PAINT, WM_SETFONT, WM_TIMER,
    WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_EX_CONTROLPARENT, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
    WS_VSCROLL,
};

use crate::pairing;
use crate::win::{ask_box, clipboard_set, wide};

const COPY: usize = 101;
const CLOSE: usize = 102;
const TIMER: usize = 1;
/// Pixels of the client area, at 96 dpi.
const WIDTH: i32 = 440;
const MARGIN: i32 = 20;
const QR_MAX: usize = 360;
const TEXT_HEIGHT: i32 = 170;
const BUTTON_HEIGHT: i32 = 28;

struct State {
    pixels: Vec<u32>,
    side: i32,
    qr_x: i32,
    qr_y: i32,
    host: PairHost,
    code: String,
    log: Logger,
    text: HWND,
    copy: HWND,
    joined: bool,
    /// The question box is open; its message loop delivers the timer to the window meanwhile.
    asking: bool,
}

/// Shows the window and runs its message loop until it is closed. `text` is what the box says (see
/// [`pairing::code_text`]). Returns when the window is gone.
pub fn show(host: PairHost, text: &str, log: &Logger) {
    let code = host.code().to_owned();
    // This window is watched, so it can ask about a device that is an earlier member again.
    host.ask_to_replace(true);
    let (side, pixels) = match host.qr() {
        // The largest whole number of pixels per module that fits the space; two is the least a
        // camera can still read.
        Some(m) => pairing::qr_pixels(m, (QR_MAX / (m.width() + 8)).max(2)),
        None => (0, Vec::new()),
    };
    let side = side as i32;
    let qr_x = (WIDTH - side) / 2;
    let qr_y = MARGIN;
    let text_y = if side > 0 { qr_y + side + 12 } else { MARGIN };
    let buttons_y = text_y + TEXT_HEIGHT + 12;
    let client_height = buttons_y + BUTTON_HEIGHT + MARGIN;

    let state = Box::into_raw(Box::new(State {
        pixels,
        side,
        qr_x,
        qr_y,
        host,
        code,
        log: log.clone(),
        text: null_mut(),
        copy: null_mut(),
        joined: false,
        asking: false,
    }));
    unsafe {
        let instance = GetModuleHandleW(null());
        let class = wide("TacoTrayPairing");
        let class_info = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(procedure),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: null_mut(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbrBackground: (COLOR_WINDOW + 1) as usize as HBRUSH,
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
            hIconSm: null_mut(),
        };
        // A second window of the same program finds the class there already; that is fine.
        RegisterClassExW(&class_info);

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let mut frame = RECT { left: 0, top: 0, right: WIDTH, bottom: client_height };
        AdjustWindowRectEx(&mut frame, style, 0, WS_EX_CONTROLPARENT);
        let (width, height) = (frame.right - frame.left, frame.bottom - frame.top);
        let x = ((GetSystemMetrics(SM_CXSCREEN) - width) / 2).max(0);
        let y = ((GetSystemMetrics(SM_CYSCREEN) - height) / 2).max(0);
        let title = wide("Taco: pair a device");
        let window = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class.as_ptr(),
            title.as_ptr(),
            style,
            x,
            y,
            width,
            height,
            null_mut(),
            null_mut(),
            instance,
            state.cast(),
        );
        if window.is_null() {
            drop(Box::from_raw(state));
            return;
        }
        let font = GetStockObject(DEFAULT_GUI_FONT);
        let control = |class: &str, label: &str, style: u32, x: i32, y: i32, w: i32, h: i32, id: usize| {
            let (class, label) = (wide(class), wide(label));
            let handle = CreateWindowExW(
                0,
                class.as_ptr(),
                label.as_ptr(),
                WS_CHILD | WS_VISIBLE | style,
                x,
                y,
                w,
                h,
                window,
                id as *mut core::ffi::c_void,
                instance,
                null(),
            );
            SendMessageW(handle, WM_SETFONT, font as WPARAM, 1);
            handle
        };
        let edit_style = WS_TABSTOP | WS_VSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32;
        // The text box wants CR LF line breaks.
        let shown = text.replace("\r\n", "\n").replace('\n', "\r\n");
        let text_box = control("EDIT", &shown, edit_style, MARGIN, text_y, WIDTH - 2 * MARGIN, TEXT_HEIGHT, 0);
        let copy = control(
            "BUTTON",
            "Copy code",
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            MARGIN,
            buttons_y,
            120,
            BUTTON_HEIGHT,
            COPY,
        );
        control(
            "BUTTON",
            "Close",
            WS_TABSTOP | BS_PUSHBUTTON as u32,
            MARGIN + 132,
            buttons_y,
            120,
            BUTTON_HEIGHT,
            CLOSE,
        );
        (*state).text = text_box;
        (*state).copy = copy;
        SetTimer(window, TIMER, 300, None);
        ShowWindow(window, SW_SHOW);
        SetForegroundWindow(window);

        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(window, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        // The window is gone; the host (and with it the listener) goes with the state.
        drop(Box::from_raw(state));
    }
}

/// The text of the question box. Yes is the default button.
fn replace_text(old_name: &str, new_name: &str) -> String {
    format!(
        "This looks like \"{old_name}\", which was in the group before.

The device that joins is called          \"{new_name}\" and is on the same machine. Replace it?

Yes revokes the old key and keeps the name          \"{old_name}\". No adds the device as a new one and keeps both."
    )
}

fn set_text(window: HWND, text: &str) {
    let text = wide(text);
    unsafe {
        SetWindowTextW(window, text.as_ptr());
    }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        if message == WM_NCCREATE {
            let create = lparam as *const CREATESTRUCTW;
            SetWindowLongPtrW(window, GWLP_USERDATA, (*create).lpCreateParams as isize);
            return DefWindowProcW(window, message, wparam, lparam);
        }
        let state = GetWindowLongPtrW(window, GWLP_USERDATA) as *mut State;
        if state.is_null() {
            return DefWindowProcW(window, message, wparam, lparam);
        }
        let state = &mut *state;
        match message {
            WM_PAINT => {
                let mut paint: PAINTSTRUCT = std::mem::zeroed();
                let context = BeginPaint(window, &mut paint);
                if state.side > 0 {
                    let mut info: BITMAPINFO = std::mem::zeroed();
                    info.bmiHeader = BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: state.side,
                        // Negative: the rows run from the top.
                        biHeight: -state.side,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB,
                        ..BITMAPINFOHEADER::default()
                    };
                    StretchDIBits(
                        context,
                        state.qr_x,
                        state.qr_y,
                        state.side,
                        state.side,
                        0,
                        0,
                        state.side,
                        state.side,
                        state.pixels.as_ptr().cast(),
                        &info,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                }
                EndPaint(window, &paint);
                0
            }
            WM_COMMAND => {
                match wparam & 0xFFFF {
                    COPY => {
                        let done = clipboard_set(&state.code);
                        set_text(state.copy, if done { "Copied" } else { "Copy failed" });
                    }
                    CLOSE => {
                        DestroyWindow(window);
                    }
                    _ => {}
                }
                0
            }
            WM_TIMER => {
                if !state.joined
                    && !state.asking
                    && let Some(question) = state.host.question()
                {
                    state.asking = true;
                    state.log.say(format!(
                        "tray: device {} looks like `{}`, which was in the group before; asking",
                        question.new_device.short(),
                        question.old.name
                    ));
                    let text = replace_text(&question.old.name, &question.new_name);
                    // The box runs its own message loop, which delivers the timer to this window
                    // again; `asking` makes that one do nothing. The state is fetched anew after it.
                    let replace = ask_box("Taco: pair a device", &text);
                    let state = &mut *(GetWindowLongPtrW(window, GWLP_USERDATA) as *mut State);
                    state.host.answer(replace);
                    state.asking = false;
                    state.log.say(if replace {
                        "tray: the old entry is replaced".to_owned()
                    } else {
                        "tray: the device is added as a new one".to_owned()
                    });
                    return 0;
                }
                if !state.joined
                    && let Some(joined) = state.host.joined()
                {
                    state.joined = true;
                    state.log.say(format!(
                        "tray: device {} joined the group as `{}`",
                        joined.device.short(),
                        joined.name
                    ));
                    let replaced = joined
                        .replaced
                        .map(|old| {
                            format!(
                                "
It replaced \"{}\"; the key of that entry is revoked.",
                                old.name
                            )
                        })
                        .unwrap_or_default();
                    set_text(
                        state.text,
                        &format!(
                            "The device \"{}\" joined the group.{replaced}

You can close this window.",
                            joined.name
                        ),
                    );
                }
                0
            }
            WM_CLOSE => {
                DestroyWindow(window);
                0
            }
            WM_DESTROY => {
                KillTimer(window, TIMER);
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}
