//! The two panels: Tasks (grouped task list alongside the output grid and "why here") and Tests
//! (toolbar, filter + tree of suites and tests, JUnit import, and selected test output).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use taco_render::{Color, Rect, Scene, TextStyle};
use taco_term::Terminal;
use taco_ui::tokens::layout;
use taco_ui::widgets::{
    ButtonKind, InputHooks, InputLook, PanelHeader, RowContent, Scroll, TreeCallbacks, button, input, input_with, list,
    tree,
};
use taco_ui::{Access, Button, Cx, Element, Id, Live, PointerPhase, Role, canvas, div, text};

use super::config;
use super::model::{Model, RunPhase, Status, strip_escapes};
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

const WHY_LINE_H: f32 = 16.0;
const WHY_GAP: f32 = 2.0;
const WHY_PAD_Y: f32 = 6.0;

fn why_box_height(lines: usize) -> f32 {
    if lines == 0 { 0.0 } else { 2.0 * WHY_PAD_Y + lines as f32 * WHY_LINE_H + (lines - 1) as f32 * WHY_GAP }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Heights {
    runs: f32,
    why: f32,
    tasks: Option<f32>,
}

fn wanted_run_rows(room: f32, runs: usize, row: f32) -> usize {
    if runs == 0 || row <= 0.0 {
        return 0;
    }
    let third = ((room / 3.0) / row).floor() as usize;
    runs.min(third.clamp(2, 6))
}

/// Allocates the heights of the run list, "why here" and a stacked task list from the measured
/// body height `room` so the output grid keeps at least `output_min` (4 lines of text).
fn heights(room: f32, fixed: f32, output_min: f32, runs: usize, row: f32, why: f32, tasks: Option<f32>) -> Heights {
    let mut run_rows = wanted_run_rows(room, runs, row);
    let mut runs_h = run_rows as f32 * row;
    let mut why_h = why.max(0.0);
    let mut tasks_h = tasks.map(|h| h.max(0.0));

    let mut over = fixed + runs_h + why_h + tasks_h.unwrap_or(0.0) + output_min - room;
    let min_run_rows = runs.min(2);
    while over > 0.0 && run_rows > min_run_rows {
        run_rows -= 1;
        runs_h = run_rows as f32 * row;
        over = (over - row).max(0.0);
    }

    let why_two = why_box_height(2).min(why_h);
    if over > 0.0 && why_h > why_two {
        let take = over.min(why_h - why_two);
        why_h -= take;
        over -= take;
    }

    if let Some(t) = &mut tasks_h {
        let tasks_two = (2.0 * row).min(*t);
        if over > 0.0 && *t > tasks_two {
            let take = over.min(*t - tasks_two);
            *t -= take;
            over -= take;
        }
    }

    // Tail order: why to 0 (dropping any sliver under one line + padding); runs down to 1 row;
    // tasks down to one task row (row + 4); runs to 0; and only then tasks.
    if over > 0.0 && why_h > 0.0 {
        let take = over.min(why_h);
        why_h -= take;
        over -= take;
    }
    if why_h > 0.0 && why_h < why_box_height(1) {
        over = (over - why_h).max(0.0);
        why_h = 0.0;
    }

    let runs_one = (runs.min(1) as f32 * row).min(runs_h);
    if over > 0.0 && runs_h > runs_one {
        let take = over.min(runs_h - runs_one);
        runs_h -= take;
        over -= take;
    }

    if let Some(t) = &mut tasks_h {
        let tasks_one = (row + 4.0).min(*t);
        if over > 0.0 && *t > tasks_one {
            let take = over.min(*t - tasks_one);
            *t -= take;
            over -= take;
        }
    }

    if over > 0.0 && runs_h > 0.0 {
        let take = over.min(runs_h);
        runs_h -= take;
        over -= take;
    }

    if let Some(t) = &mut tasks_h
        && over > 0.0
        && *t > 0.0
    {
        let take = over.min(*t);
        *t -= take;
    }

    Heights { runs: runs_h, why: why_h, tasks: tasks_h }
}

fn scroll_column(cx: &Cx, id: Id, offset_cell: &Rc<Cell<f32>>, content: f32, viewport: f32, inner: Element) -> Element {
    let scroll = Scroll { offset: offset_cell.get(), viewport };
    let max = scroll.max(content);
    let offset = scroll.offset.clamp(0.0, max);
    offset_cell.set(offset);
    let cell = Rc::clone(offset_cell);
    let mut el = div().id(id).col().h(viewport).no_shrink().clip().child(inner.no_shrink().mt(-offset)).on_scroll(
        move |cx, _dx, dy| {
            let mut s = Scroll { offset: cell.get(), viewport };
            s.scroll_by(dy, content);
            if (s.offset - cell.get()).abs() > 0.1 {
                cell.set(s.offset);
                cx.notify();
            }
        },
    );
    if content > viewport && viewport > 0.0 {
        let thumb = (viewport * viewport / content).max(24.0).min(viewport);
        let top = if max > 0.0 { offset / max * (viewport - thumb) } else { 0.0 };
        el = el.child(div().absolute_right(1.0, top).w(4.0).h(thumb).bg(cx.theme.scroll_thumb).hit_transparent());
    }
    el
}

/// The height of the details pane under the tree: 150 px, or less in a short panel so that the tree
/// keeps most of the room.
fn detail_height(panel_h: Option<f32>) -> f32 {
    panel_h.map_or(150.0, |h| (h * 0.3).clamp(60.0, 150.0))
}

impl App {
    fn active_status_line(&self, run: &super::ActiveRun) -> String {
        if run.snapshotting {
            return format!("{}: taking a snapshot of the project", run.planned.name);
        }
        if run.place.is_none() && self.connecting_line().is_some() {
            let names = self.connecting_devices().join(", ");
            return format!("{}: connecting to {names}...", run.planned.name);
        }
        let place = run.place.as_deref().map(|p| format!(" on {p}")).unwrap_or_default();
        let stop = if run.stop_asked { ", stopping" } else { "" };
        format!("{}: running{place}{stop}", run.planned.name)
    }

    fn tasks_status_text(&self) -> String {
        let s: &TasksState = &self.tasks;
        let mut parts: Vec<String> = Vec::new();
        let in_flight_shown = if let Some(active) = s.shown_active() {
            parts.push(self.active_status_line(active));
            true
        } else if let Some(waiting) = s.shown_waiting() {
            parts.push(format!("{}: waiting", waiting.planned.name));
            true
        } else if let Some(record) = s.shown_record() {
            parts.push(record.outcome.describe());
            false
        } else if let Some(o) = &s.last {
            parts.push(o.describe());
            false
        } else {
            false
        };
        let running = s.runs.len();
        let waiting = s.queue.len();
        if running + waiting > usize::from(in_flight_shown) {
            let mut counts = Vec::new();
            if running > 0 {
                counts.push(format!("{running} running"));
            }
            if waiting > 0 {
                counts.push(format!("{waiting} waiting"));
            }
            if !counts.is_empty() {
                parts.push(counts.join(", "));
            }
        }
        if parts.is_empty() { "No task has run yet.".to_owned() } else { parts.join("; ") }
    }

    fn why_text(&self) -> String {
        if let Some(run) = self.tasks.shown_active() {
            if !run.why_here.is_empty() {
                return run.why_here.clone();
            }
            return self.connecting_line().unwrap_or_else(|| "The group is being asked for offers.".to_owned());
        }
        if let Some(r) = self.tasks.shown_record() {
            return r.why_here.clone();
        }
        String::new()
    }

    pub(crate) fn tasks_parts(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let mut header = PanelHeader::new("Tasks").icon(icon_sized(Icon::Tasks, t.text, SIZE_SMALL));
        let active = self.tasks.active_count();
        let waiting = self.tasks.queued_count();
        if active > 0 {
            let mut counter = if active == 1 {
                format!("running {}", self.tasks.runs[0].planned.name)
            } else {
                format!("{active} running")
            };
            if waiting > 0 {
                counter.push_str(&format!(" · {waiting} waiting"));
            }
            header = header.counter(counter);
        } else if waiting > 0 {
            header = header.counter(format!("{waiting} waiting"));
        } else {
            let n = self.task_defs().len();
            if n > 0 {
                header = header.counter(format!("{n} tasks"));
            }
        }
        if let Some((slot, folder)) = self.active_task_folder(cx)
            && slot.is_multi_root()
        {
            header = header.status(
                text(&folder.key, t.small_mono(), t.text_muted)
                    .access(Access::new(Role::Label).label(format!("Tasks of folder {}", folder.key))),
            );
        }
        (header, self.tasks_body(cx))
    }

    /// The body of the Tasks panel: grouped task list alongside the terminal output and "why here".
    pub(crate) fn tasks_body(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let can_stop = self.tasks.can_stop();
        let panel = cx.rect_of(Panel::Tasks.element());
        let wide = panel.is_none_or(|r| r.w >= 540.0);
        let row_h = t.row_height();
        let room = panel.map(|r| (r.h - (t.bar_height() + 1.0)).max(0.0));

        let defs = self.task_defs();
        let builtin_count = if self.tasks.has_cargo {
            config::builtin(&self.tasks.file.tests)
                .into_iter()
                .filter(|b| !self.tasks.file.defs.iter().any(|d| d.name == b.name))
                .count()
        } else {
            0
        };
        let project_count = defs.len().saturating_sub(builtin_count);
        let task_row_h = row_h + 4.0;
        let mut tasks_wanted = 0.0;
        if project_count > 0 {
            tasks_wanted += 20.0 + project_count as f32 * task_row_h;
            if builtin_count > 0 {
                tasks_wanted += 1.0;
            }
        }
        if builtin_count > 0 {
            tasks_wanted += 20.0 + builtin_count as f32 * task_row_h;
        }

        let section_head = |title: &str| {
            div().row().items_center().h(20.0).px(8.0).bg(t.raised).no_shrink().child(text(
                title,
                t.label_text(),
                t.text_muted,
            ))
        };
        let task_row = |i: usize, def: &config::TaskDef| {
            let active = self.tasks.runs.iter().any(|r| r.planned.name == def.name);
            let cmd = command_preview(def);
            let down_clicks = self.tasks.press_clicks.clone();
            let up_clicks = self.tasks.press_clicks.clone();
            let click_name = def.name.clone();
            let press_name = def.name.clone();
            div()
                .id(Id::new("task-run").with(&def.name))
                .focusable()
                .key_context("Button")
                .row()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(8.0)
                .h(task_row_h)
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
                .on_pointer(move |_, p| {
                    if p.phase == PointerPhase::Down && p.button == Button::Primary {
                        down_clicks.set(Some((i, p.clicks)));
                    }
                })
                .on_click(move |cx, p| {
                    let recorded = up_clicks.take().filter(|&(row, _)| row == i).map_or(1, |(_, n)| n);
                    if p.clicks.max(recorded) == 1 {
                        send(cx, q, Msg::Tasks(TaskMsg::Run(click_name.clone())));
                    }
                })
                .on_action("button::press", move |cx| send(cx, q, Msg::Tasks(TaskMsg::Run(press_name.clone()))))
                .access(Access::new(Role::Button).label(&def.name))
        };

        let mut list_col = div().col().w_full();
        if project_count > 0 {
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

        let status = self.tasks_status_text();
        let why = self.why_text();
        let show_why = !why.is_empty() && self.tasks.why_open;
        let why_lines = if show_why { why.lines().count().max(1) } else { 0 };
        let why_content_h = why_box_height(why_lines);
        let why_wanted = why_box_height(why_lines.min(12));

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
        if can_stop {
            sub_actions = sub_actions.child(button(cx, Id::new("task-stop"), "Stop", ButtonKind::Primary, move |cx| {
                send(cx, q, Msg::Tasks(TaskMsg::Stop))
            }));
        }
        let status_bar_h = (if !why.is_empty() || can_stop { t.control_height() } else { 16.0 }) + 8.0;
        let status_bar = div()
            .row()
            .items_center()
            .justify_between()
            .gap(8.0)
            .h(status_bar_h)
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

        let notices: Vec<&String> = self.tasks.file_problems.iter().chain(self.tasks.notice.as_ref()).collect();
        let clip_notices = room.is_some_and(|r| r < 400.0);
        let output_min = 4.0 * self.cell.1 + 12.0;
        let notices_cap = room.map(|r| (r - (status_bar_h + 1.0) - output_min).max(0.0));
        let raw_notices_h: f32 = match panel {
            Some(_) if clip_notices => notices.len() as f32 * 24.0,
            Some(r) => {
                let right_w = if wide { (r.w - 261.0).max(1.0) } else { r.w.max(1.0) };
                let avail_w = (right_w - 2.0 * layout::TEXT_INSET).max(0.0);
                notices.iter().map(|n| cx.text.shape(n, &t.ui_text(), Some(avail_w)).height.ceil() + 8.0).sum()
            }
            None => 0.0,
        };
        let notices_h = notices_cap.map_or(raw_notices_h, |cap| raw_notices_h.min(cap));

        let summaries = self.tasks.run_summaries();
        let lines_h = 1.0
            + if !wide && tasks_wanted > 0.0 { 1.0 } else { 0.0 }
            + if show_why { 1.0 } else { 0.0 }
            + if !summaries.is_empty() { 1.0 } else { 0.0 };
        let fixed = status_bar_h + notices_h + lines_h;
        let stacked_tasks = (!wide).then_some(tasks_wanted);
        let h = match room {
            Some(r) => heights(r, fixed, output_min, summaries.len(), row_h, why_wanted, stacked_tasks),
            None => Heights { runs: summaries.len().min(6) as f32 * row_h, why: why_wanted, tasks: stacked_tasks },
        };

        let mut right_col = div().col().grow(1.0).clip().child(status_bar).child(div().h(1.0).bg(t.line).no_shrink());
        if !notices.is_empty() {
            let mut notices_col = div().col().no_shrink().clip();
            if let Some(cap) = notices_cap {
                notices_col = notices_col.max_h(cap);
            }
            for n in notices {
                let row = if clip_notices {
                    div().row().items_center().h(24.0).px(layout::TEXT_INSET).no_shrink().clip().child(text(
                        n,
                        t.ui_text(),
                        t.note,
                    ))
                } else {
                    div().px(layout::TEXT_INSET).py(4.0).no_shrink().child(text(n, t.ui_text(), t.note).wrapped())
                };
                notices_col = notices_col.child(row);
            }
            right_col = right_col.child(notices_col);
        }
        if show_why && h.why > 0.0 {
            let why_inner =
                div().col().w_full().px(layout::TEXT_INSET).py(WHY_PAD_Y).child(muted_lines(cx, &why, usize::MAX));
            let why_box =
                scroll_column(cx, Id::new("task-why"), &self.tasks.why_scroll, why_content_h, h.why, why_inner)
                    .bg(t.raised)
                    .access(Access::new(Role::Group).label("Why here").value(why));
            right_col = right_col.child(why_box).child(div().h(1.0).bg(t.line).no_shrink());
        }
        if !summaries.is_empty() && h.runs > 0.0 {
            let count = summaries.len();
            let runs = list(
                cx,
                Id::new("task-runs"),
                "Runs",
                &self.tasks.run_list,
                count,
                row_h,
                move |cx, i, _| {
                    let t = &cx.theme;
                    let r = &summaries[i];
                    let line = r.line();
                    let icon = if r.phase.is_active() {
                        icon_sized(Icon::Connecting, t.accent, SIZE_SMALL)
                    } else if r.phase == RunPhase::Waiting {
                        icon_sized(Icon::Paused, t.text_muted, SIZE_SMALL)
                    } else {
                        extra_icon_sized(ExtraIcon::Play, t.text_muted, SIZE_SMALL)
                    };
                    RowContent {
                        element: div()
                            .row()
                            .items_center()
                            .gap(6.0)
                            .px(layout::TEXT_INSET)
                            .grow(1.0)
                            .clip()
                            .child(icon)
                            .child(text(&line, t.small_mono(), t.text)),
                        label: line,
                    }
                },
                None,
            );
            right_col = right_col.child(runs.h(h.runs).no_shrink()).child(div().h(1.0).bg(t.line).no_shrink());
        }
        let (grid, back) = self.shown_task_output();
        let output = output_view(cx, q, &grid, &back, self.cell);
        right_col = right_col.child(output.grow(1.0));

        let defs_id = Id::new("task-defs");
        let focused = cx.focused_id();
        if self.tasks.tasks_focus_seen.get() != focused {
            self.tasks.tasks_focus_seen.set(focused);
            if let (Some(fid), Some(vp)) = (focused, cx.rect_of(defs_id))
                && cx.focus_within(defs_id)
                && let Some(r) = cx.rect_of(fid)
            {
                if r.y < vp.y {
                    self.tasks.tasks_scroll.set((self.tasks.tasks_scroll.get() + (r.y - vp.y)).max(0.0));
                    cx.notify();
                } else if r.bottom() > vp.bottom() {
                    self.tasks.tasks_scroll.set(self.tasks.tasks_scroll.get() + (r.bottom() - vp.bottom()));
                    cx.notify();
                }
            }
        }

        let body = if wide {
            let left_child = match room {
                Some(r) => scroll_column(cx, defs_id, &self.tasks.tasks_scroll, tasks_wanted, r, list_col),
                None => list_col.id(defs_id).clip().grow(1.0),
            };
            let left_pane = div().col().w(260.0).no_shrink().child(left_child);
            div().row().child(left_pane).child(div().w(1.0).bg(t.line).no_shrink()).child(right_col)
        } else {
            let tasks_h = h.tasks.unwrap_or(0.0);
            if tasks_h > 0.0 && tasks_wanted > 0.0 {
                let left_pane = scroll_column(cx, defs_id, &self.tasks.tasks_scroll, tasks_wanted, tasks_h, list_col);
                div().col().child(left_pane).child(div().h(1.0).bg(t.line).no_shrink()).child(right_col)
            } else {
                div().col().child(right_col)
            }
        };
        // `Ui::move_focus` updates `Cx::focused_id` at the end of the frame it triggers; ask for
        // one follow-up frame on Tab so `tasks_focus_seen` scrolls a clipped row without waiting
        // for other activity.
        body.on_key(|cx, key| {
            if key.key == "tab" && !key.mods.ctrl && !key.mods.alt && !key.mods.meta {
                cx.request_frame_at(cx.now());
            }
            false
        })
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
        let can_stop = self.tasks.can_stop_tests();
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
            if can_stop {
                row = row.child(button(cx, Id::new("tests-stop"), "Stop", ButtonKind::Primary, move |cx| {
                    send(cx, q, Msg::Tasks(TaskMsg::TestsStop))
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
            if can_stop {
                row1 = row1.child(button(cx, Id::new("tests-stop"), "Stop", ButtonKind::Primary, move |cx| {
                    send(cx, q, Msg::Tasks(TaskMsg::TestsStop))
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

    #[test]
    fn heights_keeps_wanted_values_when_roomy() {
        let why = why_box_height(12);
        let h = heights(650.0, 36.0, 84.0, 10, 24.0, why, Some(132.0));
        assert_eq!(h, Heights { runs: 6.0 * 24.0, why, tasks: Some(132.0) });
    }

    #[test]
    fn heights_shrinks_runs_whole_rows_then_why_then_tasks_when_low() {
        let why = why_box_height(12);
        // Taking 10 px trims one whole 24 px run row (from 4 rows to 3) before touching why or tasks.
        let h1 = heights(562.0, 36.0, 84.0, 4, 24.0, why, Some(132.0));
        assert_eq!(h1, Heights { runs: 3.0 * 24.0, why, tasks: Some(132.0) });

        // Tighter: runs bottoms at 2 rows (48), why shrinks to two lines (46), then tasks scrolls.
        let h2 = heights(300.0, 36.0, 84.0, 6, 24.0, why, Some(132.0));
        assert_eq!(h2, Heights { runs: 2.0 * 24.0, why: why_box_height(2), tasks: Some(86.0) });
        assert!(36.0 + h2.runs + h2.why + h2.tasks.unwrap() + 84.0 <= 300.0);
    }

    #[test]
    fn heights_drops_why_and_leaves_four_output_lines_when_very_low() {
        let why = why_box_height(12);
        // At least one line + padding (28 px) of "why here" stays; a smaller sliver becomes 0
        // and gives its remaining pixels to the output.
        let h_one_line = heights(245.0, 35.0, 84.0, 5, 24.0, why, Some(132.0));
        assert_eq!(h_one_line, Heights { runs: 48.0, why: 30.0, tasks: Some(48.0) });

        let h_sliver = heights(223.0, 35.0, 84.0, 5, 24.0, why, Some(132.0));
        assert_eq!(h_sliver, Heights { runs: 48.0, why: 0.0, tasks: Some(48.0) });

        // Tail order with 36 px touch rows: runs shrinks to 1 row before tasks leaves 2 rows,
        // tasks keeps a full task row (row + 4 = 40) at 207 px, and runs hits 0 before tasks drops further.
        let h_one_run = heights(243.0, 51.0, 84.0, 5, 36.0, why, Some(180.0));
        assert_eq!(h_one_run, Heights { runs: 36.0, why: 0.0, tasks: Some(72.0) });

        let h_touch = heights(207.0, 51.0, 84.0, 5, 36.0, why, Some(180.0));
        assert_eq!(h_touch, Heights { runs: 32.0, why: 0.0, tasks: Some(40.0) });
        assert!(h_touch.tasks.unwrap() >= 36.0 + 4.0);
        assert!(51.0 + h_touch.runs + h_touch.why + h_touch.tasks.unwrap() + 84.0 <= 207.0);

        let h_runs_zero = heights(170.0, 51.0, 84.0, 5, 36.0, why, Some(180.0));
        assert_eq!(h_runs_zero, Heights { runs: 0.0, why: 0.0, tasks: Some(35.0) });
    }

    #[test]
    fn heights_gives_no_height_to_runs_when_none_exist() {
        assert_eq!(heights(500.0, 34.0, 84.0, 0, 24.0, 0.0, None), Heights { runs: 0.0, why: 0.0, tasks: None });
        assert_eq!(heights(180.0, 34.0, 84.0, 0, 24.0, 100.0, None), Heights { runs: 0.0, why: 62.0, tasks: None });
        assert_eq!(heights(500.0, 34.0, 84.0, 1, 24.0, 0.0, None).runs, 24.0);
    }
}
