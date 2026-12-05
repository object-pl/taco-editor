//! The window of "Pair a device", drawn with the Object kit like the dialogs of the editor and the
//! same on every desktop system: the QR code of the pairing code, the code as text, a button that
//! copies it, and the question that asks whether a device that looks like an earlier member
//! replaces that entry.
//!
//! The window is a process of its own, `taco-tray pair-window --group-dir DIR`: a program can open
//! a winit event loop once, and the tray may show the window many times. The process starts the
//! pairing listener itself, which is what the editor does as well (a device that pairs is in the
//! group of the folder, and the node takes the new `group.state` over from disk). Closing the
//! window ends the process and with it the listener.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

use taco_node_runner::log::Logger;
use taco_pair::pair::{self, Joined, PairHost, ReplaceQuestion};
use taco_platform::UiShell;
use taco_platform_winit::{Options, WindowIcon};
use taco_render::{Image, Rect};
use taco_ui::widgets::{ButtonKind, button, default_keymap};
use taco_ui::{Access, Cx, Element, Id, Role, Theme, ThemeExt, Ui, canvas, div, text};

use crate::{icon, pairing};

/// The argument that makes the program show this window instead of running the tray.
pub const ARGUMENT: &str = "pair-window";

const WIDTH: f32 = 520.0;
/// Characters of the code per line of the window.
const CODE_LINE: usize = 44;

/// Starts the window as a process of its own and waits until it is closed. For the thread of the
/// tray that shows "Pair a device". False when the window could not be shown.
pub fn run_in_process(group_dir: &Path, log: &Logger) -> bool {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            log.say(format!("tray: the pairing window cannot be found: {e}"));
            return false;
        }
    };
    match std::process::Command::new(exe).arg(ARGUMENT).arg("--group-dir").arg(group_dir).status() {
        Ok(status) if status.success() => true,
        Ok(status) => {
            log.say(format!("tray: the pairing window ended with {status}"));
            false
        }
        Err(e) => {
            log.say(format!("tray: the pairing window did not start: {e}"));
            false
        }
    }
}

struct State {
    host: PairHost,
    code: String,
    qr: Option<Image>,
    minutes: u64,
    /// "Copy code" was pressed and the services of the next frame write the clipboard.
    copy_wanted: bool,
    copied: bool,
    joined: Option<Joined>,
    question: Option<ReplaceQuestion>,
    log: Logger,
}

type Shared = Rc<RefCell<State>>;

impl State {
    /// Picks up what the listener has to say: a question to answer, or the device that joined.
    fn poll(&mut self) {
        if self.joined.is_none()
            && self.question.is_none()
            && let Some(q) = self.host.question()
        {
            self.log.say(format!(
                "tray: device {} looks like `{}`, which was in the group before; asking",
                q.new_device.short(),
                q.old.name
            ));
            self.question = Some(q);
        }
        if self.joined.is_none()
            && let Some(j) = self.host.joined()
        {
            self.log.say(format!("tray: device {} joined the group as `{}`", j.device.short(), j.name));
            self.question = None;
            self.joined = Some(j);
        }
    }

    fn answer(&mut self, replace: bool) {
        self.host.answer(replace);
        self.question = None;
        self.log.say(if replace {
            "tray: the old entry is replaced"
        } else {
            "tray: the device is added as a new one"
        });
    }
}

/// The QR code as an image: six pixels per module and a quiet zone of four modules.
fn qr_image(matrix: &taco_pair::QrMatrix) -> Option<Image> {
    let (side, pixels) = pairing::qr_pixels(matrix, 6);
    let rgba: Vec<u8> = pixels.iter().flat_map(|&p| [(p >> 16) as u8, (p >> 8) as u8, p as u8, 255]).collect();
    Image::from_rgba(side as u32, side as u32, rgba).ok()
}

/// The content of the window for the state it is in.
fn view(cx: &mut Cx, shared: &Shared) -> Element {
    let t = cx.theme.clone();
    let now = cx.now();
    cx.request_frame_at(now + 0.3);
    let mut s = shared.borrow_mut();
    s.poll();
    let line = |s: String| text(&s, t.ui_text(), t.text).wrapped();
    let muted = |s: String| text(&s, t.ui_text(), t.text_muted).wrapped();
    let mut body = div().col().gap(12.0).p(20.0).w_full().h_full().bg(t.paper);
    body = body.child(text("Pair a device", t.ui_text().weight(600), t.text));
    let mut buttons: Vec<Element> = Vec::new();
    if let Some(j) = &s.joined {
        let mut said = format!("Device {} joined the group as \"{}\".", j.device.short(), j.name);
        if let Some(old) = &j.replaced {
            said.push_str(&format!(" It replaced \"{}\", whose key is revoked.", old.name));
        }
        body = body.child(line(said)).child(muted("The window can be closed.".into()));
    } else if let Some(q) = &s.question {
        body = body.child(line(format!("This looks like \"{}\", which was in the group before.", q.old.name))).child(
            muted(format!(
                "The device that joins is called \"{}\" and is on the same machine. Replace revokes the old key and \
                 keeps the name \"{}\". Add as new device keeps both.",
                q.new_name, q.old.name
            )),
        );
        let on_replace = shared.clone();
        buttons.push(button(cx, Id::new("pair-replace"), "Replace", ButtonKind::Primary, move |_| {
            on_replace.borrow_mut().answer(true);
        }));
        let on_add = shared.clone();
        buttons.push(button(cx, Id::new("pair-add-new"), "Add as new device", ButtonKind::Secondary, move |_| {
            on_add.borrow_mut().answer(false);
        }));
    } else {
        body = body.child(muted(format!(
            "On the other device choose Join a group, then scan the QR code or type the code. The code works once \
             and for {} minutes.",
            s.minutes
        )));
        if let Some(image) = s.qr.clone() {
            body = body.child(
                canvas(move |rect: Rect, scene, _| scene.image(rect, &image))
                    .size(216.0, 216.0)
                    .no_shrink()
                    .self_center()
                    .access(Access::new(Role::Image).label("Pairing QR code")),
            );
        }
        let mut block =
            div().col().gap(2.0).access(Access::new(Role::Group).label("Pairing code").value(s.code.clone()));
        let chars: Vec<char> = s.code.chars().collect();
        for chunk in chars.chunks(CODE_LINE) {
            block = block.child(text(chunk.iter().collect::<String>(), t.code_text().line_height(16.0), t.text));
        }
        body = body.child(block);
        let label = if s.copied { "Copied" } else { "Copy code" };
        let on_copy = shared.clone();
        buttons.push(button(cx, Id::new("pair-copy"), label, ButtonKind::Secondary, move |_| {
            on_copy.borrow_mut().copy_wanted = true;
        }));
    }
    let kind = if s.joined.is_some() { ButtonKind::Primary } else { ButtonKind::Ghost };
    buttons.push(button(cx, Id::new("pair-close"), "Close", kind, |_| std::process::exit(0)));
    body.child(div().row().gap(8.0).children(buttons))
}

