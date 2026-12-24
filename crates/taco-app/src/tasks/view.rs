//! The two panels: Tasks (grouped task list alongside the output grid and "why here") and Tests
//! (toolbar, filter + tree of suites and tests, JUnit import, and selected test output).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use taco_render::{Color, Rect, Scene, TextStyle};
use taco_term::Terminal;
use taco_ui::tokens::layout;
use taco_ui::widgets::{
    ButtonKind, InputHooks, InputLook, PanelHeader, TreeCallbacks, button, input, input_with, tree,
};
use taco_ui::{Access, Cx, Element, Id, Live, Role, canvas, div, text};

use super::config;
use super::model::{Model, Status, strip_escapes};
use super::{TaskMsg, TasksState};
use crate::app::{App, Msg, send};
use crate::icons::{ExtraIcon, Icon, SIZE_SMALL, extra_icon_sized, icon_sized};
use crate::panels::Panel;
use crate::termview::{colours, runs};

/// The rows of the grid that are in use: the scrollback and the screen down to its last
/// non-blank row.
fn used_rows(term: &Terminal) -> usize {
    let mut last = 0;
    for r in 0..term.rows() {
        if term.row(r).iter().any(|c| c.ch != ' ' && !c.spacer) {
            last = r + 1;
        }
    }
    term.scrollback_len() + last
}

fn row_at(term: &Terminal, i: usize) -> Option<&[taco_term::Cell]> {
    let sb = term.scrollback_len();
    if i < sb { term.scrollback_row(i) } else { (i - sb < term.rows()).then(|| term.row(i - sb)) }
}

fn row_text(row: &[taco_term::Cell]) -> String {
    row.iter().filter(|c| !c.spacer).map(|c| c.ch).collect::<String>().trim_end().to_owned()
}

/// The last `n` lines of the grid as text, for the accessibility tree.
fn tail_text(term: &Terminal, n: usize) -> String {
    let total = used_rows(term);
    (total.saturating_sub(n)..total).filter_map(|i| row_at(term, i)).map(row_text).collect::<Vec<_>>().join("\n")
}

fn paint(scene: &mut Scene, cx: &mut Cx, rect: Rect, term: &Terminal, back: &Cell<usize>, cell: (f32, f32)) {
    let theme = cx.theme.clone();
    let (cw, lh) = cell;
    let visible = ((rect.h / lh).floor() as usize).max(1);
    let total = used_rows(term);
    // Never scrolled past the first line.
    back.set(back.get().min(total.saturating_sub(visible)));
    let end = total.saturating_sub(back.get());
    let start = end.saturating_sub(visible);
    let style = TextStyle::mono(12.5).line_height(lh);
    for (n, i) in (start..end).enumerate() {
        let Some(row) = row_at(term, i) else { continue };
        let y = rect.y + n as f32 * lh;
        for (first, count, run, attrs) in runs(row) {
            let x = rect.x + first as f32 * cw;
            if x > rect.x + rect.w {
                break;
            }
            let (fg, bg) = colours(&attrs, &theme);
            if let Some(bg) = bg {
                scene.quad(Rect::new(x, y, count as f32 * cw, lh), bg);
            }
            if !run.trim().is_empty() {
                let mut st = style.clone();
                if attrs.bold {
                    st.weight = 700;
                }
                if run.is_ascii() {
                    let shaped = cx.text.shape(&run, &st, None);
                    scene.text(&shaped, (x, y), fg);
                } else {
                    let mut at = x;
                    let mut buf = [0u8; 4];
                    for ch in run.chars() {
                        if !ch.is_whitespace() {
                            let shaped = cx.text.shape(ch.encode_utf8(&mut buf), &st, None);
                            scene.text(&shaped, (at, y), fg);
                        }
                        at += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1).max(1) as f32 * cw;
                    }
                }
            }
        }
    }
    if back.get() > 0 {
        let label = format!("{} lines below", back.get());
        let shaped = cx.text.shape(&label, &TextStyle::mono(11.0), None);
        scene.text(&shaped, (rect.x + rect.w - shaped.width - 8.0, rect.y + rect.h - 18.0), theme.text_muted);
    }
}

