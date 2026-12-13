//! Scenarios about the recovery code of a group (`tests/features/recovery_code.feature`): the
//! window of the editor that shows the code once when a group is created, `taco-node init` and the
//! code on a terminal or in a new file, and member lists and peer lists on the session remote that
//! no device can use against the group.
//!
//! The editor runs headless on a group folder with a device in no group. The words of the code are
//! learned the way a screen reader user learns them: "Read the words aloud" puts them into the value
//! of the group "Recovery code, 12 words". Trees taken before that are kept and checked once the
//! words are known. A node "holds the words" when its text has a number followed by the word of
//! that number ("3 abandon") or two words of the code one after the other, in the order of the code.
//!
//! The remote scenarios use a bare git repository on this machine and `PeerRemote` of each device,
//! as the peer list scenarios of `encrypted_traffic.feature` do. A forged list is written to the
//! members ref with `git hash-object` and `git update-ref`, as anyone with write access to the
//! remote could.
//!
//! | Step | Meaning |
//! |------|---------|
//! | `Given the editor of a device in no group shows the Group panel` | an empty group folder, the editor on it without a node, Ctrl+Alt+G |
//! | `Then the group "x" holds none of the words of the code` | the group has no value, no node holds the words; the tree is kept for a later check |
//! | `Then the group "x" holds the 12 words of the code` | its value is "1 w, 2 w, ..." and the words are a valid code; the kept trees did not hold them |
//! | `When I tick "x" and type back the words asked for` | ticks the check box, types word N into each password input "Word N" |
//! | `Then this device is in no group` / `this device is in the group whose id is the public key of the 12 words` | the group folder on disk |
//! | `Then no node of the tree holds the words of the code` | the current tree |
//! | `Given an empty group folder` / `a file "x" with the text "y" in the folder for code files` | temporary folders |
//! | `When "taco-node init ..." runs on the empty group folder` / `... with --recovery-code-file "x"` | the binary, output in pipes |
//! | `Then the command fails and its error contains "x"` | exit status and stderr of the last run |
//! | `Then the empty group folder holds no group` / `the file "x" holds the recovery code of the group in the folder` / `the file "x" still holds "y"` | files on disk |
//! | `Then the output of the command does not hold the words of the code` | stdout and stderr of the last run |
//! | `Then on Unix, only the owner can read or write the file "x"` | mode 0600; nothing to check on other systems |
//! | `Given a git remote on this machine that holds the member lists of a group of three devices: "a", "b" and "c"` | bare repository, the group, "a" writes the members ref |
//! | `When "b" puts on the members ref a list of the next epoch that removes "a" and adds a new key, signed with its own device key` / `... the recovery key of another group` | the forged blob replaces the ref |
//! | `When "a" and "c" read the members ref` | each merges what the ref holds into its own state |
//! | `Then the group of "a" is at epoch 1 and admits "a", "b" and "c"` / `neither admits the key that "b" added` | the states of the readers |
//! | `Given each of them has published its address to the peer list` / `the peer list on the remote now is kept` | `PeerRemote::publish`, the blob id of the peers ref |
//! | `When "b" is removed with the recovery code on "a" and "c" takes the new list` | `remove_with_code` on "a", "c" merges the state of "a" |
//! | `When "a" publishes its address again` / `the kept peer list is put back on the remote` | `publish`, `git update-ref` |
//! | `Then "c" reads the peer list as one of an earlier epoch and takes no address from it` | `ListRead::stale`, no peers |

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use cucumber::step::Context;
use futures::future::LocalBoxFuture;
use taco_app::identity::GroupDir;
use taco_automation::protocol::NodeInfo;
use taco_automation::{ActionKind, Target, TreeSnapshot};
use taco_identity::{
    DeviceKey, GroupId, GroupState, ListMember, MemberList, MemberLists, RecoveryCode, RecoveryKey, Signed,
};
use taco_net::PeerAddr;
use taco_node_runner::peerlist::PeerRemote;

use crate::encrypted::TempDir;
use crate::headless::HeadlessDriver;
use crate::project::Project;
use crate::world::TacoWorld;

