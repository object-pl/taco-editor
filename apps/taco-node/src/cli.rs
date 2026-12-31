//! The command line of the node: the arguments of `taco-node run`, shared by the headless
//! binary and the tray binary.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use taco_exec::WorkKind;
use taco_net::{Paths, RelayChoice};
use taco_node::caps::FormFactor;
use taco_node::score::BiddingProfile;
use taco_policy::MachineSettings;

use crate::groupdir::GroupDir;
use crate::log::Logger;
use crate::lsp_host::LspHostConfig;
use crate::runner::{Announce, RunConfig, stdout_sink};

pub const HELP: &str = "\
taco-node: the node process of a Taco group

  taco-node init   --group-dir DIR [--name NAME] [--recovery-code-file FILE]
                                                      create a group with this device as its first member.
                                                      Shows the 12-word recovery code once, only on a
                                                      terminal; otherwise writes it to FILE, a new file
                                                      only you can read, to be deleted once written down
  taco-node device --group-dir DIR                    create only a device key and print its id
  taco-node enroll --group-dir DIR --device ID [--name NAME]
                                                      add a device with an entry signed by this device
                                                      (any member that is not a browser), then copy
                                                      DIR/group.state to the new device
  taco-node id     --group-dir DIR                    print this device's id
  taco-node group list --group-dir DIR                the devices of the group: name, short id, whole id,
                                                      then the devices removed with the recovery code
  taco-node group remove NAME|ID --group-dir DIR [--only] [--yes] [--recovery-code-stdin]
                                                      remove a device with the recovery code, typed hidden
                                                      (or all of standard input, up to 4 KiB: the file
                                                      init wrote works as it is; needs --yes, since the
                                                      question reads the same input). The devices that
                                                      only it added go with it unless --only. The signed
                                                      list goes to DIR/group.state, through the node
                                                      when one runs on DIR, and from there to the other
                                                      devices. Asks first unless --yes. The device comes
                                                      back only by pairing again.
  taco-node run    --group-dir DIR [options]          host the node
  taco-node --version                                 print the version

run options:
  --repo DIR              checkout of the project: the session works on it, an announcement reads
                          the policy and HEAD from it (tasks run on snapshots in warm worktrees
                          under DIR/work, not here)
  --name NAME             name of this node in bids (default: the computer name)
  --bind IP:PORT          local address of the endpoint (default 0.0.0.0, random port)
  --relay none|public|public-nearest|URL
                          public (default): one public relay, the same for all devices; public-nearest: the
                          public relay with the lowest latency (devices may end up on different ones); none;
                          or the URL of your own relay (several separated by commas). Without it the file
                          DIR/relay (same text) is read.
  --paths auto|relay     auto (default): direct paths and the relay; relay: no IP transport at all, every
                          connection goes through the relay (needs a relay; for tests and for a network that
                          blocks UDP)
  --form-factor KIND      desktop, laptop, server or tablet (default laptop)
  --machine FILE          machine settings (default DIR/machine.toml if present)
  --gossip-ms N           gossip interval in milliseconds while something is going on (default 2000); an idle node gossips 150 times less often
  --session-remote URL    git remote for the session refs; needs --repo
                          (the token, if any, is read from TACO_SESSION_TOKEN)
  --peers-remote URL      git remote that holds refs/taco/<group>/peers (default: the session remote)
  --project-remote P=URL  fetch snapshots of project P from URL on this node, whatever the
                          announcer names (repeatable; a path or host valid on this machine)
  --cancel-grace-ms N     time a cancelled task gets to end before it is killed (default 5000)
  --announce \"CMD ARGS\"   announce one task (needs --repo); --kind build|test|format (default build),
                          --project NAME, --pin NODE, --expect N (nodes to wait for, default 2),
                          --snapshot COMMIT|wip (default: HEAD of --repo), --remote URL (where nodes
                          fetch the snapshot; default the session remote). The output streams here
                          live; Ctrl+C cancels the task on the node that runs it.
  --exit-when-done        leave when the announced task has ended
  --wait-for-group        a device that is in no group yet waits for one (paired from the editor or the tray) instead of
                          ending; what an editor starts when it needs the node
  --lsp-program NAME      language server clients may start on this node (repeatable), added to
                          `[lsp] programs` of machine.toml; with neither, only rust-analyzer. Bare names
                          resolved on the PATH; clients cannot give paths or arguments. The node serves
                          language servers to other devices (service taco/lsp/1) in the warm worktree.
  --lsp-linger-secs N     how long a server without a client stays alive (default 120)
  --web-workspace P=DIR   serve DIR as the working tree of project P to the browser (and to any device of the
                          group): files, and the language server of P runs in DIR
  --web-listen IP:PORT    serve the web bundle on this address (needs --web-assets)
  --web-assets DIR        the built bundle (scripts/build-web.sh writes web/dist)
  --web-pair-secs N       write a pairing code that works N seconds to DIR/pair.code (a new one after each
                          join); the browser pastes it to become a device of the group