/// The output of a task: a terminal grid that follows the end, scrolls with the wheel and
/// Page Up and Page Down, and stops the task on Ctrl+C.
pub(crate) fn output_view(
    cx: &mut Cx,
    queue: taco_ui::Entity<crate::app::Queue>,
    term: &Rc<RefCell<Terminal>>,
    back: &Rc<Cell<usize>>,
    cell: (f32, f32),
) -> Element {
    let t = cx.theme.clone();
    let value = tail_text(&term.borrow(), 80);
    let (painter, scroll_back) = (Rc::clone(term), Rc::clone(back));
    let surface =
        canvas(move |rect, scene, cx| paint(scene, cx, rect, &painter.borrow(), &scroll_back, cell)).w_full().h_full();
    let (for_keys, for_wheel) = (Rc::clone(back), Rc::clone(back));
    let lh = cell.1;
    div()
        .id(Id::new("task-output"))
        .focusable()
        .key_context("TaskOutput")
        .focus_ring(t.focus)
        .clip()
        .bg(t.paper)
        .p(6.0)
        .child(surface)
        .on_scroll(move |cx, _, dy| {
            let lines = (dy / lh).round() as isize;
            let lines = if lines == 0 && dy != 0.0 { dy.signum() as isize } else { lines };
            for_wheel.set((for_wheel.get() as isize - lines).max(0) as usize);
            cx.notify();
        })
        .on_key(move |cx, key| {
            if key.key == "c" && key.mods.ctrl && !key.mods.shift {
                send(cx, queue, Msg::Tasks(TaskMsg::Stop));
                return true;
            }
            let page = 20;
            match key.key.as_str() {
                "pageup" => for_keys.set(for_keys.get() + page),
                "pagedown" => for_keys.set(for_keys.get().saturating_sub(page)),
                "home" => for_keys.set(usize::MAX / 2),
                "end" => for_keys.set(0),
                _ => return false,
            }
            cx.notify();
            true
        })
        .access(Access::new(Role::Terminal).label("Task output").value(value))
}

fn muted_lines(cx: &Cx, body: &str, limit: usize) -> Element {
    let t = &cx.theme;
    let mut col = div().col().gap(2.0);
    for line in body.lines().take(limit) {
        col = col.child(text(strip_escapes(line), t.code_text().line_height(16.0), t.text_muted));
    }
    col
}

fn command_preview(def: &config::TaskDef) -> String {
    let mut parts = vec![def.command.program.as_str()];
    for a in &def.command.args {
        if a == "--" || a == "-Z" || a == "unstable-options" || a.starts_with("--message-format") {
            break;
        }
        parts.push(a.as_str());
    }
    let full = parts.join(" ");
    if full.chars().count() <= 34 {
        full
    } else {
        let mut s: String = full.chars().take(31).collect();
        s.push_str("...");
        s
    }
}

/// Below this panel height a stacked Test explorer drops the details pane until a test is selected.
const SHORT_PANEL: f32 = 420.0;

/// The height of the details pane under the tree: 150 px, or less in a short panel so that the tree
/// keeps most of the room.
fn detail_height(panel_h: Option<f32>) -> f32 {
    panel_h.map_or(150.0, |h| (h * 0.3).clamp(60.0, 150.0))
}

impl App {
    fn tasks_status_text(&self) -> String {
        let s: &TasksState = &self.tasks;
        match (&s.run, &s.last) {
            (Some(run), _) if run.snapshotting => format!("{}: taking a snapshot of the project", run.planned.name),
            // The group is being asked, and a device that slept or did not answer is being dialed.
            (Some(run), _) if run.place.is_none() && self.connecting_line().is_some() => {
                let names = self.connecting_devices().join(", ");
                format!("{}: connecting to {names}...", run.planned.name)
            }
            (Some(run), _) => {
                let secs = run.started.elapsed().as_secs();
                let place = run.place.as_deref().map(|p| format!(" on {p}")).unwrap_or_default();
                let stop = if run.stop_asked { ", stopping" } else { "" };
                format!("{}: running{place}, {secs} s{stop}", run.planned.name)
            }
            (None, Some(o)) => o.describe(),
            (None, None) => "No task has run yet.".to_owned(),
        }
    }