/// What the scenarios of the feature keep between steps.
#[derive(Default)]
pub struct RecoveryScene {
    /// The group folder of the device: the editor's, or the one `taco-node init` runs on.
    folder: Option<TempDir>,
    /// Where the code files of `--recovery-code-file` go, beside the group folder.
    files: Option<TempDir>,
    /// The words of the code, once the scenario knows them.
    words: Option<Vec<String>>,
    /// Trees taken before the words were known.
    unread: Vec<TreeSnapshot>,
    /// Exit status, stdout and stderr of the last `taco-node` run.
    pub(crate) output: Option<(bool, String, String)>,
    remote: Option<RemoteScene>,
}

/// A group of devices with a bare repository as their session remote.
struct RemoteScene {
    bare: PathBuf,
    group: GroupId,
    recovery: RecoveryKey,
    names: Vec<String>,
    keys: Vec<DeviceKey>,
    /// Each device's own copy of the group state.
    states: Vec<GroupState>,
    remotes: Vec<PeerRemote>,
    /// The key a forged list added.
    forged_key: Option<DeviceKey>,
    /// The blob id the peers ref pointed at when it was kept.
    kept_peers: Option<String>,
    /// First the remotes above go, then the folder.
    _dir: TempDir,
}

impl RemoteScene {
    fn index(&self, name: &str) -> usize {
        self.names.iter().position(|n| n == name).unwrap_or_else(|| panic!("no device {name:?} in {:?}", self.names))
    }
}

fn scene(w: &mut TacoWorld) -> &mut RecoveryScene {
    w.recovery.get_or_insert_with(RecoveryScene::default)
}

fn folder(w: &mut TacoWorld) -> PathBuf {
    scene(w).folder.as_ref().expect("this step needs a group folder").path().to_owned()
}

fn code_file(w: &mut TacoWorld, name: &str) -> PathBuf {
    scene(w).files.as_ref().expect("this step needs: Given an empty group folder").path().join(name)
}

fn remote(w: &mut TacoWorld) -> &mut RemoteScene {
    scene(w).remote.as_mut().expect("this step needs: Given a git remote on this machine that holds the member lists")
}

/// The words of a node's texts, lower case, numbers kept as words.
fn tokens(n: &NodeInfo) -> Vec<String> {
    let mut out = Vec::new();
    for part in [&n.label, &n.value, &n.text, &n.description].into_iter().flatten() {
        out.extend(
            part.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).map(|t| t.to_ascii_lowercase()),
        );
    }
    out
}

/// Whether a text holds words of the code: "N word-N", or word i followed by word i+1.
pub(crate) fn holds_words(tokens: &[String], words: &[String]) -> bool {
    tokens.windows(2).any(|pair| {
        let numbered =
            pair[0].parse::<usize>().ok().is_some_and(|i| i >= 1 && i <= words.len() && pair[1] == words[i - 1]);
        let in_order = words.windows(2).any(|w| pair[0] == w[0] && pair[1] == w[1]);
        numbered || in_order
    })
}

fn text_tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric()).filter(|t| !t.is_empty()).map(|t| t.to_ascii_lowercase()).collect()
}

/// The first node of a tree that holds the words, as its dump line.
fn node_with_words(tree: &TreeSnapshot, words: &[String]) -> Option<String> {
    tree.nodes
        .iter()
        .find(|n| holds_words(&tokens(n), words))
        .map(|n| format!("{} {:?} {:?}", n.role, n.label, n.value))
}

fn git(dir: &Path, args: &[&str], input: Option<&[u8]>) -> String {
    use std::io::Write as _;
    use std::process::Stdio;
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("git runs");
    let mut stdin = child.stdin.take().expect("the standard input of git");
    if let Some(bytes) = input {
        stdin.write_all(bytes).expect("git reads its input");
    }
    drop(stdin);
    let out = child.wait_with_output().expect("git ends");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

macro_rules! step {
    ($name:ident, |$w:ident, $a:ident| $body:block) => {
        fn $name<'a>($w: &'a mut TacoWorld, ctx: Context) -> LocalBoxFuture<'a, ()> {
            Box::pin(async move {
                let $a: Vec<String> = ctx.matches.iter().skip(1).map(|(_, m)| m.to_string()).collect();
                let _ = &$a;
                $body
            })
        }
    };
}

// ---------------------------------------------------------------------------------------------
// The window that shows the code when a group is created