The peers come from the signed list in refs/taco/<group>/peers on the session or peers remote
(every node publishes its address there) and from DIR/peers.txt, which is a bootstrap and wins for
a device in both (one line per peer: <device id> addr=IP:PORT).
`run` writes its own line to DIR/self.addr.
";

pub struct Args {
    pub command: String,
    pub flags: BTreeMap<String, Vec<String>>,
    pub switches: Vec<String>,
    /// The words after the command that are not flags: only `group` takes them (`group remove tablet`).
    pub words: Vec<String>,
}

/// The switches: flags without a value.
const SWITCHES: [&str; 5] = ["exit-when-done", "wait-for-group", "yes", "only", "recovery-code-stdin"];

pub fn parse(args: Vec<String>) -> Result<Args, String> {
    let mut iter = args.into_iter();
    let command = iter.next().unwrap_or_else(|| "help".into());
    let mut flags: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut switches = Vec::new();
    let mut words = Vec::new();
    while let Some(arg) = iter.next() {
        let Some(name) = arg.strip_prefix("--") else {
            if command == "group" {
                words.push(arg);
                continue;
            }
            return Err(format!("unexpected argument `{arg}`"));
        };
        if SWITCHES.contains(&name) {
            switches.push(name.to_owned());
        } else {
            let value = iter.next().ok_or_else(|| format!("`--{name}` needs a value"))?;
            flags.entry(name.to_owned()).or_default().push(value);
        }
    }
    Ok(Args { command, flags, switches, words })
}

impl Args {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.flags.get(name).and_then(|v| v.last()).map(String::as_str)
    }

    pub fn all(&self, name: &str) -> Vec<&str> {
        self.flags.get(name).map(|v| v.iter().map(String::as_str).collect()).unwrap_or_default()
    }

    pub fn need(&self, name: &str) -> Result<&str, String> {
        self.get(name).ok_or_else(|| format!("`--{name}` is required"))
    }

    pub fn group_dir(&self) -> Result<GroupDir, String> {
        Ok(GroupDir::new(self.need("group-dir")?))
    }
}

/// Parses the text of a `machine.toml`.
pub fn machine_settings_from(text: &str) -> Result<MachineSettings, String> {
    MachineSettings::from_toml(text).map_err(|e| e.to_string())
}

pub fn computer_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "node".into())
        .to_lowercase()
}

