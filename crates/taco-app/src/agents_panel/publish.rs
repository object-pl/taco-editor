//! "Push branch" and "Open pull request" in the review of an agent's branch. Both run on the node
//! that hosts the session (`git push -u`, `gh pr create`) and both leave the machine, so each one
//! opens a dialog first that names the node, the remote with its URL and the branches, and says
//! how many uncommitted files the push commits before it goes. Nothing is sent until the person
//! presses the dialog's confirm button.
//!
//! The pull request's URL comes back as a page card in the session's chat (the card of
//! `taco_propose_url`, never opened by itself) and as a "View pull request" button in the review.

use std::rc::Rc;

use taco_agents::publish::PublishInfo;
use taco_agents::{AgentRequest, AgentResponse};
use taco_ui::widgets::{ButtonKind, button, dialog};
use taco_ui::{Access, Cx, Element, Id, Role, div, text};

use super::{AgentsMsg, Event, Review};
use crate::app::{App, Msg, send};
use crate::view::modal_width;
use crate::web_panel::{UrlProposal, WebMsg};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishAction {
    Push,
    PullRequest,
}

pub(super) struct PublishDialog {
    node: String,
    agent: String,
    action: PublishAction,
    /// `None` while the node is asked.
    info: Option<PublishInfo>,
    error: Option<String>,
}

impl PublishDialog {
    /// The remote the confirm button would use; `None` hides the button.
    fn ready(&self) -> Option<&str> {
        let info = self.info.as_ref()?;
        let remote = info.remote.as_deref()?;
        match self.action {
            PublishAction::Push => Some(remote),
            PublishAction::PullRequest => (info.gh && info.pushed && info.uncommitted == 0).then_some(remote),
        }
    }
}

/// The id of the page card of a branch's pull request, one per branch.
fn proposal_id(branch: &str) -> String {
    format!("pull-request-{branch}")
}

fn files(n: usize) -> String {
    format!("{n} uncommitted {}", if n == 1 { "file" } else { "files" })
}

fn commits(n: usize) -> String {
    format!("{n} {}", if n == 1 { "commit" } else { "commits" })
}

impl App {
    pub(super) fn request_publish_info(&mut self, node: String, agent: String, remote: Option<String>) {
        self.agents.spawn(move |conn| {
            let result = match conn.call(&node, &AgentRequest::PublishInfo { agent: agent.clone(), remote }) {
                Ok(AgentResponse::PublishInfo(info)) => Ok(info),
                Ok(AgentResponse::Error(e)) | Err(e) => Err(e),
                Ok(_) => Err("the node answered something else".into()),
            };
            Event::PublishInfoLoaded { node, agent, result }
        });
    }

    pub(super) fn open_publish_dialog(&mut self, cx: &mut Cx, action: PublishAction) {
        let Some(review) = self.agents.review.as_ref().filter(|r| r.into.is_some()) else { return };
        let (node, agent) = (review.node.clone(), review.agent.clone());
        let remote = review.publish.as_ref().and_then(|i| i.remote.clone());
        self.agents.publish_restore_focus = cx.focused_id();
        self.agents.publish_dialog =
            Some(PublishDialog { node: node.clone(), agent: agent.clone(), action, info: None, error: None });
        cx.request_focus(Id::new("agent-publish-cancel"));
        self.request_publish_info(node, agent, remote);
    }

    pub(super) fn pick_publish_remote(&mut self, remote: String) {
        let Some(d) = self.agents.publish_dialog.as_mut() else { return };
        if d.info.as_ref().and_then(|i| i.remote.as_deref()) == Some(remote.as_str()) {
            return;
        }
        d.info = None;
        d.error = None;
        let (node, agent) = (d.node.clone(), d.agent.clone());
        self.request_publish_info(node, agent, Some(remote));
    }

    pub(super) fn cancel_publish(&mut self, cx: &mut Cx) {
        self.agents.publish_dialog = None;
        if let Some(id) = self.agents.publish_restore_focus.take() {
            cx.request_focus(id);
        }
    }