step!(editor_in_no_group, |w, a| {
    let dir = TempDir::new("no-group");
    let path = dir.path().to_owned();
    scene(w).folder = Some(dir);
    w.driver = None;
    let project = Project::demo_in_temp();
    let mut host = crate::project::quiet_host();
    host.identity = Some(path);
    let d = HeadlessDriver::start_with_connectors(project.dir(), host, taco_app::Connectors::default());
    w.project = Some(project);
    w.driver = Some(Box::new(d));
    w.eventually("the file tree to list README.md", |t| t.find("tree item", "README.md").map(|_| ()));
    w.driver().key("ctrl-alt-g").expect("show the group");
    w.eventually("the button \"Pair a device\" of the Group panel", |t| t.find("button", "Pair a device").map(|_| ()));
});

step!(group_holds_no_words, |w, a| {
    let label = a[0].clone();
    let tree = w.eventually(&format!("the group {label:?} without a value"), |t| {
        let node = t.find("group", &label)?;
        node.value.as_deref().unwrap_or("").is_empty().then(|| t.clone())
    });
    let spoken = regex::Regex::new(r"\b1 [a-z]+, 2 [a-z]+").unwrap();
    for n in &tree.nodes {
        for part in [&n.label, &n.value, &n.text, &n.description].into_iter().flatten() {
            assert!(!spoken.is_match(part), "a node reads out numbered words: {} {part:?}", n.role);
        }
    }
    if let Some(words) = scene(w).words.clone()
        && let Some(n) = node_with_words(&tree, &words)
    {
        panic!("a node holds the words of the code: {n}");
    }
    scene(w).unread.push(tree);
});

step!(group_holds_words, |w, a| {
    let label = a[0].clone();
    let value = w.eventually(&format!("the group {label:?} with the words as its value"), |t| {
        t.find("group", &label).and_then(|n| n.value.clone()).filter(|v| !v.is_empty())
    });
    let mut words = Vec::new();
    for (i, item) in value.split(", ").enumerate() {
        let (n, word) = item.split_once(' ').unwrap_or_else(|| panic!("not \"N word\": {item:?} in {value:?}"));
        assert_eq!(n, (i + 1).to_string(), "the words are numbered from 1 in order: {value:?}");
        words.push(word.to_owned());
    }
    assert_eq!(words.len(), 12, "12 words: {value:?}");
    RecoveryCode::parse(&words.join(" "))
        .unwrap_or_else(|e| panic!("the words are not a recovery code ({e}): {value:?}"));
    let s = scene(w);
    for tree in &s.unread {
        if let Some(n) = node_with_words(tree, &words) {
            panic!("before the words were read aloud, a node held them: {n}");
        }
    }
    s.words = Some(words);
});

step!(confirm_written_and_type_back, |w, a| {
    let words = scene(w).words.clone().expect("this step needs the words read aloud first");
    let tick = a[0].clone();
    w.eventually(&format!("the check box {tick:?}"), |t| t.find("check box", &tick).map(|_| ()));
    w.driver().act(&Target::find("check box", &tick), ActionKind::Click).expect("tick");
    let asked: Vec<(String, usize)> = w.eventually("the fields \"Word N\"", |t| {
        let re = regex::Regex::new(r"^Word (\d+)$").unwrap();
        let fields: Vec<(String, usize)> = t
            .by_role("password input")
            .iter()
            .filter_map(|n| {
                let label = n.label.clone()?;
                let k = re.captures(&label)?[1].parse().ok()?;
                Some((label, k))
            })
            .collect();
        (fields.len() == 2).then_some(fields)
    });
    for (label, k) in asked {
        assert!((1..=12).contains(&k), "{label}");
        w.driver().act(&Target::find("password input", &label), ActionKind::Click).expect("click the field");
        w.driver().text(&words[k - 1]).expect("type the word");
    }
});

step!(in_no_group, |w, a| {
    w.driver().wait(Duration::from_secs(1));
    let dir = folder(w);
    assert!(!GroupDir::new(&dir).has_group(), "a group exists in {}", dir.display());
    assert!(!dir.join("group.state").exists(), "group.state was written");
});

