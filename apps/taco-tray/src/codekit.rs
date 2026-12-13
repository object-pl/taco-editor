//! The window of "Create a group on this device": it shows the 12 words of the recovery code of the
//! new group once and creates the group only when the person says the words are written down, so
//! that no group exists whose code nobody saw. Only the code removes a device (docs/security.md).
//!
//! The words are drawn as text without an accessibility node: a screen reader, an automation tool
//! or a program that reads the accessibility tree does not get them unless the person asks for it
//! with "Read the words aloud". There is no copy button; the clipboard is read by other programs.
//!
//! Like the pairing window, it is a process of its own: `taco-tray code-window --group-dir DIR`.
//! The tray waits for it on a thread of its own and starts the node once `group.state` appears.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;

use taco_identity::RecoveryCode;
use taco_node_runner::log::Logger;
use taco_pair::identity::GroupDir;
use taco_platform::UiShell;
use taco_platform_winit::{Options, WindowIcon};
use taco_ui::widgets::{ButtonKind, button, default_keymap};
use taco_ui::{Access, Cx, Element, Id, Role, Theme, ThemeExt, Ui, div, text};

use crate::icon;

/// The argument that makes the program show this window instead of running the tray.
pub const ARGUMENT: &str = "code-window";

/// Starts the window as a process of its own and waits until it is closed. True when the group was
/// created.
pub fn run_in_process(group_dir: &Path, log: &Logger) -> bool {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            log.say(format!("tray: the window of the recovery code cannot be found: {e}"));
            return false;
        }
    };
    match std::process::Command::new(exe).arg(ARGUMENT).arg("--group-dir").arg(group_dir).status() {
        Ok(status) => status.success(),
        Err(e) => {
            log.say(format!("tray: the window of the recovery code did not start: {e}"));
            false
        }
    }
}

struct State {
    dir: PathBuf,
    code: RecoveryCode,
    /// The person asked for the words in the accessibility tree.
    aloud: bool,
    error: Option<String>,
    log: Logger,
}

impl State {
    /// "I have written the words down": the group is created from the code shown.
    fn confirm(&mut self) -> bool {
        match GroupDir::new(&self.dir).create_group_from(
            &self.code,
            &taco_pair::naming::device_name(),
            taco_pair::machine::hint,
        ) {
            Ok(()) => {
                self.log.say("tray: group created here; the recovery code was shown once and is stored nowhere");
                true
            }
            Err(e) => {
                self.log.say(format!("tray: the group was not created: {e}"));
                self.error = Some(format!("The group was not created: {e}"));
                false
            }
        }
    }
}

type Shared = Rc<RefCell<State>>;

/// The words, numbered, in three rows of four. Bare text has no accessibility node; the group that
/// holds them carries the words as its value only when the person asked for it.
pub fn words_block(t: &Theme, code: &RecoveryCode, aloud: bool) -> Element {
    let words = code.words();
    let mut access = Access::new(Role::Group).label("Recovery code, 12 words");
    if aloud {
        let spoken: Vec<String> = words.iter().enumerate().map(|(i, w)| format!("{} {w}", i + 1)).collect();
        access = access.value(spoken.join(", "));
    } else {
        access = access.description("The words are shown on the screen only. Read the words aloud puts them here.");
    }
    let mut block = div().col().gap(6.0).access(access);
    for row in words.chunks(4).enumerate() {
        let (r, chunk) = row;
        let mut line = div().row().gap(16.0);
        for (i, word) in chunk.iter().enumerate() {
            let n = r * 4 + i + 1;
            // The number is no secret; the word is drawn a letter to a run (`taco_ui::letters`).
            let style = t.code_text().line_height(18.0);
            line = line.child(
                div()
                    .row()
                    .w(110.0)
                    .child(text(format!("{n:>2}. "), style.clone(), t.text))
                    .child(taco_ui::letters(word, style, t.text)),
            );
        }
        block = block.child(line);
    }
    block
}