pub fn run_config(args: &Args) -> Result<RunConfig, String> {
    let group_dir = args.group_dir()?;
    let machine_path = args.get("machine").map(PathBuf::from).unwrap_or_else(|| group_dir.machine_settings_path());
    let machine = match std::fs::read_to_string(&machine_path) {
        Ok(text) => machine_settings_from(&text).map_err(|e| format!("{}: {e}", machine_path.display()))?,
        Err(_) if args.get("machine").is_none() => MachineSettings::default(),
        Err(e) => return Err(format!("{}: {e}", machine_path.display())),
    };
    let form_factor = match args.get("form-factor").unwrap_or("laptop") {
        "desktop" => FormFactor::Desktop,
        "laptop" => FormFactor::Laptop,
        "server" => FormFactor::Server,
        "tablet" => FormFactor::Tablet,
        other => return Err(format!("unknown form factor `{other}`")),
    };
    // `--relay` wins; without it the `relay` file of the group directory, then the public relays.
    let relay = match args.get("relay") {
        Some(text) => RelayChoice::parse(text).map_err(|e| e.to_string())?,
        None => group_dir.relay_setting().map_err(|e| e.to_string())?.unwrap_or_default(),
    };
    let paths = Paths::parse(args.get("paths").unwrap_or("auto")).map_err(|e| e.to_string())?;
    let bind: Option<SocketAddr> =
        args.get("bind").map(|b| b.parse().map_err(|e| format!("--bind: {e}"))).transpose()?;
    let gossip_ms: u64 = args.get("gossip-ms").unwrap_or("2000").parse().map_err(|e| format!("--gossip-ms: {e}"))?;
    let repo = args.get("repo").map(PathBuf::from);

    let announce = match args.get("announce") {
        None => None,
        Some(command) => {
            let mut words = command.split_whitespace().map(str::to_owned);
            let program = words.next().ok_or("--announce needs a command")?;
            let project = args
                .get("project")
                .map(str::to_owned)
                .or_else(|| repo.as_ref().and_then(|r| r.file_name()).map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "project".into());
            Some(Announce {
                program,
                args: words.collect(),
                kind: args.get("kind").unwrap_or("build").parse::<WorkKind>()?,
                project,
                pin: args.get("pin").map(str::to_owned),
                expect_members: args.get("expect").unwrap_or("2").parse().map_err(|e| format!("--expect: {e}"))?,
                profile: BiddingProfile::standard(),
                snapshot: args.get("snapshot").map(str::to_owned),
                remote: args.get("remote").map(str::to_owned),
                ..Announce::new("", &[], WorkKind::Build, "")
            })
        }
    };
    if announce.is_some() && repo.is_none() {
        return Err("--announce needs --repo".into());
    }
    let mut project_remotes = BTreeMap::new();
    for pair in args.all("project-remote") {
        let (project, url) =
            pair.split_once('=').ok_or_else(|| format!("--project-remote needs PROJECT=URL, got `{pair}`"))?;
        project_remotes.insert(project.to_owned(), url.to_owned());
    }
    let cancel_grace_ms: u64 =
        args.get("cancel-grace-ms").unwrap_or("5000").parse().map_err(|e| format!("--cancel-grace-ms: {e}"))?;
    let mut lsp = LspHostConfig::default();
    if let Some(secs) = args.get("lsp-linger-secs") {
        lsp.linger = Duration::from_secs(secs.parse().map_err(|e| format!("--lsp-linger-secs: {e}"))?);
    }
    lsp.programs.extend(args.all("lsp-program").into_iter().map(str::to_owned));
    let web = match args.get("web-workspace") {
        None => None,
        Some(pair) => {
            let (project, dir) =
                pair.split_once('=').ok_or_else(|| format!("--web-workspace needs PROJECT=DIR, got `{pair}`"))?;
            let mut web = crate::web::WebConfig::new(dir, project);
            web.listen =
                args.get("web-listen").map(|a| a.parse().map_err(|e| format!("--web-listen: {e}"))).transpose()?;
            web.assets = args.get("web-assets").map(PathBuf::from);
            web.pair_ttl = args
                .get("web-pair-secs")
                .map(|s| s.parse().map_err(|e| format!("--web-pair-secs: {e}")))
                .transpose()?;
            Some(web)
        }
    };
    Ok(RunConfig {
        group_dir,
        repo,
        name: match args.get("name") {
            Some(name) => name.to_owned(),
            None => {
                taco_pair::naming::set_chosen(machine.device.name.clone());
                taco_pair::naming::device_name()
            }
        },
        bind,
        relay,
        paths,
        form_factor,
        machine,
        gossip_interval: Duration::from_millis(gossip_ms),
        gossip_idle: None,
        background: taco_net::presence::Background::Idle,
        session_remote: args.get("session-remote").map(str::to_owned),
        session_token: std::env::var("TACO_SESSION_TOKEN").ok().filter(|t| !t.is_empty()),
        peers_remote: args.get("peers-remote").map(str::to_owned),
        peers_poll: Duration::from_secs(5),
        project_remotes,
        cancel_grace: Duration::from_millis(cancel_grace_ms),
        announce,
        exit_when_done: args.switches.iter().any(|s| s == "exit-when-done"),
        output: stdout_sink(),
        log: Logger::stderr(),
        web,
        lsp,
    })
}