    fn why_text(&self) -> String {
        match &self.tasks.run {
            Some(run) if !run.why_here.is_empty() => run.why_here.clone(),
            Some(_) => self.connecting_line().unwrap_or_else(|| "The group is being asked for offers.".to_owned()),
            None => self.tasks.last_why.clone(),
        }
    }

    pub(crate) fn tasks_parts(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let mut header = PanelHeader::new("Tasks").icon(icon_sized(Icon::Tasks, t.text, SIZE_SMALL));
        if let Some(run) = &self.tasks.run {
            header = header.counter(format!("running {}", run.planned.name));
        } else {
            let n = self.task_defs().len();
            if n > 0 {
                header = header.counter(format!("{n} tasks"));
            }
        }
        (header, self.tasks_body(cx))
    }

    /// The body of the Tasks panel: grouped task list alongside the terminal output and "why here".
    pub(crate) fn tasks_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let running = self.tasks.running();
        let wide = cx.rect_of(Panel::Tasks.element()).is_none_or(|r| r.w >= 540.0);

        let defs = self.task_defs();
        let builtin_count = if self.tasks.has_cargo {
            config::builtin(&self.tasks.file.tests)
                .into_iter()
                .filter(|b| !self.tasks.file.defs.iter().any(|d| d.name == b.name))
                .count()
        } else {
            0
        };

        let section_head = |title: &str| {
            div().row().items_center().h(20.0).px(8.0).bg(t.raised).no_shrink().child(text(
                title,
                t.label_text(),
                t.text_muted,
            ))
        };
        let task_row = |i: usize, def: &config::TaskDef| {
            let active = self.tasks.run.as_ref().is_some_and(|r| r.planned.name == def.name);
            let cmd = command_preview(def);
            div()
                .id(Id::new("task-run").with(&def.name))
                .focusable()
                .key_context("Button")
                .row()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(8.0)
                .h(t.row_height() + 4.0)
                .no_shrink()
                .bg(if active { t.selection } else { Color::TRANSPARENT })
                .hover_bg(if active { t.selection } else { t.hover })
                .focus_ring(t.focus)
                .child(
                    div()
                        .row()
                        .items_center()
                        .gap(6.0)
                        .no_shrink()
                        .child(if active {
                            icon_sized(Icon::Connecting, t.accent, SIZE_SMALL)
                        } else {
                            extra_icon_sized(ExtraIcon::Play, t.accent, SIZE_SMALL)
                        })
                        .child(text(&def.name, t.ui_text().weight(500), t.text)),
                )
                .child(text(cmd, t.small_mono(), t.text_muted))
                .on_click(move |cx, _| send(cx, q, Msg::Tasks(TaskMsg::Run(i))))
                .on_action("button::press", move |cx| send(cx, q, Msg::Tasks(TaskMsg::Run(i))))
                .access(Access::new(Role::Button).label(&def.name))
        };

        let mut list_col = div().col().clip();
        if defs.len() > builtin_count {
            list_col = list_col.child(section_head("PROJECT"));
            for (i, def) in defs.iter().enumerate().skip(builtin_count) {
                list_col = list_col.child(task_row(i, def));
            }
            if builtin_count > 0 {
                list_col = list_col.child(div().h(1.0).bg(t.line).no_shrink());
            }
        }
        if builtin_count > 0 {
            list_col = list_col.child(section_head("CARGO"));
            for (i, def) in defs.iter().enumerate().take(builtin_count) {
                list_col = list_col.child(task_row(i, def));
            }
        }
        let left_pane = if wide {
            div().col().w(260.0).no_shrink().child(list_col.grow(1.0))
        } else {
            div().col().no_shrink().child(list_col)
        };

