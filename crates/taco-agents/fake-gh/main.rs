//! A stand-in for the GitHub CLI in the tests of `publish`: `gh pr create ...` writes its
//! arguments, one per line after a line with the working directory, to `fake-gh.log` next to
//! the working directory, and prints a pull request URL. It never touches the network. With a
//! file `fake-gh.hang` next to the working directory it sleeps instead, for the timeout test.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cwd = std::env::current_dir().expect("a working directory");
    if args.first().map(String::as_str) != Some("pr") || args.get(1).map(String::as_str) != Some("create") {
        eprintln!("fake gh: only `pr create` is known");
        std::process::exit(2);
    }
    let dir = cwd.parent().unwrap_or(&cwd);
    // A test of the timeout puts `fake-gh.hang` there: the stand-in then never answers.
    if dir.join("fake-gh.hang").exists() {
        std::thread::sleep(std::time::Duration::from_secs(600));
    }
    let log = dir.join("fake-gh.log");
    let mut text = format!("{}\n", cwd.display());
    for a in &args {
        text.push_str(&a.replace('\n', "\\n"));
        text.push('\n');
    }
    std::fs::write(&log, text).expect("the log is written");
    println!("Creating pull request in example/demo\n\nhttps://git.example/demo/pull/1");
}