/// `taco-tray pair-window --group-dir DIR`: starts the pairing and shows its window.
pub fn main(args: &[String]) -> ExitCode {
    let Some(dir) = args.windows(2).find(|w| w[0] == "--group-dir").map(|w| PathBuf::from(&w[1])) else {
        eprintln!("taco-tray: {ARGUMENT} needs --group-dir DIR");
        return ExitCode::from(2);
    };
    let log = Logger::file(&dir.join("node.log")).unwrap_or_else(|_| Logger::stderr());
    let (host, created) =
        match pairing::start_pairing(&dir, &taco_pair::naming::device_name(), pair::lan_address(), pair::CODE_TTL_SECS)
        {
            Ok(r) => r,
            Err(e) => {
                log.say(format!("tray: pairing did not start: {e}"));
                eprintln!("taco-tray: pairing did not start: {e}");
                return ExitCode::FAILURE;
            }
        };
    if created {
        log.say("tray: group created for pairing");
    }
    host.ask_to_replace(true);
    log.say("tray: pairing code shown (never logged); it works once for 5 minutes");
    let state = Rc::new(RefCell::new(State {
        qr: host.qr().and_then(qr_image),
        code: host.code().to_owned(),
        minutes: pair::CODE_TTL_SECS / 60,
        host,
        copy_wanted: true,
        copied: false,
        joined: None,
        question: None,
        log: log.clone(),
    }));
    let ui = Ui::new(Cx::new(Theme::dark()), default_keymap(), "Taco: pair a device");
    let for_view = state.clone();
    let for_services = state.clone();
    let shell = UiShell::new(ui, move |cx| view(cx, &for_view)).with_services(move |_, platform| {
        let mut s = for_services.borrow_mut();
        if std::mem::take(&mut s.copy_wanted) {
            let code = s.code.clone();
            s.copied = match platform.clipboard().set_text(&code) {
                Ok(()) => true,
                Err(e) => {
                    s.log.say(format!("tray: the clipboard did not take the code: {e}"));
                    false
                }
            };
        }
    });
    let window_icon =
        icon::tray_icon_at(64).ok().map(|i| WindowIcon { rgba: i.pixels, width: i.width, height: i.height });
    let options = Options {
        title: "Taco: pair a device".to_owned(),
        size: (f64::from(WIDTH), 500.0),
        icon: window_icon,
        ..Options::default()
    };
    match taco_platform_windows::run(shell, options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log.say(format!("tray: the pairing window failed: {e}"));
            eprintln!("taco-tray: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-tray-pairkit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn state_for(dir: &Path) -> State {
        let (host, _) = pairing::start_pairing(dir, "desk", IpAddr::V4(Ipv4Addr::LOCALHOST), 60).unwrap();
        host.ask_to_replace(true);
        State {
            qr: host.qr().and_then(qr_image),
            code: host.code().to_owned(),
            minutes: 1,
            host,
            copy_wanted: true,
            copied: false,
            joined: None,
            question: None,
            log: Logger::silent(),
        }
    }

    #[test]
    fn the_window_has_a_code_and_a_qr_image_and_learns_of_the_device_that_joins() {
        let (node, other) = (temp("node"), temp("other"));
        let mut state = state_for(&node);
        assert!(state.code.starts_with("taco-pair:"));
        assert!(state.qr.is_some());
        state.poll();
        assert!(state.joined.is_none());
        let code = state.code.clone();
        let joiner = std::thread::spawn({
            let other = other.clone();
            move || pairing::join_group(&other, &code, "tablet")
        });
        for _ in 0..200 {
            state.poll();
            if state.joined.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(joiner.join().unwrap(), Ok(2));
        let joined = state.joined.as_ref().expect("the listener reported the device");
        assert_eq!(joined.name, "tablet");
        for d in [node, other] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    #[test]
    fn the_group_directory_is_a_required_argument() {
        assert_eq!(main(&[]), ExitCode::from(2));
    }
}