step!(in_group_of_words, |w, a| {
    let words = scene(w).words.clone().expect("this step needs the words read aloud first");
    let want = RecoveryCode::parse(&words.join(" ")).expect("a code").key().id();
    let dir = GroupDir::new(folder(w));
    let deadline = Instant::now() + w.settings.wait;
    loop {
        match dir.read_state() {
            Ok(state) => {
                assert!(state.group() == want, "the group id is not the public key of the words that were shown");
                break;
            }
            Err(e) if Instant::now() >= deadline => panic!("no group in the folder: {e}"),
            Err(_) => w.driver().wait(Duration::from_millis(200)),
        }
    }
});

step!(tree_lacks_words, |w, a| {
    let words = scene(w).words.clone().expect("this step needs the words of the code");
    let tree = w.tree();
    if let Some(n) = node_with_words(&tree, &words) {
        panic!("a node holds the words of the code: {n}");
    }
});

// ---------------------------------------------------------------------------------------------
// taco-node init

step!(empty_group_folder, |w, a| {
    let s = scene(w);
    s.folder = Some(TempDir::new("init"));
    s.files = Some(TempDir::new("code-files"));
});

step!(file_beside, |w, a| {
    let path = code_file(w, &a[0]);
    std::fs::write(&path, &a[1]).expect("the file");
});

step!(run_init, |w, a| {
    let dir = folder(w);
    scene(w).output = Some(crate::group_steps::run_node_command(&a[0], &[], &dir, None));
});

step!(run_init_with_file, |w, a| {
    let (dir, file) = (folder(w), code_file(w, &a[1]));
    let extra = vec!["--recovery-code-file".into(), file.into_os_string()];
    scene(w).output = Some(crate::group_steps::run_node_command(&a[0], &extra, &dir, None));
});

step!(folder_has_no_group, |w, a| {
    let dir = folder(w);
    assert!(!GroupDir::new(&dir).has_group(), "a group exists in {}", dir.display());
    assert!(!dir.join("group.state").exists(), "group.state was written");
});

step!(file_holds_code, |w, a| {
    let text = std::fs::read_to_string(code_file(w, &a[0])).expect("the code file");
    let words: Vec<String> = text.split_whitespace().map(str::to_ascii_lowercase).collect();
    let code =
        RecoveryCode::parse(&words.join(" ")).unwrap_or_else(|e| panic!("the file holds no recovery code ({e})"));
    let state = GroupDir::new(folder(w)).read_state().expect("the group state of the folder");
    assert!(code.key().id() == state.group(), "the code in the file is not the code of the group in the folder");
    scene(w).words = Some(words);
});

step!(file_still_holds, |w, a| {
    let text = std::fs::read_to_string(code_file(w, &a[0])).expect("the file");
    assert_eq!(text, a[1], "the file was changed");
});

step!(output_lacks_words, |w, a| {
    let words = scene(w).words.clone().expect("this step needs the words of the code");
    let (_, stdout, stderr) = crate::group_steps::last_output(w);
    assert!(!holds_words(&text_tokens(&stdout), &words), "the output holds the words of the code:\n{stdout}");
    assert!(!holds_words(&text_tokens(&stderr), &words), "the error output holds the words of the code:\n{stderr}");
});

step!(owner_only, |w, a| {
    let path = code_file(w, &a[0]);
    let meta = std::fs::metadata(&path).expect("the file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600, "the mode of {}", path.display());
    }
    // Other systems have no mode bits to check; the file exists.
    let _ = meta;
});

// ---------------------------------------------------------------------------------------------
// The members ref and the peer list on the remote

step!(remote_with_members, |w, a| {
    let dir = TempDir::new("members");
    let bare = dir.path().join("remote.git");
    let ok = Command::new("git").args(["init", "-q", "--bare"]).arg(&bare).status().expect("git").success();
    assert!(ok, "git init --bare");
    let names: Vec<String> = a.clone();
    let keys: Vec<DeviceKey> = names.iter().map(|_| DeviceKey::generate()).collect();
    let recovery = RecoveryKey::generate();
    let mut state = GroupState::create(&recovery, &keys[0], &names[0], 1).expect("a group");
    for (key, name) in keys.iter().zip(&names).skip(1) {
        state.add_device(&keys[0], key.id(), name, 2).expect("an Add of the first device");
    }
    let group = state.group();
    let url = bare.to_string_lossy().into_owned();
    let remotes: Vec<PeerRemote> = (0..names.len())
        .map(|i| {
            let git_dir = dir.path().join(format!("device{i}.git"));
            PeerRemote::new(&url, None, &git_dir, &group).expect("a peer remote")
        })
        .collect();
    let mut states: Vec<GroupState> = names.iter().map(|_| state.clone()).collect();
    remotes[0].sync_members(&mut states[0]).expect("the first device writes the members ref");
    assert!(remotes[0].member_lists().expect("the members ref").is_some(), "the members ref was written");
    scene(w).remote = Some(RemoteScene {
        bare,
        group,
        recovery,
        names,
        keys,
        states,
        remotes,
        forged_key: None,
        kept_peers: None,
        _dir: dir,
    });
});