        let status = self.tasks_status_text();
        let why = self.why_text();
        let mut sub_actions = div().row().items_center().gap(6.0).no_shrink();
        if !why.is_empty() {
            let open = self.tasks.why_open;
            sub_actions = sub_actions.child(button(
                cx,
                Id::new("task-why-toggle"),
                if open { "Hide why here" } else { "Why here" },
                ButtonKind::Ghost,
                move |cx| send(cx, q, Msg::Tasks(TaskMsg::ToggleWhy)),
            ));
        }
        if running {
            sub_actions = sub_actions.child(button(cx, Id::new("task-stop"), "Stop", ButtonKind::Primary, move |cx| {
                send(cx, q, Msg::Tasks(TaskMsg::Stop))
            }));
        }
        let status_bar = div()
            .row()
            .items_center()
            .justify_between()
            .gap(8.0)
            .px(layout::TEXT_INSET)
            .py(4.0)
            .bg(t.raised)
            .no_shrink()
            .child(
                div()
                    .row()
                    .items_center()
                    .grow(1.0)
                    .clip()
                    .child(text(&status, t.ui_text(), t.text))
                    .access(Access::new(Role::Status).label("Task status").value(status).live(Live::Polite)),
            )
            .child(sub_actions);

        let mut right_col = div().col().grow(1.0).child(status_bar).child(div().h(1.0).bg(t.line).no_shrink());
        let notices: Vec<&String> = self.tasks.file_problems.iter().chain(self.tasks.notice.as_ref()).collect();
        for n in notices {
            right_col = right_col
                .child(div().px(layout::TEXT_INSET).py(4.0).no_shrink().child(text(n, t.ui_text(), t.note).wrapped()));
        }
        if !why.is_empty() && self.tasks.why_open {
            right_col = right_col
                .child(
                    div()
                        .col()
                        .px(layout::TEXT_INSET)
                        .py(6.0)
                        .bg(t.raised)
                        .no_shrink()
                        .child(muted_lines(cx, &why, 12))
                        .access(Access::new(Role::Group).label("Why here").value(why)),
                )
                .child(div().h(1.0).bg(t.line).no_shrink());
        }
        let output = output_view(cx, q, &self.tasks.grid, &self.tasks.back, self.cell);
        right_col = right_col.child(output.grow(1.0));

