//! Integration tests for CLI help and version output.

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::str::{contains, starts_with};

#[test]
fn test_help_succeeds() {
    let mut cmd = cargo_bin_cmd!("{{ project-name }}");
    cmd.arg("--help");
    cmd.assert().success().stdout(contains("Usage:"));
}

#[test]
fn test_version_succeeds() {
    let mut cmd = cargo_bin_cmd!("{{ project-name }}");
    cmd.arg("--version");
    cmd.assert().success().stdout(starts_with(concat!(
        "{{ project-name }} ",
        env!("CARGO_PKG_VERSION"),
        " (git: "
    )));
}
