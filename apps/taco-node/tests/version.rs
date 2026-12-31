//! `taco-node --version`, which `scripts/package-release.sh` compares with the version of the release.

#[test]
fn the_program_says_its_version_and_ends() {
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_taco-node")).arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8(out.stdout).unwrap(), format!("taco-node {}\n", taco_agents::build_version()));
}
