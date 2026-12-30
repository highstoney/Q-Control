use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_q-control"))
}

#[test]
fn selftest_through_real_entry_point() {
    let output = bin().arg("--selftest").output().expect("run binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "selftest failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    assert!(stdout.contains("SELFTEST OK"), "stdout: {stdout}");
}

#[test]
fn help_and_version_do_not_start_the_gui() {
    let help = bin().arg("--help").output().expect("run --help");
    assert!(help.status.success());
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("Usage: q-control [OPTIONS]"));
    assert!(text.contains("--no-detect"));
    assert!(text.contains("--selftest"));
    assert!(text.contains("--probe"));

    let version = bin().arg("--version").output().expect("run --version");
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8_lossy(&version.stdout).trim(),
        concat!("Q Control ", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn detect_once_is_read_only_and_reports_a_selection() {
    let output = bin().arg("--detect-once").output().expect("run --detect-once");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("selected:"), "stdout: {stdout}");
    assert!(!stdout.contains("serial"), "must not print serial data");
}

#[test]
fn unknown_argument_is_an_error() {
    let output = bin().arg("--definitely-not-an-option").output().expect("run");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown argument"));
}

#[test]
fn invalid_control_read_value_is_an_error() {
    let output = bin()
        .arg("--selftest")
        .arg("--control-read=nonsense")
        .output()
        .expect("run");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("invalid --control-read"));
}

#[test]
fn legacy_virtual_selftest_is_safe_entrypoint() {
    let output=bin().arg("--legacy-ckb-selftest").output().expect("run virtual selftest");
    assert!(output.status.success(), "{}",String::from_utf8_lossy(&output.stderr));
    assert!(String::from_utf8_lossy(&output.stdout).contains("LEGACY VIRTUAL SELFTEST OK"));
}
