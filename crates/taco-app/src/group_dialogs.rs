//! The two dialogs of the recovery code (docs/security.md, "Interface"): "Recovery code of the new
//! group", which shows the 12 words before "Pair a device" creates a group, and "Remove a device from
//! the group", which signs the next member list with the code the person types.
//!
//! The words of a new code are drawn as bare text, which has no accessibility node: a screen reader,
//! an automation tool or a program that reads the tree gets them only after "Read the words aloud",
//! as the value of the group that holds them. There is no copy button.
//!
//! A typed code lives in a [`SecretText`]: a buffer of 256 bytes allocated once and overwritten when
//! it is cleared and when it is dropped, with no undo history and no copy or cut out of it. Its text
//! is never in the accessibility tree; the field has its name, the password role and how many words
//! are recognized. The key is derived and used on a thread of its own, with the member list it signs.

use std::sync::mpsc::{self, Receiver};

use zeroize::{Zeroize, Zeroizing};

use taco_identity::{CodeError, DeviceId, GroupId, GroupState, RecoveryCode};
use taco_ui::widgets::{ButtonKind, button, toggle};
use taco_ui::{Access, Cx, Element, Entity, Id, Role, TextInput, Theme, div, text};

use crate::app::{App, Msg, Queue, send};
use crate::identity::{GroupDir, device_name};
use crate::session_app::{Dialog, SessionAction};

/// Bytes a typed code may take. Twelve words of at most eight letters and the spaces between them
/// take 107; the rest leaves room for extra spaces and a word typed wrong before it is deleted.
pub const SECRET_CAPACITY: usize = 256;
/// A device that has not heard the group for longer than this is warned that a list signed now may
/// miss devices added elsewhere.
pub const STALE_AFTER_SECS: u64 = 7 * 24 * 3600;

/// Text typed into a field of the recovery code. The buffer is allocated once with
/// [`SECRET_CAPACITY`] bytes and never grows, so no copy is left in freed memory; it is overwritten
/// when it is cleared and when it is dropped.
pub struct SecretText {
    text: Zeroizing<String>,
    /// The group the code is checked against while it is typed; `None` for a field of one word.
    group: Option<GroupId>,
    /// Words typed so far, as [`RecoveryCode::check_partial`] counts them.
    pub words: usize,
    /// The first thing wrong with the words so far.
    pub problem: Option<CodeError>,
}

