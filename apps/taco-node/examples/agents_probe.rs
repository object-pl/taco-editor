//! Talks to the agents of the group without an editor: the check of `taco/agents/1` by hand.
//!
//!   cargo run -p taco-node-runner --example agents_probe -- --group-dir DIR COMMAND [ARGS]
//!
//! DIR is the group directory of this device (`device.key`, `group.state`, `peers.txt`); the probe
//! is a tablet-like node that takes no work. Commands (every one that names an agent goes to the
//! node that hosts it, `--node NAME`, the first node that hosts agents by default):
//!
//! ```text
//! list                          the agents and their state
//! start NAME KIND REPO [TASK]   starts an agent on the node `place` chooses
//! prompt NAME TEXT              sends a prompt
//! approvals                     the requests that wait, with the proposed edit
//! allow ID | reject ID          signs the decision with this device's key and sends it
//! activity NAME                 what the agent said and did
//! review NAME                   the files of the agent's branch against its base
//! accept NAME [MESSAGE]         merges the branch into the repository's checked out branch
//! stop NAME | cancel NAME
//! ```

use std::time::{Duration, Instant};

use taco_agents::model::OptionKind;
use taco_agents::{AgentRequest, AgentResponse, Outcome, PendingView, StartSpec};
use taco_net::RelayChoice;
use taco_node::caps::FormFactor;
use taco_node_runner::groupdir::GroupDir;
use taco_node_runner::node::Node;
use taco_node_runner::runner::RunConfig;
use taco_policy::MachineSettings;

fn main() -> Result<(), String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut take = |name: &str| -> Option<String> {
        let at = args.iter().position(|a| a == &format!("--{name}"))?;
        args.remove(at);
        (at < args.len()).then(|| args.remove(at))
    };
    let group_dir = take("group-dir").ok_or("--group-dir is required")?;
    let pinned = take("node");
    let seconds: u64 = take("seconds").and_then(|s| s.parse().ok()).unwrap_or(30);
    let command = args.first().cloned().ok_or("a command is required (see the top of the file)")?;
    let rest = &args[1..];

    let dir = GroupDir::new(&group_dir);
    let key = dir.load().map_err(|e| e.to_string())?.device;
    let mut config = RunConfig::new(dir, "probe");
    config.form_factor = FormFactor::Tablet;
    config.relay = RelayChoice::None;
    config.machine = MachineSettings::from_toml("[[exclude]]\nkind = \"agent\"\n").map_err(|e| e.to_string())?;
    let node = Node::start(config).map_err(|e| e.to_string())?;
    let connector = node.agents_connector();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let host = loop {
        if let Some(n) = connector.nodes().into_iter().find(|n| pinned.as_ref().is_none_or(|p| p == n)) {
            break n;
        }
        if Instant::now() > deadline {
            return Err(format!("no node that hosts agents answered in {seconds} s"));
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let call = |request: AgentRequest| -> Result<AgentResponse, String> {
        match connector.call(&host, &request)? {
            AgentResponse::Error(e) => Err(e),
            other => Ok(other),
        }
    };
    let arg = |i: usize, what: &str| rest.get(i).cloned().ok_or_else(|| format!("{what} is required"));

    match command.as_str() {
        "list" => {
            let AgentResponse::Agents(all) = call(AgentRequest::List)? else { return Err("unexpected answer".into()) };
            for a in all {
                println!(
                    "{} on {} [{}] {:?} files={:?} tokens={:?} cost={:?} waiting={}",
                    a.name,
                    a.node,
                    a.branch,
                    a.status,
                    a.changed_files,
                    a.tokens.map(|t| t.spent),
                    a.cost.map(|c| c.amount),
                    a.pending_approvals
                );
            }
        }
        "start" => {
            let repo = arg(2, "REPO")?;
            let target = connector.place(&repo)?;
            println!("placed on {target}");
            let spec = StartSpec {
                name: arg(0, "NAME")?,
                kind: arg(1, "KIND")?,
                repo,
                base: String::new(),
                task: rest.get(3).cloned().unwrap_or_default(),
                title: None,
            };
            connector.call(&target, &AgentRequest::Start(spec))?;
            println!("started");
        }
        "prompt" => {
            call(AgentRequest::Prompt { agent: arg(0, "NAME")?, text: arg(1, "TEXT")? })?;
        }
        "approvals" => {
            let AgentResponse::Approvals(all) = call(AgentRequest::Approvals)? else { return Err("unexpected".into()) };
            for p in all {
                println!(
                    "#{} {} asks {} ({}) paths={:?} outside={}",
                    p.id, p.agent, p.title, p.kind, p.paths, p.outside_worktree
                );
                for e in &p.edits {
                    println!("   edit {} old={:?} new={:?}", e.path, e.old.as_ref().map(String::len), e.new.len());
                }
            }
        }
        "allow" | "reject" => {
            let id: u64 = arg(0, "ID")?.parse().map_err(|_| "ID is a number")?;
            let AgentResponse::Approvals(all) = call(AgentRequest::Approvals)? else { return Err("unexpected".into()) };
            let view: PendingView = all.into_iter().find(|p| p.id == id).ok_or("no such request waits")?;
            let wanted = if command == "allow" { OptionKind::AllowOnce } else { OptionKind::RejectOnce };
            let option = view.option(wanted).ok_or("the agent does not offer that answer")?;
            let signed = view.sign(&key, Outcome::Selected(option.id.clone())).map_err(|e| e.to_string())?;
            call(AgentRequest::Decide { signed })?;
            println!("{command}ed #{id}");
        }
        "activity" => {
            let AgentResponse::Activity { lines, .. } =
                call(AgentRequest::Activity { agent: arg(0, "NAME")?, since: 0 })?
            else {
                return Err("unexpected".into());
            };
            lines.iter().for_each(|l| println!("{l}"));
        }
        "review" => {
            let AgentResponse::Review(r) = call(AgentRequest::Review { agent: arg(0, "NAME")? })? else {
                return Err("unexpected".into());
            };
            println!("{} against {} ({})", r.branch, r.into, r.base);
            r.files.iter().for_each(|f| println!("  {} {}", f.kind.as_str(), f.path));
        }
        "accept" => {
            let message = rest.get(1).cloned().unwrap_or_default();
            let AgentResponse::Accepted(a) = call(AgentRequest::Accept { agent: arg(0, "NAME")?, message })? else {
                return Err("unexpected".into());
            };
            println!("merged into {} as {} ({} files)", a.into, a.commit, a.files);
        }
        "stop" => drop(call(AgentRequest::Stop { agent: arg(0, "NAME")? })?),
        "cancel" => drop(call(AgentRequest::Cancel { agent: arg(0, "NAME")? })?),
        other => return Err(format!("unknown command `{other}`")),
    }
    Ok(())
}