fn view(cx: &mut Cx, shared: &Shared) -> Element {
    let t = cx.theme.clone();
    let s = shared.borrow();
    let line = |s: &str| text(s, t.ui_text(), t.text).wrapped();
    let muted = |s: &str| text(s, t.ui_text(), t.text_muted).wrapped();
    let mut body = div().col().gap(12.0).p(20.0).w_full().h_full().bg(t.paper);
    body = body.child(text("Recovery code of the new group", t.ui_text().weight(600), t.text));
    body = body.child(line(
        "Write these 12 words on paper and keep them away from the devices of the group. Only the code removes a \
         device, for example a stolen laptop. Taco stores it nowhere and shows it only now.",
    ));
    body = body.child(words_block(&t, &s.code, s.aloud));
    body = body.child(muted("The group is created when you confirm. Closing the window creates nothing."));
    if let Some(e) = &s.error {
        body = body.child(text(e, t.ui_text().weight(600), t.text).wrapped());
    }
    let mut buttons: Vec<Element> = Vec::new();
    let on_confirm = shared.clone();
    buttons.push(button(
        cx,
        Id::new("code-written"),
        "I have written the words down",
        ButtonKind::Primary,
        move |_| {
            if on_confirm.borrow_mut().confirm() {
                std::process::exit(0);
            }
        },
    ));
    let on_aloud = shared.clone();
    let aloud_label = if s.aloud { "Hide the words from screen readers" } else { "Read the words aloud" };
    buttons.push(button(cx, Id::new("code-aloud"), aloud_label, ButtonKind::Secondary, move |_| {
        let mut s = on_aloud.borrow_mut();
        s.aloud = !s.aloud;
    }));
    buttons.push(button(cx, Id::new("code-cancel"), "Cancel", ButtonKind::Ghost, |_| std::process::exit(1)));
    body.child(div().row().gap(8.0).children(buttons))
}

/// `taco-tray code-window --group-dir DIR`: shows a new code and creates the group on confirmation.
pub fn main(args: &[String]) -> ExitCode {
    let Some(dir) = args.windows(2).find(|w| w[0] == "--group-dir").map(|w| PathBuf::from(&w[1])) else {
        eprintln!("taco-tray: {ARGUMENT} needs --group-dir DIR");
        return ExitCode::from(2);
    };
    if GroupDir::new(&dir).has_group() {
        eprintln!("taco-tray: {} holds a group already", dir.display());
        return ExitCode::FAILURE;
    }
    let log = Logger::file(&dir.join("node.log")).unwrap_or_else(|_| Logger::stderr());
    let state = Rc::new(RefCell::new(State {
        dir,
        code: RecoveryCode::generate(),
        aloud: false,
        error: None,
        log: log.clone(),
    }));
    let ui = Ui::new(Cx::new(Theme::dark()), default_keymap(), "Taco: recovery code");
    let for_view = state.clone();
    let shell = UiShell::new(ui, move |cx| view(cx, &for_view));
    let window_icon =
        icon::tray_icon_at(64).ok().map(|i| WindowIcon { rgba: i.pixels, width: i.width, height: i.height });
    let options = Options {
        title: "Taco: recovery code".to_owned(),
        size: (560.0, 420.0),
        icon: window_icon,
        ..Options::default()
    };
    match taco_platform_desktop::run(shell, options) {
        // Closed without confirming: no group.
        Ok(()) => ExitCode::FAILURE,
        Err(e) => {
            log.say(format!("tray: the window of the recovery code failed: {e}"));
            eprintln!("taco-tray: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-tray-codekit-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn the_group_is_created_from_the_code_shown_and_only_on_confirmation() {
        let dir = temp("confirm");
        let code = RecoveryCode::from_entropy([7; 16]);
        let group = code.key().id();
        let mut state = State { dir: dir.clone(), code, aloud: false, error: None, log: Logger::silent() };
        assert!(!GroupDir::new(&dir).has_group(), "nothing before the confirmation");
        assert!(state.confirm());
        let made = GroupDir::new(&dir).read_state().unwrap();
        assert_eq!(made.group(), group, "the group is the one of the words shown");
        // A second confirmation does not replace the group.
        assert!(!state.confirm());
        assert!(state.error.as_deref().unwrap_or_default().contains("already"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The accessibility tree of one frame of the words, as text.
    fn tree_of(aloud: bool) -> String {
        let code = RecoveryCode::from_entropy([0; 16]);
        let mut ui = Ui::new(Cx::new(Theme::dark()), default_keymap(), "test");
        ui.set_viewport(560.0, 420.0, 1.0);
        ui.frame(0.0, &mut |cx| {
            let t = cx.theme.clone();
            div().w_full().h_full().child(words_block(&t, &code, aloud))
        });
        format!("{:?}", ui.accessibility_update())
    }

    #[test]
    fn the_words_reach_the_accessibility_tree_only_when_asked() {
        let quiet = tree_of(false);
        assert!(quiet.contains("Recovery code, 12 words"), "{quiet}");
        assert!(!quiet.contains("abandon"), "{quiet}");
        let aloud = tree_of(true);
        assert!(aloud.contains("1 abandon") && aloud.contains("12 about"), "{aloud}");
    }

    #[test]
    fn the_group_directory_is_a_required_argument() {
        assert_eq!(main(&[]), ExitCode::from(2));
    }
}