    pub(super) fn confirm_publish(&mut self, cx: &mut Cx) {
        let Some(d) = self.agents.publish_dialog.as_ref() else { return };
        let Some(remote) = d.ready().map(str::to_owned) else { return };
        let Some(info) = d.info.clone() else { return };
        let (node, agent, action) = (d.node.clone(), d.agent.clone(), d.action);
        self.cancel_publish(cx);
        let branch = info.branch.clone();
        match action {
            PublishAction::Push => {
                self.agents_say(format!("pushing {branch} to {remote}..."), false);
                self.agents.spawn(move |conn| {
                    let answer = conn.call(&node, &AgentRequest::Push { agent: agent.clone(), remote });
                    let said = super::said(answer, |r| match r {
                        AgentResponse::Pushed(p) if p.committed_files > 0 => Some(format!(
                            "committed {} and pushed {} to {} at {}",
                            files(p.committed_files),
                            p.branch,
                            p.remote,
                            p.commit
                        )),
                        AgentResponse::Pushed(p) => {
                            Some(format!("pushed {} to {} at {}", p.branch, p.remote, p.commit))
                        }
                        _ => None,
                    });
                    Event::Published { node, agent, said, pull_request: None }
                });
            }
            PublishAction::PullRequest => {
                self.agents_say(format!("opening a pull request from {branch} into {}...", info.base), false);
                self.agents.spawn(move |conn| {
                    let answer = conn.call(&node, &AgentRequest::OpenPullRequest { agent: agent.clone(), remote });
                    let (said, pull_request) = match answer {
                        Ok(AgentResponse::PullRequest(pr)) => {
                            (Ok(format!("opened pull request {} into {}: {}", pr.branch, pr.base, pr.url)), Some(pr))
                        }
                        Ok(AgentResponse::Error(e)) | Err(e) => (Err(e), None),
                        Ok(_) => (Err("the node answered something else".into()), None),
                    };
                    Event::Published { node, agent, said, pull_request }
                });
            }
        }
    }

    pub(super) fn on_publish_info(&mut self, node: String, agent: String, result: Result<PublishInfo, String>) {
        if let Some(d) = self.agents.publish_dialog.as_mut()
            && d.node == node
            && d.agent == agent
        {
            match &result {
                Ok(info) => {
                    d.info = Some(info.clone());
                    d.error = None;
                }
                Err(e) => d.error = Some(e.clone()),
            }
        }
        // A node older than the publish requests answers with an error: the review then has no
        // publish buttons.
        if let Some(review) = self.agents.review.as_mut()
            && review.node == node
            && review.agent == agent
            && review.into.is_some()
            && let Ok(info) = result
        {
            review.publish = Some(info);
        }
    }

    pub(super) fn on_published(
        &mut self,
        node: String,
        agent: String,
        said: Result<String, String>,
        pull_request: Option<taco_agents::publish::PullRequest>,
    ) {
        match said {
            Ok(m) => self.agents_say(m, false),
            Err(e) => self.agents_say(e, true),
        }
        if let Some(pr) = pull_request {
            self.propose_local_url(UrlProposal {
                id: proposal_id(&pr.branch),
                node: node.clone(),
                agent: agent.clone(),
                url: pr.url,
                title: Some(format!("Pull request: {} into {}", pr.branch, pr.base)),
                reason: Some(format!("Created with gh on {node}.")),
                dismissed: false,
                opened: false,
            });
        }
        let reviewing = self.agents.review.as_ref().is_some_and(|r| r.node == node && r.agent == agent);
        if reviewing {
            let remote = self.agents.review.as_ref().and_then(|r| r.publish.as_ref()).and_then(|i| i.remote.clone());
            self.request_publish_info(node, agent, remote);
        }
        self.force_agents_poll_now();
    }

    pub(crate) fn agents_publish_dialog_open(&self) -> bool {
        self.agents.publish_dialog.is_some()
    }

    /// The buttons of the review's header for its branch; none until the node said what it
    /// has, and none from a node that does not know the publish requests.
    pub(super) fn review_publish_buttons(&self, cx: &Cx, r: &Review) -> Vec<Element> {
        let q = self.queue;
        let Some(info) = r.publish.as_ref().filter(|_| r.into.is_some()) else { return Vec::new() };
        let mut out = Vec::new();
        let id = proposal_id(&info.branch);
        if self.web.proposals.iter().any(|p| p.node == r.node && p.agent == r.agent && p.id == id && !p.dismissed) {
            let (node, agent) = (r.node.clone(), r.agent.clone());
            out.push(button(cx, Id::new("review-view-pr"), "View pull request", ButtonKind::Ghost, move |cx| {
                send(cx, q, Msg::Web(WebMsg::OpenProposal { node: node.clone(), agent: agent.clone(), id: id.clone() }))
            }));
        }
        out.push(button(cx, Id::new("review-push"), "Push branch", ButtonKind::Secondary, move |cx| {
            send(cx, q, Msg::Agents(AgentsMsg::RequestPublish(PublishAction::Push)))
        }));
        if info.gh {
            out.push(button(cx, Id::new("review-open-pr"), "Open pull request", ButtonKind::Secondary, move |cx| {
                send(cx, q, Msg::Agents(AgentsMsg::RequestPublish(PublishAction::PullRequest)))
            }));
        }
        out
    }