        if wide {
            div().row().child(left_pane).child(div().w(1.0).bg(t.line).no_shrink()).child(right_col)
        } else {
            div().col().child(left_pane).child(div().h(1.0).bg(t.line).no_shrink()).child(right_col)
        }
    }

    fn detail_of(&self, cx: &mut Cx, node: Option<&str>) -> Element {
        let t = cx.theme.clone();
        let model: &Model = &self.tasks.model;
        let Some(node) = node else {
            return div().col().p(layout::TEXT_INSET).child(text(
                "Select a test to see its output.",
                t.ui_text(),
                t.text_muted,
            ));
        };
        let index =
            node.strip_prefix("t:").or_else(|| node.strip_prefix("s:")).and_then(|r| r.split(':').next()?.parse().ok());
        let Some(case) = index.and_then(|i| model.case(i)) else {
            return div().col().p(layout::TEXT_INSET).child(text(
                "A group: Run selected runs every test in it.",
                t.ui_text(),
                t.text_muted,
            ));
        };
        let mut head = format!("{}: {}", case.status.word(), case.id);
        if let Some(s) = case.seconds {
            head.push_str(&format!(", {s:.2} s"));
        }
        if let Some(p) = &case.place {
            head.push_str(&format!(", ran on {p}"));
        }
        let mut details = head.clone();
        let mut head_bar = div().col().gap(2.0).px(layout::TEXT_INSET).py(6.0).bg(t.raised).no_shrink().child(
            text(&head, t.ui_text().weight(600), if case.status == Status::Failed { t.note } else { t.text }).wrapped(),
        );
        if let Some(at) = case.target() {
            let where_ = if case.failed_at.is_some() { "failed at" } else { "defined at" };
            details.push_str(&format!("\n{where_} {}:{}", at.path, at.line));
            head_bar = head_bar.child(text(format!("{where_} {}:{}", at.path, at.line), t.small_mono(), t.text_muted));
        }
        let output = strip_escapes(&case.output);
        details.push('\n');
        details.push_str(&output);
        let mut col = div().col().grow(1.0).child(head_bar).child(div().h(1.0).bg(t.line).no_shrink());
        if !output.trim().is_empty() {
            col = col.child(
                div()
                    .col()
                    .p(layout::TEXT_INSET)
                    .gap(2.0)
                    .grow(1.0)
                    .clip()
                    .child(muted_lines(cx, &output, 40))
                    .access(Access::new(Role::Group).label("Test output").value(output.clone())),
            );
        } else {
            col = col.child(div().col().p(layout::TEXT_INSET).child(text(
                "No output captured.",
                t.ui_text(),
                t.text_muted,
            )));
        }
        col.access(Access::new(Role::Group).label("Test details").value(details))
    }

    pub(crate) fn tests_parts(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let mut header = PanelHeader::new("Test explorer").icon(icon_sized(Icon::Tests, t.text, SIZE_SMALL));
        if !self.tasks.model.is_empty() {
            let n = self.tasks.model.counts();
            let counter = if n.failed > 0 {
                format!("{} failed · {} passed", n.failed, n.passed)
            } else {
                format!("{} passed · {} not run", n.passed, n.not_run)
            };
            header = header.counter(counter);
        }
        (header, self.tests_body(cx))
    }

    /// The body of the Tests panel.
    pub(crate) fn tests_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let running = self.tasks.running();
        let panel = cx.rect_of(Panel::Tests.element());
        let wide = panel.is_none_or(|r| r.w >= 540.0);
        // A short panel (stacked with another one) keeps its room for the tree.
        let short = panel.is_some_and(|r| r.h < SHORT_PANEL);

        let summary = if self.tasks.model.is_empty() {
            "No tests found yet. Run all, or Refresh to read the project's files.".to_owned()
        } else {
            self.tasks.model.summary()
        };
        let run_status = self.tasks_status_text();
        let summary_el = div()
            .child(text(&summary, t.small_mono(), t.text))
            .access(Access::new(Role::Status).label("Test summary").value(summary).live(Live::Polite));
        let status_el = div()
            .child(text(&run_status, t.small_mono(), t.text_muted))
            .access(Access::new(Role::Status).label("Task status").value(run_status).live(Live::Polite));

        let run_all = button(cx, Id::new("tests-run-all"), "Run all", ButtonKind::Primary, move |cx| {
            send(cx, q, Msg::Tasks(TaskMsg::TestsRunAll))
        });
        let run_failed = button(cx, Id::new("tests-run-failed"), "Rerun failed", ButtonKind::Secondary, move |cx| {
            send(cx, q, Msg::Tasks(TaskMsg::TestsRunFailed))
        });
        let run_caret = button(cx, Id::new("tests-run-caret"), "Run at caret", ButtonKind::Secondary, move |cx| {
            send(cx, q, Msg::Tasks(TaskMsg::TestsRunAtCaret))
        });
        let run_sel = button(cx, Id::new("tests-run-selected"), "Run selected", ButtonKind::Secondary, move |cx| {
            send(cx, q, Msg::Tasks(TaskMsg::TestsRunSelected))
        });
        let refresh = button(cx, Id::new("tests-refresh"), "Refresh", ButtonKind::Secondary, move |cx| {
            send(cx, q, Msg::Tasks(TaskMsg::TestsRefresh))
        });
        let open_src = button(cx, Id::new("tests-open"), "Open source", ButtonKind::Ghost, move |cx| {
            send(cx, q, Msg::Tasks(TaskMsg::TestsOpenSelected))
        });
        let bar = if wide {
            let mut row = div()
                .row()
                .items_center()
                .gap(4.0)
                .px(8.0)
                .py(4.0)
                .bg(t.raised)
                .no_shrink()
                .child(run_all)
                .child(run_failed)
                .child(run_caret)
                .child(run_sel)
                .child(refresh)
                .child(open_src);
            if running {
                row = row.child(button(cx, Id::new("task-stop"), "Stop", ButtonKind::Primary, move |cx| {
                    send(cx, q, Msg::Tasks(TaskMsg::Stop))
                }));
            }
            row.child(div().grow(1.0))
                .child(div().row().items_center().gap(12.0).clip().child(summary_el).child(status_el))
        } else {
            let status_rows = if short {
                div().row().items_center().gap(12.0).clip().child(summary_el).child(status_el)
            } else {
                div().col().gap(2.0).clip().child(summary_el).child(status_el)
            };
            let mut row1 = div().row().items_center().gap(4.0).child(run_all).child(run_failed).child(refresh);
            if running {
                row1 = row1.child(button(cx, Id::new("task-stop"), "Stop", ButtonKind::Primary, move |cx| {
                    send(cx, q, Msg::Tasks(TaskMsg::Stop))
                }));
            }
            let row2 = div().row().items_center().gap(4.0).child(run_sel).child(run_caret).child(open_src);
            div().col().gap(4.0).px(8.0).py(4.0).bg(t.raised).no_shrink().child(row1).child(row2).child(status_rows)
        };

        let filter = input_with(
            cx,
            Id::new("tests-filter"),
            "Filter tests",
            "Filter by name or status (failed, passed)",
            &self.tasks.filter,
            InputHooks::default(),
            InputLook {
                icon: Some(icon_sized(Icon::Search, t.text_muted, SIZE_SMALL)),
                mono_placeholder: false,
                strength: 1.0,
            },
        );
        let import = input(
            cx,
            Id::new("tests-junit"),
            "JUnit XML file",
            "Import a JUnit XML file (path), Enter",
            &self.tasks.junit,
            InputHooks {
                on_submit: Some(Rc::new(move |cx, _| send(cx, q, Msg::Tasks(TaskMsg::TestsImport)))),
                ..InputHooks::default()
            },
        );
        let import_btn = button(cx, Id::new("tests-import-btn"), "Import", ButtonKind::Secondary, move |cx| {
            send(cx, q, Msg::Tasks(TaskMsg::TestsImport))
        });

        let filter_text = cx.read(&self.tasks.filter, |i| i.text.clone());
        let nodes = self.tasks.model.tree(&filter_text);
        let selected = cx.read(&self.tasks.tree, |s| s.selected.clone());
        let callbacks = TreeCallbacks {
            on_open: Some(Rc::new(move |cx, id| send(cx, q, Msg::Tasks(TaskMsg::TestsOpen(id.to_owned()))))),
            on_menu: None,
        };
        let tests_tree = tree(cx, Id::new("tests-tree"), "Tests", &self.tasks.tree, &nodes, callbacks, t.row_height());

        let mut left_col = div()
            .col()
            .grow(1.0)
            .child(div().px(8.0).py(6.0).no_shrink().child(filter))
            .child(div().h(1.0).bg(t.line).no_shrink())
            .child(tests_tree.grow(1.0));
        if let Some(n) = &self.tasks.notice {
            left_col = left_col.child(
                div().px(layout::TEXT_INSET).py(2.0).no_shrink().child(text(n, t.ui_text(), t.text_muted).wrapped()),
            );
        }
        left_col = left_col.child(div().h(1.0).bg(t.line).no_shrink()).child(
            div().row().items_center().gap(6.0).px(8.0).py(4.0).no_shrink().child(import.grow(1.0)).child(import_btn),
        );

        let detail = self.detail_of(cx, selected.as_deref());
        let split = if wide {
            let detail_pane = div().col().w(420.0).no_shrink().bg(t.paper).child(detail);
            div().row().grow(1.0).child(left_col).child(div().w(1.0).bg(t.line).no_shrink()).child(detail_pane)
        } else if short && selected.is_none() {
            // Nothing to show below the tree yet: the tree takes the whole height.
            div().col().grow(1.0).child(left_col)
        } else {
            let height = detail_height(panel.map(|r| r.h));
            let detail_pane = div().col().h(height).no_shrink().bg(t.paper).child(detail);
            div().col().grow(1.0).child(left_col).child(div().h(1.0).bg(t.line).no_shrink()).child(detail_pane)
        };
        div().col().child(bar).child(div().h(1.0).bg(t.line).no_shrink()).child(split)
    }

    /// The tests the failed run left, for the rail button of the panel.
    pub(crate) fn tests_counter(&self) -> Option<String> {
        let n = self.tasks.model.counts();
        (n.failed > 0).then(|| format!("{} failed", n.failed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_details_pane_shrinks_with_a_short_panel() {
        assert_eq!(detail_height(None), 150.0);
        assert_eq!(detail_height(Some(1000.0)), 150.0);
        assert_eq!(detail_height(Some(300.0)), 90.0);
        assert_eq!(detail_height(Some(100.0)), 60.0);
    }
}