step!(forge_members_ref, |w, a| {
    let r = remote(w);
    let (by, target) = (r.index(&a[0]), r.index(&a[1]));
    let added = DeviceKey::generate();
    let list = MemberList {
        group: r.group,
        epoch: r.states[by].epoch() + 1,
        members: vec![
            ListMember { id: r.keys[by].id(), added_by: Vec::new(), browser: false, added_at: 3 },
            ListMember { id: added.id(), added_by: vec![r.keys[by].id()], browser: false, added_at: 3 },
        ],
        removed: vec![r.keys[target].id()],
        removed_unlisted: Vec::new(),
        recovery: Vec::new(),
        written_at: 3,
    };
    let signed = match a[2].as_str() {
        "its own device key" => Signed::sign(&r.keys[by], &list),
        "the recovery key of another group" => Signed::sign(&RecoveryKey::generate(), &list),
        other => panic!("unknown signer {other:?}"),
    }
    .expect("a signed list");
    let blob = MemberLists { group: r.group, lists: vec![signed], removals: Vec::new() }.to_bytes().expect("the lists");
    let id = git(&r.bare, &["hash-object", "-w", "--stdin"], Some(&blob));
    git(&r.bare, &["update-ref", &taco_net::members_ref(&r.group), &id], None);
    r.forged_key = Some(added);
});

step!(read_members_ref, |w, a| {
    let r = remote(w);
    for name in [&a[0], &a[1]] {
        let i = r.index(name);
        let lists = r.remotes[i].member_lists().expect("the members ref can be read").expect("a members ref");
        // A list that does not verify is dropped in the merge; an error is a refusal, which changes nothing either.
        let _ = r.states[i].merge_member_lists(&lists);
    }
});

step!(group_at_epoch_admits, |w, a| {
    let r = remote(w);
    let i = r.index(&a[0]);
    let want: u64 = a[1].parse().expect("an epoch");
    assert_eq!(r.states[i].epoch(), want, "the epoch of {}", a[0]);
    for name in &a[2..] {
        let id = r.keys[r.index(name)].id();
        assert!(r.states[i].admits(&id), "{} does not admit {name}", a[0]);
        assert!(!r.states[i].is_removed(&id), "{} counts {name} as removed", a[0]);
    }
});

step!(neither_admits_forged, |w, a| {
    let r = remote(w);
    let added = r.forged_key.as_ref().expect("a forged list").id();
    for (state, name) in r.states.iter().zip(&r.names) {
        assert!(!state.admits(&added), "{name} admits the key the forged list added");
    }
});

fn address(i: usize, key: &DeviceKey) -> PeerAddr {
    PeerAddr {
        device: key.id(),
        relay: Some("https://relay.example/".into()),
        direct: vec![format!("192.0.2.{}:4433", 20 + i).parse().unwrap()],
    }
}

step!(each_publishes, |w, a| {
    let r = remote(w);
    for i in 0..r.names.len() {
        r.remotes[i].publish(&r.keys[i], &r.states[i], address(i, &r.keys[i]), 10 + i as u64).expect("published");
    }
});

step!(keep_peer_list, |w, a| {
    let r = remote(w);
    let id = git(&r.bare, &["rev-parse", &taco_net::peers_ref(&r.group)], None);
    r.kept_peers = Some(id);
});

step!(remove_on_and_take, |w, a| {
    let r = remote(w);
    let (target, on, other) = (r.index(&a[0]), r.index(&a[1]), r.index(&a[2]));
    let id = r.keys[target].id();
    r.states[on].remove_with_code(&r.recovery, &[id], 20).expect("a removal with the code");
    let newer = r.states[on].clone();
    r.states[other].merge(&newer).expect("the other device takes the list");
    assert!(!r.states[other].admits(&id), "{} still admits {}", a[2], a[0]);
});

