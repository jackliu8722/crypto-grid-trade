mod common;

use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(std::path::PathBuf);

impl Fixture {
    fn new(input: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "grid-config-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("grid.toml"), input).unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn check_is_local_and_does_not_create_data_directory() {
    let fixture = Fixture::new(&common::VALID.replace("data_dir = \".\"", "data_dir = \"absent\""));
    let result = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["config", "check", "--config", "grid.toml"])
        .current_dir(&fixture.0)
        .env("GRID_TEST_KEY", "synthetic-key")
        .env("GRID_TEST_SECRET", "synthetic-secret")
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result);
    assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.contains("local"));
    assert!(!stdout.contains("synthetic"));
}

#[test]
fn unknown_commands_and_missing_arguments_fail() {
    for args in [
        vec!["run"],
        vec!["status"],
        vec!["strategy", "stop"],
        vec!["config", "check"],
        vec!["config", "check", "--config"],
        vec!["config", "check", "--config", "missing", "--unexpected"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_grid"))
            .args(args)
            .output()
            .unwrap();
        assert!(!output.status.success());
    }
}

#[test]
fn parser_errors_and_missing_environment_are_sanitized() {
    for input in [
        format!(
            "SENSITIVE_SENTINEL = 'SENSITIVE_SENTINEL'\n{}",
            common::VALID
        ),
        common::VALID.replace("GRID_TEST_SECRET", "SENSITIVE_SENTINEL"),
    ] {
        let fixture = Fixture::new(&input);
        let output = Command::new(env!("CARGO_BIN_EXE_grid"))
            .args(["config", "check", "--config", "grid.toml"])
            .current_dir(&fixture.0)
            .env_remove("GRID_TEST_KEY")
            .env_remove("GRID_TEST_SECRET")
            .env_remove("SENSITIVE_SENTINEL")
            .output()
            .unwrap();
        assert!(!output.status.success());
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!combined.contains("SENSITIVE_SENTINEL"));
        assert!(!combined.contains("grid.toml"));
        assert_eq!(std::fs::read_dir(&fixture.0).unwrap().count(), 1);
    }
}

#[test]
fn empty_environment_values_are_missing_credentials() {
    let fixture = Fixture::new(common::VALID);
    let output = Command::new(env!("CARGO_BIN_EXE_grid"))
        .args(["config", "check", "--config", "grid.toml"])
        .current_dir(&fixture.0)
        .env("GRID_TEST_KEY", "")
        .env("GRID_TEST_SECRET", "synthetic-secret")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!String::from_utf8_lossy(&output.stderr).contains("synthetic"));
}
