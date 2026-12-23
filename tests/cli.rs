use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

fn temp_workdir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "almond-cli-{}-{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run(args: &[&str], envs: &[(&str, &str)], cwd: &PathBuf) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_almond"));
    cmd.args(args).current_dir(cwd).env_clear();
    for (key, value) in envs {
        cmd.env(key, value);
    }
    cmd.output().unwrap()
}

#[test]
fn check_config_validates_without_creating_storage_or_listening() {
    let dir = temp_workdir();
    let out = run(&["--check-config"], &[], &dir);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Configuration OK\n");
    assert!(!dir.join("files").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn invalid_config_uses_clap_style_error_and_exit_code_2() {
    let dir = temp_workdir();
    let out = run(&["--check-config", "--cleanup-interval", "0"], &[], &dir);
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.starts_with("error: "), "{stderr}");
    assert!(stderr.contains("Usage: almond [OPTIONS]"), "{stderr}");
    assert!(stderr.contains("--cleanup-interval"), "{stderr}");
    assert!(stderr.contains("ALMOND_CLEANUP_INTERVAL"), "{stderr}");
    assert!(!stderr.contains("Configuration error:"), "{stderr}");
    assert!(out.stdout.is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn print_config_shows_effective_values_sources_and_masked_secrets() {
    let dir = temp_workdir();
    let out = run(
        &["--print-config", "--bind-addr", "127.0.0.1:3001"],
        &[("ALMOND_METRICS_TOKEN", "super-secret-value")],
        &dir,
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("ALMOND_BIND_ADDR=127.0.0.1:3001  # cli"),
        "{stdout}"
    );
    assert!(
        stdout.contains("ALMOND_METRICS_TOKEN=<masked>  # environment"),
        "{stdout}"
    );
    assert!(
        stdout.contains("ALMOND_PUBLIC_URL=http://127.0.0.1:3000  # default"),
        "{stdout}"
    );
    assert!(
        stdout.contains("ALMOND_UPSTREAM_MODE=proxy  # default"),
        "{stdout}"
    );
    assert!(!stdout.contains("super-secret-value"));
    assert!(!dir.join("files").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn legacy_upstream_spelling_is_normalized_in_config_report() {
    let dir = temp_workdir();
    let out = run(
        &["--print-config"],
        &[("ALMOND_UPSTREAM_MODE", "redirect_and_cache")],
        &dir,
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("ALMOND_UPSTREAM_MODE=redirect-and-cache  # environment"),
        "{stdout}"
    );
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn dvm_mode_for_report_is_rejected() {
    let dir = temp_workdir();
    let out = run(
        &["--check-config"],
        &[("ALMOND_REPORT_ACCESS", "dvm")],
        &dir,
    );
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--report-access"), "{stderr}");
    assert!(stderr.contains("ALMOND_REPORT_ACCESS"), "{stderr}");
    fs::remove_dir_all(dir).unwrap();
}