step!(publishes_again, |w, a| {
    let r = remote(w);
    let i = r.index(&a[0]);
    r.remotes[i].publish(&r.keys[i], &r.states[i], address(i, &r.keys[i]), 30).expect("published again");
});

step!(put_back_peer_list, |w, a| {
    let r = remote(w);
    let id = r.kept_peers.clone().expect("a kept peer list");
    git(&r.bare, &["update-ref", &taco_net::peers_ref(&r.group), &id], None);
});

step!(reads_stale, |w, a| {
    let r = remote(w);
    let i = r.index(&a[0]);
    let read = r.remotes[i].load(&r.keys[i], &r.states[i]).expect("the peer list can be read");
    assert!(read.stale, "{} did not see the peer list as one of an earlier epoch: {read:?}", a[0]);
    let peers = r.remotes[i].peers(&r.keys[i], &r.states[i]).expect("the peers");
    assert!(peers.is_empty(), "{} took addresses from the earlier peer list: {peers:?}", a[0]);
});

/// The step definitions of the recovery code feature, added to the collection.
pub fn add(c: cucumber::step::Collection<TacoWorld>) -> cucumber::step::Collection<TacoWorld> {
    use regex::Regex;
    type Run = for<'a> fn(&'a mut TacoWorld, Context) -> LocalBoxFuture<'a, ()>;
    let re = |p: &str| Regex::new(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let n = r#""([^"]+)""#;
    let steps: Vec<(String, Run)> = vec![
        (r"^the editor of a device in no group shows the Group panel$".into(), editor_in_no_group),
        (format!(r"^the group {n} holds none of the words of the code$"), group_holds_no_words),
        (format!(r"^the group {n} holds the 12 words of the code$"), group_holds_words),
        (format!(r"^I tick {n} and type back the words asked for$"), confirm_written_and_type_back),
        (r"^this device is in no group$".into(), in_no_group),
        (r"^this device is in the group whose id is the public key of the 12 words$".into(), in_group_of_words),
        (r"^no node of the tree holds the words of the code$".into(), tree_lacks_words),
        (r"^an empty group folder$".into(), empty_group_folder),
        (format!(r"^a file {n} with the text {n} in the folder for code files$"), file_beside),
        (r#"^"taco-node ([^"]+)" runs on the empty group folder$"#.into(), run_init),
        (
            format!(r#"^"taco-node ([^"]+)" runs on the empty group folder with --recovery-code-file {n}$"#),
            run_init_with_file,
        ),
        (r"^the empty group folder holds no group$".into(), folder_has_no_group),
        (format!(r"^the file {n} holds the recovery code of the group in the folder$"), file_holds_code),
        (format!(r"^the file {n} still holds {n}$"), file_still_holds),
        (r"^the output of the command does not hold the words of the code$".into(), output_lacks_words),
        (format!(r"^on Unix, only the owner can read or write the file {n}$"), owner_only),
        (
            format!(
                r"^a git remote on this machine that holds the member lists of a group of three devices: {n}, {n} and {n}$"
            ),
            remote_with_members,
        ),
        (
            format!(
                r"^{n} puts on the members ref a list of the next epoch that removes {n} and adds a new key, signed with (its own device key|the recovery key of another group)$"
            ),
            forge_members_ref,
        ),
        (format!(r"^{n} and {n} read the members ref$"), read_members_ref),
        (format!(r"^the group of {n} is at epoch (\d+) and admits {n}, {n} and {n}$"), group_at_epoch_admits),
        (r"^neither admits the key that the forged list added$".into(), neither_admits_forged),
        (r"^each of them has published its address to the peer list$".into(), each_publishes),
        (r"^the peer list on the remote now is kept$".into(), keep_peer_list),
        (format!(r"^{n} is removed with the recovery code on {n} and {n} takes the new list$"), remove_on_and_take),
        (format!(r"^{n} publishes its address again$"), publishes_again),
        (r"^the kept peer list is put back on the remote$".into(), put_back_peer_list),
        (format!(r"^{n} reads the peer list as one of an earlier epoch and takes no address from it$"), reads_stale),
    ];
    let mut c = c;
    for (pattern, run) in steps {
        c = c.given(None, re(&pattern), run).when(None, re(&pattern), run).then(None, re(&pattern), run);
    }
    c
}