impl SecretText {
    pub fn new(group: Option<GroupId>) -> SecretText {
        SecretText { text: Zeroizing::new(String::with_capacity(SECRET_CAPACITY)), group, words: 0, problem: None }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Appends typed or pasted text; white space of any kind is one space, other control characters
    /// are dropped, and what does not fit the buffer is refused.
    pub fn push(&mut self, typed: &str) {
        for c in typed.chars() {
            let c = if c.is_whitespace() { ' ' } else { c };
            if c.is_control() {
                continue;
            }
            if self.text.len() + c.len_utf8() > SECRET_CAPACITY {
                break;
            }
            self.text.push(c);
        }
        self.checked();
    }

    /// Deletes the last character. The bytes it took stay in the spare capacity until the buffer is
    /// cleared or dropped, which overwrites the whole capacity.
    pub fn backspace(&mut self) {
        self.text.pop();
        self.checked();
    }

    /// Overwrites the text; the buffer keeps its capacity.
    pub fn clear(&mut self) {
        self.text.zeroize();
        self.checked();
    }

    fn checked(&mut self) {
        (self.words, self.problem) = match &self.group {
            Some(group) => RecoveryCode::check_partial(&self.text, group),
            None => (self.text.split_whitespace().count(), None),
        };
    }

    /// Twelve words that make the code of the group.
    pub fn complete(&self) -> bool {
        self.words == taco_identity::recovery::WORDS && self.problem.is_none()
    }
}

/// What the dialog says about the words typed so far, for the field's description and the line under it.
pub fn code_progress(s: &SecretText) -> String {
    match &s.problem {
        Some(CodeError::OtherGroup) => "This is not the recovery code of this group.".to_owned(),
        Some(CodeError::Checksum) => "A word is wrong: the code does not check out.".to_owned(),
        Some(CodeError::UnknownWord(n)) => format!("Word {n} is not on the list of recovery words."),
        Some(CodeError::WordCount(n)) => format!("The code has 12 words; {n} are typed."),
        Some(CodeError::Numbering(n)) => {
            format!("The number before word {n} is not {n}: a word is missing, doubled or out of order.")
        }
        None if s.words == 1 => "1 of 12 words recognized.".to_owned(),
        None => format!("{} of 12 words recognized.", s.words.min(12)),
    }
}

/// A field for words of the recovery code. It takes typed text, Backspace, a soft keyboard's
/// corrections and a paste; it has no selection, no undo, and copy and cut do nothing. `masked`
/// draws each letter as a dot and keeps the spaces, so the words can be counted. The text is never
/// in the accessibility tree: the node has `label`, the password role and `description`.
#[allow(clippy::too_many_arguments)]
pub fn secret_field(
    cx: &Cx,
    id: Id,
    label: &str,
    field: Entity<SecretText>,
    masked: bool,
    description: Option<String>,
    queue: Entity<Queue>,
    submit: SessionAction,
) -> Element {
    let t = cx.theme.clone();
    // Masked, the dots and spaces are no secret. Shown, the letters are drawn from the borrowed
    // buffer one to a run (`taco_ui::letters`), so no word is copied into the frame.
    let shown: Option<Element> = cx.read(&field, |s| {
        if s.text().is_empty() {
            None
        } else if masked {
            let dots: String = s.text().chars().map(|c| if c == ' ' { ' ' } else { '•' }).collect();
            Some(text(&dots, t.code_text(), t.text).wrapped())
        } else {
            Some(taco_ui::letters(s.text(), t.code_text(), t.text))
        }
    });
    let focused = cx.is_focused(id);
    let mut line = div().row().items_center().gap(1.0).grow(1.0);
    if let Some(shown) = shown {
        line = line.child(shown);
    }
    if focused {
        line = line.child(div().w(1.0).h(16.0).no_shrink().bg(t.text));
    }
    let mut access = Access::new(Role::PasswordInput).label(label);
    if let Some(d) = description {
        access = access.description(d);
    }
    let edit = move |cx: &mut Cx, f: &dyn Fn(&mut SecretText)| {
        cx.update(&field, |s, _| f(s));
        cx.notify();
    };
    div()
        .id(id)
        .focusable()
        .key_context("Input")
        .row()
        .items_center()
        .min_h(t.control_height())
        .w_full()
        .px(8.0)
        .py(4.0)
        .bg(t.paper)
        .border(t.line_strong)
        .focus_ring(t.focus)
        .child(line)
        .on_click(move |cx, _| cx.request_focus(id))
        .on_text(move |cx, input| match input {
            TextInput::Insert(typed) => edit(cx, &|s| s.push(typed)),
            TextInput::DeleteLeft(n) => edit(cx, &|s| {
                for _ in 0..*n {
                    s.backspace();
                }
            }),
            // A composition in progress is not kept: only committed text reaches the buffer.
            TextInput::Preedit(_) => {}
        })
        .on_action("input::backspace", move |cx| edit(cx, &|s| s.backspace()))
        .on_action("input::paste", move |cx| {
            // The clipboard's text is copied once into a buffer that is overwritten when dropped.
            let pasted = Zeroizing::new(cx.clipboard().to_owned());
            edit(cx, &|s| s.push(&pasted));
        })
        // Nothing leaves the field: copy and cut are taken here, so that no other handler gets them.
        .on_action("input::copy", |_| {})
        .on_action("input::cut", |_| {})
        .on_action("input::submit", move |cx| send(cx, queue, Msg::Session(submit)))
        .on_action("input::escape", move |cx| send(cx, queue, Msg::Session(SessionAction::Close)))
        .access(access)
}

/// A check box with its label, as the other dialogs of the editor draw one. A box that cannot be
/// changed (`enabled` false) is drawn faded and is disabled in the tree.
pub fn check_box(
    cx: &Cx,
    id: Id,
    label: &str,
    checked: bool,
    enabled: bool,
    queue: Entity<Queue>,
    on_toggle: Msg,
) -> Element {
    let t = cx.theme.clone();
    let fill = if checked { if enabled { t.accent } else { t.text_muted } } else { t.paper };
    let mark = div()
        .row()
        .items_center()
        .justify_center()
        .w(16.0)
        .h(16.0)
        .no_shrink()
        .bg(fill)
        .border(if checked { fill } else { t.line_strong })
        .children(checked.then(|| crate::icons::icon_sized(crate::icons::Icon::Check, t.on_accent, 11.0)));
    let mut access = Access::new(Role::CheckBox).label(label).toggled(checked);
    let row = div()
        .id(id)
        .row()
        .items_center()
        .gap(8.0)
        .px(4.0)
        .py(4.0)
        .child(mark)
        .child(text(label, t.ui_text(), if enabled { t.text } else { t.text_muted }).wrapped());
    if !enabled {
        access = access.disabled();
        return row.access(access);
    }
    let (on_click, on_press) = (on_toggle.clone(), on_toggle);
    row.focusable()
        .key_context("Button")
        .hover_bg(t.hover)
        .focus_ring(t.focus)
        .on_click(move |cx, _| send(cx, queue, on_click.clone()))
        .on_action("button::press", move |cx| send(cx, queue, on_press.clone()))
        .access(access)
}

/// A button that cannot be pressed yet: drawn faded, disabled in the tree, not in the tab order.
pub fn inactive_button(cx: &Cx, id: Id, label: &str) -> Element {
    let t = &cx.theme;
    div()
        .id(id)
        .row()
        .items_center()
        .justify_center()
        .h(t.control_height())
        .px(8.0)
        .no_shrink()
        .border(t.disabled)
        .child(text(label, t.ui_text(), t.disabled))
        .access(Access::new(Role::Button).label(label).disabled())
}

/// The words, numbered, in three rows of four. Bare text has no accessibility node; the group that
/// holds them carries the words as its value only when the person asked for it (as in the tray).
pub fn words_block(t: &Theme, code: &RecoveryCode, aloud: bool) -> Element {
    let words = code.words();
    let mut access = Access::new(Role::Group).label("Recovery code, 12 words");
    if aloud {
        let spoken: Vec<String> = words.iter().enumerate().map(|(i, w)| format!("{} {w}", i + 1)).collect();
        access = access.value(spoken.join(", "));
    } else {
        access = access.description("The words are shown on the screen only. Read the words aloud puts them here.");
    }
    let mut block = div().col().gap(6.0).p(10.0).bg(t.raised).border(t.line).access(access);
    for (r, chunk) in words.chunks(4).enumerate() {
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

/// Two different word positions (0-based, in order) for the check that the words were written down.
/// The check proves that the words were copied, not who copied them, so the standard library's
/// per-process random hash keys are enough; no generator of keys is involved.
pub fn pick_two() -> [usize; 2] {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let v = h.finish();
    let first = (v % 12) as usize;
    let other = ((v >> 16) % 11) as usize;
    let second = if other >= first { other + 1 } else { other };
    [first.min(second), first.max(second)]
}

/// "Recovery code of the new group": a code made when the dialog opens and kept only in it.
pub struct CreateGroupDialog {
    code: RecoveryCode,
    /// The person asked for the words in the accessibility tree.
    pub aloud: bool,
    /// "I have written the 12 words down" is ticked.
    pub written: bool,
    /// The positions (0-based) of the two words typed back.
    pub ask: [usize; 2],
    pub answers: [Entity<SecretText>; 2],
    /// The group is being created on a thread; the code comes back with the answer.
    pub pending: Option<Receiver<(RecoveryCode, Result<(), String>)>>,
    pub error: Option<String>,
}

impl CreateGroupDialog {
    /// Both words typed back match the code, without regard to case and the spaces around them.
    fn words_match(&self, cx: &Cx) -> bool {
        let words = self.code.words();
        self.ask
            .iter()
            .zip(&self.answers)
            .all(|(i, field)| cx.read(field, |s| s.text().trim().eq_ignore_ascii_case(words[*i])))
    }

    fn can_create(&self, cx: &Cx) -> bool {
        self.written && self.pending.is_none() && self.words_match(cx)
    }
}

/// Why a device is in the list of the remove dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoveReason {
    /// The device selected in the Group panel. It stays ticked.
    Selected,
    /// Every device that added it leaves: it goes with them unless the person unticks it.
    AddedByLeaving,
    /// Added by an `Add` since the newest list signed with the code: shown so that it can go in the
    /// same step; unticked at first.
    AddedSinceList,
}

pub struct RemoveEntry {
    pub id: DeviceId,
    pub name: String,
    /// The id, the devices that added it and the last contact, in words.
    pub detail: String,
    pub reason: RemoveReason,
    pub ticked: bool,
}

/// "Remove a device from the group".
pub struct RemoveDialog {
    pub entries: Vec<RemoveEntry>,
    /// The group state as the dialog read it from the folder; the list is signed on a copy of it.
    pub state: GroupState,
    /// Unix seconds of the last time the node heard another member, from the folder.
    pub last_seen: Option<u64>,
    pub code: Entity<SecretText>,
    /// "Show the words": the field draws the letters instead of dots.
    pub show: bool,
    pub pending: Option<Receiver<Result<Vec<String>, String>>>,
    pub error: Option<String>,
}

impl RemoveDialog {
    pub fn targets(&self) -> Vec<DeviceId> {
        self.entries.iter().filter(|e| e.ticked).map(|e| e.id).collect()
    }

    /// The warning about a device that has not heard the group lately, if it applies at `now`.
    pub fn stale_warning(&self, now: u64) -> Option<String> {
        const MISS: &str = "A list signed now may miss devices added elsewhere since.";
        match self.last_seen {
            None => Some(format!("This device has not heard another device of the group yet. {MISS}")),
            Some(at) if now.saturating_sub(at) > STALE_AFTER_SECS => {
                let d = crate::chat_time::LocalDateTime::from_unix_local(at);
                Some(format!("This device last heard the group on {:04}-{:02}-{:02}. {MISS}", d.year, d.month, d.day))
            }
            Some(_) => None,
        }
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

impl App {
    // ---- creating a group ----

    /// Opens "Recovery code of the new group" with a code made now. Nothing is written until the
    /// person confirms.
    pub(crate) fn open_create_group_dialog(&mut self, cx: &mut Cx) {
        let answers = [cx.new_entity(SecretText::new(None)), cx.new_entity(SecretText::new(None))];
        self.dialog = Some(Dialog::CreateGroup(Box::new(CreateGroupDialog {
            code: RecoveryCode::generate(),
            aloud: false,
            written: false,
            ask: pick_two(),
            answers,
            pending: None,
            error: None,
        })));
        // A screen reader user meets the way to hear the words first.
        cx.request_focus(Id::new("code-aloud"));
        cx.notify();
    }

    pub(crate) fn toggle_code_aloud(&mut self, cx: &mut Cx) {
        if let Some(Dialog::CreateGroup(c)) = &mut self.dialog {
            c.aloud = !c.aloud;
            cx.notify();
        }
    }

    pub(crate) fn toggle_code_written(&mut self, cx: &mut Cx) {
        if let Some(Dialog::CreateGroup(c)) = &mut self.dialog {
            c.written = !c.written;
            cx.notify();
        }
    }

    /// Creates the group of the code shown, on a thread: the device key may be made and the folder's
    /// writer lock waited for. `pump_group_dialogs` reads the answer.
    pub(crate) fn confirm_create_group(&mut self, cx: &mut Cx) {
        let Some(dir) = self.host.identity.clone() else { return };
        let Some(Dialog::CreateGroup(c)) = &mut self.dialog else { return };
        if !c.can_create(cx) {
            return;
        }
        // The code goes to the thread and comes back with the answer, so a failure can be retried.
        let code = std::mem::replace(&mut c.code, RecoveryCode::from_entropy([0; 16]));
        let (tx, rx) = mpsc::channel();
        c.pending = Some(rx);
        c.error = None;
        let name = device_name();
        std::thread::spawn(move || {
            let result =
                GroupDir::new(dir).create_group_from(&code, &name, taco_pair::machine::hint).map_err(|e| e.to_string());
            let _ = tx.send((code, result));
        });
        cx.notify();
    }

    // ---- removing devices ----

    /// "Remove from group..." for the device selected in the group panel: reads `group.state` (a
    /// small file) and lists the devices that would go with it.
    pub(crate) fn open_remove_dialog(&mut self, cx: &mut Cx) {
        if self.group_connector().is_none() || self.group_size().is_none() {
            self.say("This device is not in a group, so there is no device to remove");
            return;
        }
        let Some(d) = self.selected_device(cx) else {
            self.say("Select another device in the Group panel first");
            return;
        };
        if d.this {
            self.say("This device is not removed, it leaves: use Leave this group");
            return;
        }
        let Some(folder) = self.host.identity.clone() else {
            self.say(
                "This device takes no recovery code (a browser): remove the device from the editor or with \
                 taco-node group remove on a device of the group",
            );
            return;
        };
        let dir = GroupDir::new(folder);
        let state = match dir.read_state() {
            Ok(s) => s,
            Err(e) => {
                self.say(format!("The device list of this group cannot be read: {e}"));
                return;
            }
        };
        let target = d.device.parse::<DeviceId>().ok().filter(|id| state.admits(id));
        let Some(target) = target else {
            self.say(format!("{} is not in the device list of this group, so it cannot be removed", d.name));
            return;
        };
        let me = self.own_device_id();
        let mut entries = vec![self.remove_entry(&state, target, RemoveReason::Selected)];
        // This device stays, and so do the devices it links to (review 2, point 13).
        let keep: Vec<DeviceId> = me.into_iter().collect();
        for id in state.descendants_keeping(&[target], &keep) {
            entries.push(self.remove_entry(&state, id, RemoveReason::AddedByLeaving));
        }
        for id in state.added_since_list() {
            if Some(id) != me && !entries.iter().any(|e| e.id == id) {
                entries.push(self.remove_entry(&state, id, RemoveReason::AddedSinceList));
            }
        }
        let code = cx.new_entity(SecretText::new(Some(state.group())));
        self.dialog = Some(Dialog::Remove(Box::new(RemoveDialog {
            entries,
            state,
            last_seen: dir.last_seen(),
            code,
            show: false,
            pending: None,
            error: None,
        })));
        cx.request_focus(Id::new("remove-code"));
        cx.notify();
    }

    /// This device's id: from the loaded identity, else from the panel's list.
    fn own_device_id(&self) -> Option<DeviceId> {
        if let Some(i) = &self.identity {
            return Some(i.device_id());
        }
        let view = self.group.view.as_ref()?;
        view.devices.iter().find(|d| d.this).and_then(|d| d.device.parse().ok())
    }

    fn remove_entry(&self, state: &GroupState, id: DeviceId, reason: RemoveReason) -> RemoveEntry {
        let name = state.name_of(&id).unwrap_or_else(|| id.short());
        let mut detail = format!("id {}", id.short());
        if let Some(member) = state.member(&id) {
            let by: Vec<String> =
                member.added_by.iter().map(|a| state.name_of(a).unwrap_or_else(|| a.short())).collect();
            if !by.is_empty() {
                detail.push_str(&format!(", added by {}", by.join(", ")));
            }
        }
        let hex = id.to_hex();
        let seen = self.group.view.as_ref().and_then(|v| v.devices.iter().find(|d| d.device == hex)).map(|d| {
            if d.online {
                "online now".to_owned()
            } else {
                match d.last_seen_secs {
                    Some(s) => format!("last seen {}", crate::group_panel::ago(s)),
                    None => "not seen since this device's node started".to_owned(),
                }
            }
        });
        if let Some(seen) = seen {
            detail.push_str(&format!(", {seen}"));
        }
        RemoveEntry { id, name, detail, reason, ticked: reason != RemoveReason::AddedSinceList }
    }

    pub(crate) fn toggle_remove_entry(&mut self, cx: &mut Cx, index: usize) {
        if let Some(Dialog::Remove(r)) = &mut self.dialog
            && r.pending.is_none()
            && let Some(e) = r.entries.get_mut(index)
            && e.reason != RemoveReason::Selected
        {
            e.ticked = !e.ticked;
            cx.notify();
        }
    }

    pub(crate) fn toggle_code_shown(&mut self, cx: &mut Cx) {
        if let Some(Dialog::Remove(r)) = &mut self.dialog {
            r.show = !r.show;
            cx.notify();
        }
    }

    /// Signs the next member list with the typed code and hands it to the node, on a thread of its
    /// own; `pump_group_dialogs` reads the answer. The field is cleared when the text has been taken.
    pub(crate) fn confirm_remove(&mut self, cx: &mut Cx) {
        let Some(connector) = self.group_connector() else { return };
        let Some(Dialog::Remove(r)) = &mut self.dialog else { return };
        if r.pending.is_some() || !cx.read(&r.code, |s| s.complete()) {
            return;
        }
        let targets = r.targets();
        if targets.is_empty() {
            return;
        }
        let typed = Zeroizing::new(cx.read(&r.code, |s| s.text().to_owned()));
        cx.update(&r.code, |s, _| s.clear());
        let mut state = r.state.clone();
        let (tx, rx) = mpsc::channel();
        r.pending = Some(rx);
        r.error = None;
        std::thread::spawn(move || {
            let _ = tx.send(sign_and_send(&mut state, typed, &targets, connector.as_ref()));
        });
        cx.notify();
    }

    /// Every frame: the answers of the threads of the two dialogs.
    pub(crate) fn pump_group_dialogs(&mut self, cx: &mut Cx) {
        let mut created = false;
        match &mut self.dialog {
            Some(Dialog::CreateGroup(c)) => {
                let Some(rx) = &c.pending else { return };
                match rx.try_recv() {
                    Ok((code, result)) => {
                        c.code = code;
                        c.pending = None;
                        match result {
                            Ok(()) => created = true,
                            Err(e) => c.error = Some(format!("The group was not created: {e}")),
                        }
                        cx.notify();
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        let at = cx.now() + 0.05;
                        cx.request_frame_at(at);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        // The thread is gone with the code: a new one is shown, nothing was created.
                        c.pending = None;
                        c.code = RecoveryCode::generate();
                        c.written = false;
                        c.error = Some("Creating the group stopped without an answer. A new code is shown.".into());
                        cx.notify();
                    }
                }
            }
            Some(Dialog::Remove(r)) => {
                let Some(rx) = &r.pending else { return };
                match rx.try_recv() {
                    Ok(Ok(names)) => {
                        let gone: Vec<(String, String)> =
                            r.entries.iter().filter(|e| e.ticked).map(|e| (e.id.to_hex(), e.name.clone())).collect();
                        let names = if names.is_empty() { gone.iter().map(|g| g.1.clone()).collect() } else { names };
                        self.close_dialog(cx);
                        for (hex, _) in &gone {
                            self.forget_device(hex);
                        }
                        let them = if names.len() == 1 { "it" } else { "them" };
                        self.say(format!(
                            "Removed {} from the group. The other devices refuse {them} once the new list reaches them",
                            names.join(", ")
                        ));
                    }
                    Ok(Err(e)) => {
                        r.pending = None;
                        r.error = Some(e);
                        cx.notify();
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        let at = cx.now() + 0.1;
                        cx.request_frame_at(at);
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        r.pending = None;
                        r.error = Some("Removing stopped without an answer".into());
                        cx.notify();
                    }
                }
            }
            _ => {}
        }
        if created {
            self.close_dialog(cx);
            self.identity = None;
            self.say("Created a device group with this device in it");
            // On to what the person asked for: the pairing code for the next device.
            self.open_pair_dialog(cx);
        }
    }

    // ---- the two dialogs on screen ----

    /// The body and buttons of "Recovery code of the new group".
    pub(crate) fn create_group_parts(
        &self,
        cx: &mut Cx,
        c: &CreateGroupDialog,
        mut body: Element,
        buttons: &mut Vec<Element>,
    ) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let line = |s: &str| text(s, t.ui_text(), t.text).wrapped().access(Access::new(Role::Label).label(s));
        let muted = |s: &str| text(s, t.ui_text(), t.text_muted).wrapped().access(Access::new(Role::Label).label(s));
        body = body.child(line(
            "Write these 12 words on paper and keep them away from the devices of the group. Only the code removes \
             a device, for example a stolen laptop. Taco stores it nowhere and shows it only now.",
        ));
        // While the group is created the code is on the thread that creates it; nothing stands in for it.
        if c.pending.is_none() {
            body = body.child(words_block(&t, &c.code, c.aloud));
        }
        let aloud = if c.aloud { "Hide the words from screen readers" } else { "Read the words aloud" };
        body =
            body.child(div().row().child(button(cx, Id::new("code-aloud"), aloud, ButtonKind::Secondary, move |cx| {
                send(cx, q, Msg::Session(SessionAction::CodeAloud))
            })));
        body = body.child(check_box(
            cx,
            Id::new("code-written"),
            "I have written the 12 words down",
            c.written,
            c.pending.is_none(),
            q,
            Msg::Session(SessionAction::CodeWritten),
        ));
        let [a, b] = c.ask;
        body = body.child(line(&format!("Type word {} and word {} of the code to check them.", a + 1, b + 1)));
        let mut fields = div().row().gap(12.0);
        for (i, field) in c.answers.iter().enumerate() {
            let label = format!("Word {}", c.ask[i] + 1);
            fields = fields.child(
                div().col().gap(4.0).grow(1.0).child(text(&label, t.label_text(), t.text_muted)).child(secret_field(
                    cx,
                    Id::new("code-word").with(i),
                    &label,
                    *field,
                    false,
                    None,
                    q,
                    SessionAction::CreateGroupConfirm,
                )),
            );
        }
        body = body.child(fields);
        body = body.child(muted("The group is created when you confirm. Cancel creates nothing."));
        let ready = c.can_create(cx);
        if c.pending.is_some() {
            body = body.child(status(&t, "Creating the group...", t.text_muted));
        } else if !ready {
            body = body.child(muted(&format!(
                "Create the group is available once the box is ticked and words {} and {} match.",
                a + 1,
                b + 1
            )));
        }
        if let Some(e) = &c.error {
            body = body.child(status(&t, e, t.note));
        }
        let create = Id::new("code-create");
        if ready {
            buttons.push(button(cx, create, "Create the group", ButtonKind::Primary, move |cx| {
                send(cx, q, Msg::Session(SessionAction::CreateGroupConfirm))
            }));
        } else {
            buttons.push(inactive_button(cx, create, "Create the group"));
        }
        buttons.push(button(cx, Id::new("session-close"), "Cancel", ButtonKind::Ghost, move |cx| {
            send(cx, q, Msg::Session(SessionAction::Close))
        }));
        body
    }

    /// The body and buttons of "Remove a device from the group".
    pub(crate) fn remove_parts(
        &self,
        cx: &mut Cx,
        r: &RemoveDialog,
        mut body: Element,
        buttons: &mut Vec<Element>,
    ) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let line = |s: &str| text(s, t.ui_text(), t.text).wrapped().access(Access::new(Role::Label).label(s));
        let muted = |s: &str| text(s, t.ui_text(), t.text_muted).wrapped().access(Access::new(Role::Label).label(s));
        let busy = r.pending.is_some();
        let entry = |cx: &mut Cx, i: usize, e: &RemoveEntry| {
            let mut label = format!("{}, {}", e.name, e.detail);
            if e.reason == RemoveReason::AddedByLeaving {
                label.push_str(", added only by a device that leaves");
            }
            check_box(
                cx,
                Id::new("remove-device").with(i),
                &label,
                e.ticked,
                !busy && e.reason != RemoveReason::Selected,
                q,
                Msg::Session(SessionAction::RemoveToggle(i)),
            )
        };
        body = body.child(line(
            "The ticked devices leave the group. This device signs a new list of members with the recovery code, \
             and every other device refuses the ticked ones once the list reaches it.",
        ));
        body =
            body.child(muted("What they already hold stays with them: files they synchronised and session documents."));
        let mut leaving = div().col().gap(2.0);
        for (i, e) in r.entries.iter().enumerate().filter(|(_, e)| e.reason != RemoveReason::AddedSinceList) {
            leaving = leaving.child(entry(cx, i, e));
        }
        body = body.child(leaving);
        if r.entries.iter().any(|e| e.reason == RemoveReason::AddedSinceList) {
            let heading = "Added since the last list signed with the recovery code";
            let mut since = div().col().gap(2.0).p(8.0).border(t.note).child(
                text(heading, t.ui_text().weight(600), t.note)
                    .wrapped()
                    .access(Access::new(Role::Label).label(heading)),
            );
            for (i, e) in r.entries.iter().enumerate().filter(|(_, e)| e.reason == RemoveReason::AddedSinceList) {
                since = since.child(entry(cx, i, e));
            }
            body = body.child(since);
        }
        if let Some(w) = r.stale_warning(crate::identity::unix_now()) {
            body = body.child(text(&w, t.ui_text(), t.note).wrapped().access(Access::new(Role::Label).label(&w)));
        }
        let progress = cx.read(&r.code, code_progress);
        let complete = cx.read(&r.code, |s| s.complete());
        body = body.child(text("Recovery code", t.label_text(), t.text_muted));
        body = body.child(secret_field(
            cx,
            Id::new("remove-code"),
            "Recovery code",
            r.code,
            !r.show,
            Some(progress.clone()),
            q,
            SessionAction::RemoveConfirm,
        ));
        let typed = cx.read(&r.code, |s| s.words > 0 || s.problem.is_some());
        let color = if cx.read(&r.code, |s| s.problem.is_some()) { t.note } else { t.text_muted };
        let mut under = div().row().items_center().justify_between().gap(8.0);
        under = under.child(if typed { status(&t, &progress, color) } else { div() });
        under = under.child(toggle(cx, Id::new("remove-code-show"), "Show the words", r.show, move |cx, _| {
            send(cx, q, Msg::Session(SessionAction::CodeShow))
        }));
        body = body.child(under);
        let count = r.targets().len();
        if busy {
            body = body.child(status(&t, "Removing...", t.text_muted));
        }
        if let Some(e) = &r.error {
            body = body.child(status(&t, e, t.note));
        }
        let label = format!("Remove {}", plural(count, "device", "devices"));
        let confirm = Id::new("remove-confirm");
        if complete && count > 0 && !busy {
            buttons.push(button(cx, confirm, &label, ButtonKind::Primary, move |cx| {
                send(cx, q, Msg::Session(SessionAction::RemoveConfirm))
            }));
        } else {
            buttons.push(inactive_button(cx, confirm, &label));
        }
        buttons.push(button(cx, Id::new("session-close"), "Cancel", ButtonKind::Ghost, move |cx| {
            send(cx, q, Msg::Session(SessionAction::Close))
        }));
        body
    }
}

/// A line that changes while the dialog is open (progress, a failure): a status a screen reader reads out.
fn status(t: &Theme, s: &str, color: taco_ui::render::Color) -> Element {
    div()
        .child(text(s, t.ui_text(), color).wrapped())
        .access(Access::new(Role::Status).label(s).live(taco_ui::Live::Polite))
}

/// The work of the removal thread: the key from the typed code, the next list signed with it, the
/// lists to the node. The typed text and the key are dropped (and overwritten) as soon as they are used.
fn sign_and_send(
    state: &mut GroupState,
    typed: Zeroizing<String>,
    targets: &[DeviceId],
    connector: &dyn taco_node::group::GroupConnector,
) -> Result<Vec<String>, String> {
    let key = RecoveryCode::parse_for(&typed, &state.group()).map_err(|e| match e {
        CodeError::OtherGroup => "This is not the recovery code of this group".to_owned(),
        other => format!("The recovery code was not accepted: {other}"),
    })?;
    drop(typed);
    let signed = state.remove_with_code(&key, targets, crate::identity::unix_now());
    drop(key);
    signed.map_err(|e| format!("The new list was not signed: {e}"))?;
    let bytes = state.member_lists().to_bytes().map_err(|e| format!("The new list was not written: {e}"))?;
    connector.remove(&bytes).map_err(|e| format!("Removing failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buffer_never_grows_and_counts_the_words() {
        let mut s = SecretText::new(None);
        let start = s.text.capacity();
        s.push("alpha\tbeta\n");
        assert_eq!(s.text(), "alpha beta ");
        assert_eq!(s.words, 2);
        s.push(&"x".repeat(1000));
        assert_eq!(s.text().len(), SECRET_CAPACITY);
        assert_eq!(s.text.capacity(), start, "no reallocation");
        s.backspace();
        assert_eq!(s.text().len(), SECRET_CAPACITY - 1);
        s.clear();
        assert!(s.text().is_empty());
        assert_eq!(s.words, 0);
    }

    #[test]
    fn a_typed_code_is_checked_against_the_group() {
        let code = RecoveryCode::from_entropy([3; 16]);
        let group = code.key().id();
        let mut s = SecretText::new(Some(group));
        let words = code.words();
        s.push(&words[..5].join(" "));
        assert_eq!((s.words, s.problem.clone()), (5, None));
        assert_eq!(code_progress(&s), "5 of 12 words recognized.");
        s.push(" zzzz ");
        assert_eq!(s.problem, Some(CodeError::UnknownWord(6)));
        s.clear();
        s.push(&words.join(" "));
        assert!(s.complete());
        let other = RecoveryCode::from_entropy([4; 16]);
        s.clear();
        s.push(&other.words().join(" "));
        assert_eq!(s.problem, Some(CodeError::OtherGroup));
        assert_eq!(code_progress(&s), "This is not the recovery code of this group.");
    }

    #[test]
    fn two_different_words_are_asked_in_order() {
        for _ in 0..200 {
            let [a, b] = pick_two();
            assert!(a < b && b < 12, "{a} {b}");
        }
    }
}