/// `taco-node run` without a window: hosts the node until Ctrl+C (or the announced task ends).
/// What a service manager runs on Linux and what the tray binary runs where there is no tray.
pub fn run_headless(args: &Args) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let config = run_config(args)?;
    // Without a task to announce the node serves the editor of this device on the local link, as the tray does.
    if config.announce.is_none() && !config.exit_when_done {
        return serve_headless(config, args.switches.iter().any(|s| s == "wait-for-group"));
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build().map_err(io)?;
    runtime
        .block_on(crate::runner::run(config, async {
            let _ = tokio::signal::ctrl_c().await;
        }))
        .map_err(io)
        .and_then(|finished| match finished.and_then(|f| f.report) {
            Some(report) if report.exit_code != 0 => {
                Err(format!("the announced task exited with code {}", report.exit_code))
            }
            _ => Ok(()),
        })
}

/// What the editor is told while the node does not run for lack of a group.
const NO_GROUP: &str = "this device is not in a group yet";

/// The node for the editor of this device, without a window: the local link of [`crate::ipc`] is
/// open from the start; the node starts once the device is in a group, at once or, with `wait`, after
/// the editor paired it. Runs until Ctrl+C.
fn serve_headless(config: crate::runner::RunConfig, wait: bool) -> Result<(), String> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::ipc::{Hub, IpcServer, Services};
    use crate::node::Node;

    let io = |e: std::io::Error| e.to_string();
    let dir = config.group_dir.path().to_owned();
    let in_a_group = || dir.join("device.key").is_file() && dir.join("group.state").is_file();
    if !wait && !in_a_group() {
        // Load reports why: no device key, or not in a group.
        return config.group_dir.load().map(|_| ()).map_err(io);
    }
    let hub = Hub::new(NO_GROUP);
    let server = IpcServer::start(&dir, hub.clone()).map_err(io)?;
    let stop = Arc::new(AtomicBool::new(false));
    {
        let stop = stop.clone();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(io)?;
        std::thread::Builder::new()
            .name("taco-signal".into())
            .spawn(move || {
                runtime.block_on(async {
                    #[cfg(unix)]
                    {
                        use tokio::signal::unix::{SignalKind, signal};
                        if let Ok(mut term) = signal(SignalKind::terminate()) {
                            tokio::select! {
                                _ = tokio::signal::ctrl_c() => {}
                                _ = term.recv() => {}
                            }
                            return;
                        }
                    }
                    let _ = tokio::signal::ctrl_c().await;
                });
                stop.store(true, Ordering::SeqCst);
            })
            .map_err(io)?;
    }
    let mut config = Some(config);
    let mut node: Option<Node> = None;
    let mut result = Ok(());
    while !stop.load(Ordering::SeqCst) {
        if hub.shutdown_requested() {
            break;
        }
        if node.is_none()
            && in_a_group()
            && let Some(config) = config.take()
        {
            match Node::start(config) {
                Ok(n) => {
                    hub.serve(Services::of(&n));
                    node = Some(n);
                }
                Err(e) => {
                    result = Err(e.to_string());
                    break;
                }
            }
        }
        if let Some(request) = hub.take_leave() {
            let answer = crate::node::leave_group(&dir, node.take());
            hub.withdraw(NO_GROUP);
            // `config` went into the node that ran; a device that joins a group later is started by
            // starting the process again.
            request.answer(answer);
            continue;
        }
        if node.as_ref().is_some_and(Node::is_finished) {
            result = Err("the node stopped".to_owned());
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    hub.withdraw("the node is stopping");
    drop(server);
    if let Some(node) = node {
        node.stop().map_err(io)?;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn group_takes_words_and_the_other_commands_do_not() {
        let a = parse(words("group remove fake-tab --group-dir /tmp/g --yes")).unwrap();
        assert_eq!(a.command, "group");
        assert_eq!(a.words, ["remove", "fake-tab"]);
        assert_eq!(a.get("group-dir"), Some("/tmp/g"));
        assert!(a.switches.iter().any(|s| s == "yes"));
        assert!(parse(words("run stray --group-dir /tmp/g")).is_err(), "a word after run is a mistake");
    }
}