    pub(crate) fn agents_publish_dialog_popup(&self, cx: &mut Cx) -> Option<Element> {
        let d = self.agents.publish_dialog.as_ref()?;
        let t = cx.theme.clone();
        let q = self.queue;
        let width = modal_width(cx, 460.0);
        let title = match d.action {
            PublishAction::Push => "Push branch",
            PublishAction::PullRequest => "Open pull request",
        };
        let mut body = div().col().gap(10.0).p(16.0);
        // Every line is a label of its own, so a screen reader reads the remote and the branch.
        let said = |s: String, style, color| {
            let label = Access::new(Role::Label).label(s.clone());
            text(s, style, color).wrapped().access(label)
        };
        let line = |s: String| said(s, t.ui_text(), t.text);
        let muted = |s: String| said(s, t.ui_text(), t.text_muted);
        let warn = |s: String| said(s, t.ui_text().weight(600), t.note);
        let mono = |s: String| said(s, t.small_mono(), t.text);
        let mut confirm_label = None;
        match (&d.info, &d.error) {
            (_, Some(e)) => body = body.child(warn(e.clone())),
            (None, None) => body = body.child(muted(format!("Reading the repository on {}...", d.node))),
            (Some(info), None) => {
                body = body.child(mono(format!("{} on {}", info.branch, d.node)));
                if info.remotes.len() > 1 {
                    let chips = info.remotes.iter().map(|name| {
                        let selected = info.remote.as_deref() == Some(name.as_str());
                        let pick = name.clone();
                        div()
                            .id(Id::new("agent-publish-remote").with(name))
                            .focusable()
                            .key_context("Button")
                            .row()
                            .items_center()
                            .h(t.control_height())
                            .px(8.0)
                            .no_shrink()
                            .bg(if selected { t.selection } else { t.paper })
                            .hover_bg(if selected { t.selection } else { t.hover })
                            .active_bg(t.control_active())
                            .focus_ring(t.focus)
                            .child(text(name, t.small_mono(), t.text))
                            .on_click({
                                let pick = pick.clone();
                                move |cx, _| send(cx, q, Msg::Agents(AgentsMsg::PickPublishRemote(pick.clone())))
                            })
                            .on_action("button::press", move |cx| {
                                send(cx, q, Msg::Agents(AgentsMsg::PickPublishRemote(pick.clone())))
                            })
                            .access(Access::new(Role::Button).label(format!("Remote {name}")).toggled(selected))
                    });
                    body = body.child(
                        div()
                            .row()
                            .items_center()
                            .gap(6.0)
                            .wrap_children()
                            .child(muted("Remote:".into()))
                            .children(chips),
                    );
                }
                match &info.remote {
                    None => body = body.child(warn(format!(
                        "The repository on {} has no remote. Add one with git remote add on the node and open this dialog again.",
                        d.node
                    ))),
                    Some(remote) => {
                        body = body.child(mono(format!("Remote {remote}: {}", info.remote_url)));
                        match d.action {
                            PublishAction::Push => {
                                if info.uncommitted > 0 {
                                    body = body.child(warn(format!(
                                        "{} will be committed first on {} as \"Work of agent {}\".",
                                        files(info.uncommitted),
                                        info.branch,
                                        d.agent
                                    )));
                                }
                                let sent = info.ahead + usize::from(info.uncommitted > 0);
                                body = body.child(if info.pushed && sent == 0 {
                                    muted(format!("{remote} already has {} at its last commit.", info.branch))
                                } else {
                                    line(format!(
                                        "git push -u {remote} {} sends {} and sets {remote} as the branch's upstream.",
                                        info.branch,
                                        commits(sent)
                                    ))
                                });
                                confirm_label = Some(format!("Push to {remote}"));
                            }
                            PublishAction::PullRequest => {
                                body = body.child(line(format!(
                                    "gh pr create on {} opens a pull request from {} into {} on {remote}. The title and the description come from the branch's commits.",
                                    d.node, info.branch, info.base
                                )));
                                if d.ready().is_some() {
                                    confirm_label = Some("Create pull request".to_owned());
                                } else if !info.gh {
                                    body = body.child(warn(format!("The GitHub CLI gh is not installed on {}.", d.node)));
                                } else {
                                    let why = if info.uncommitted > 0 {
                                        format!("{} has {} that are not pushed.", info.branch, files(info.uncommitted))
                                    } else {
                                        format!("{remote} does not have {} at its last commit.", info.branch)
                                    };
                                    body = body.child(warn(format!("{why} Push the branch first.")));
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut buttons = Vec::new();
        if let Some(label) = confirm_label {
            buttons.push(button(cx, Id::new("agent-publish-confirm"), &label, ButtonKind::Primary, move |cx| {
                send(cx, q, Msg::Agents(AgentsMsg::ConfirmPublish))
            }));
        }
        buttons.push(button(cx, Id::new("agent-publish-cancel"), "Cancel", ButtonKind::Ghost, move |cx| {
            send(cx, q, Msg::Agents(AgentsMsg::CancelPublish))
        }));
        let content =
            div().col().w(width).child(body).child(div().h(1.0).bg(t.line).no_shrink()).child(
                div().row().items_center().justify_end().gap(8.0).px(16.0).py(10.0).bg(t.raised).children(buttons),
            );
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Agents(AgentsMsg::CancelPublish)));
        Some(dialog(cx, Id::new("agent-publish-dialog"), title, dismiss, content))
    }
}
