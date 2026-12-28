//! Local, offline updater used by the tray **Update** action.
//!
//! There is no public release channel, so Update rebuilds from the trusted
//! local project recorded by the installer in a private config file
//! (`update.json` next to the profiles: `{"source_dir": "..."}` — written by
//! `install.sh`, never hardcoded here). The sequence is fixed and
//! argument-scoped (no shell, no network):
//!
//! 1. `cargo build --locked --offline --release --bin q-control` in the
//!    recorded source directory,
//! 2. `<built> --selftest`,
//! 3. back up the installed binary,
//! 4. atomically rename the built binary over the installed one.
//!
//! Any failure stops before step 4, leaves the installed binary untouched,
//! and never restarts the app. Command execution is behind [`CommandRunner`]
//! so tests exercise every branch with a fake runner in a temp directory.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Private config the installer writes next to the profile directory.
pub fn update_config_path(profile_root_parent: Option<&Path>, fallback_root: &Path) -> PathBuf {
    match profile_root_parent {
        Some(parent) => parent.join("update.json"),
        None => fallback_root.join("update.json"),
    }
}

pub fn load_source_dir(config_path: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(config_path).ok()?;
    #[derive(serde::Deserialize)]
    struct Raw {
        source_dir: Option<String>,
    }
    let raw: Raw = serde_json::from_str(&text).ok()?;
    raw.source_dir
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
}

/// Record the source path (used by tests; `install.sh` writes the same JSON
/// directly so it also works before any binary exists to do it).
pub fn save_source_dir(config_path: &Path, source_dir: &Path) -> Result<(), String> {
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    let body = serde_json::json!({ "source_dir": source_dir.display().to_string() });
    let mut file = std::fs::File::create(config_path)
        .map_err(|e| format!("cannot write {}: {e}", config_path.display()))?;
    writeln!(file, "{body}").map_err(|e| format!("cannot write {}: {e}", config_path.display()))
}

/// Validate that `dir` really is the Q Control project. Returns the
/// canonicalised directory.
pub fn validate_source(dir: &Path) -> Result<PathBuf, String> {
    let canonical = dir
        .canonicalize()
        .map_err(|e| format!("update source {} is not available: {e}", dir.display()))?;
    if !canonical.is_dir() {
        return Err(format!(
            "update source {} is not a directory",
            canonical.display()
        ));
    }
    if !canonical.join("Cargo.toml").is_file() {
        return Err(format!(
            "update source {} has no Cargo.toml; it is not the Q Control project",
            canonical.display()
        ));
    }
    if !canonical.join("src/main.rs").is_file() {
        return Err(format!(
            "update source {} has no src/main.rs; it is not the Q Control project",
            canonical.display()
        ));
    }
    Ok(canonical)
}

#[derive(Clone, Debug)]
pub struct UpdatePlan {
    pub source_dir: PathBuf,
    /// Binary currently installed/running; replaced atomically on success.
    pub installed: PathBuf,
    /// Backup written before the replace (`q-control.bak` next to installed).
    pub backup: PathBuf,
}

impl UpdatePlan {
    pub fn new(source_dir: &Path, installed: &Path) -> Result<Self, String> {
        let source_dir = validate_source(source_dir)?;
        let backup = installed
            .parent()
            .map(|p| p.join("q-control.bak"))
            .unwrap_or_else(|| PathBuf::from("q-control.bak"));
        Ok(Self {
            source_dir,
            installed: installed.to_path_buf(),
            backup,
        })
    }

    pub fn built_binary(&self) -> PathBuf {
        self.source_dir
            .join("target/release/q-control")
    }

    pub fn build_args(&self) -> Vec<OsString> {
        [
            "build",
            "--locked",
            "--offline",
            "--release",
            "--bin",
            "q-control",
        ]
        .iter()
        .map(OsString::from)
        .collect()
    }

    pub fn describe(&self) -> String {
        format!(
            "Rebuild Q Control offline from the local project at {} and replace {} (a backup is kept as {}). Nothing is downloaded and the app is not restarted automatically.",
            self.source_dir.display(),
            self.installed.display(),
            self.backup.display()
        )
    }
}

/// Runs one scoped command (program + argv + optional working directory).
pub trait CommandRunner: Send + Sync {
    fn run(&self, program: &str, args: &[OsString], cwd: Option<&Path>) -> Result<Output, String>;
}

/// Production runner: `std::process::Command`, no shell.
pub struct ProcessRunner;

impl CommandRunner for ProcessRunner {
    fn run(&self, program: &str, args: &[OsString], cwd: Option<&Path>) -> Result<Output, String> {
        let mut command = Command::new(program);
        command.args(args);
        if let Some(dir) = cwd {
            command.current_dir(dir);
        }
        command
            .output()
            .map_err(|e| format!("could not run {program}: {e}"))
    }
}

fn tail(text: &[u8], max: usize) -> String {
    let text = String::from_utf8_lossy(text);
    let trimmed = text.trim();
    if trimmed.len() <= max {
        trimmed.to_string()
    } else {
        let mut start = trimmed.len() - max;
        while !trimmed.is_char_boundary(start) { start += 1; }
        trimmed[start..].to_string()
    }
}

fn run_checked(
    runner: &dyn CommandRunner,
    program: &str,
    args: &[OsString],
    cwd: Option<&Path>,
    what: &str,
) -> Result<(), String> {
    let output = runner.run(program, args, cwd)?;
    if output.status.success() {
        Ok(())
    } else {
        let mut detail = tail(&output.stderr, 800);
        if detail.is_empty() {
            detail = tail(&output.stdout, 800);
        }
        Err(format!(
            "{what} failed ({}). The installed binary was not changed.{}{}",
            output.status,
            if detail.is_empty() {
                String::new()
            } else {
                format!("\n{detail}")
            },
            ""
        ))
    }
}

/// Execute the plan. On success returns a human-readable summary naming the
/// backup; the caller should tell the user a restart is needed to run the
/// new build (no automatic restart happens here).
pub fn run_update(plan: &UpdatePlan, runner: &dyn CommandRunner) -> Result<String, String> {
    let built = plan.built_binary();

    // 1. Offline locked build in the trusted source tree.
    run_checked(
        runner,
        "cargo",
        &plan.build_args(),
        Some(&plan.source_dir),
        "offline build",
    )?;
    if !built.is_file() {
        return Err(format!(
            "the build finished but {} was not produced; the installed binary was not changed",
            built.display()
        ));
    }

    // 2. The freshly built binary must pass the headless self-test.
    run_checked(
        runner,
        &built.display().to_string(),
        &[OsString::from("--selftest")],
        None,
        "self-test of the new build",
    )?;

    // Running from the build output itself: nothing to replace.
    let installed_canonical = plan.installed.canonicalize().ok();
    let built_canonical = built.canonicalize().ok();
    if installed_canonical.is_some() && installed_canonical == built_canonical {
        return Ok(format!(
            "built the latest binary at {}; you are already running it, so nothing was replaced",
            plan.installed.display()
        ));
    }
    if !plan.installed.is_file() {
        return Err(format!(
            "installed binary {} not found; nothing was replaced",
            plan.installed.display()
        ));
    }
    if plan.installed.is_symlink() {
        return Err(format!(
            "{} is a symlink; refusing to replace through it (point Update at the real installed binary)",
            plan.installed.display()
        ));
    }

    // 3. Backup the currently installed binary.
    std::fs::copy(&plan.installed, &plan.backup).map_err(|e| {
        format!(
            "could not back up {} to {}: {e}; nothing was replaced",
            plan.installed.display(),
            plan.backup.display()
        )
    })?;

    // 4. Atomic replace: stage next to the installed binary, then rename.
    let dir = plan
        .installed
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let staging = dir.join(format!(".q-control.update-{}", std::process::id()));
    let staged = (|| -> Result<(), String> {
        std::fs::copy(&built, &staging)
            .map_err(|e| format!("could not stage the new binary: {e}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&built)
                .map(|m| m.permissions().mode())
                .unwrap_or(0o755);
            std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(mode | 0o755))
                .map_err(|e| format!("could not chmod the staged binary: {e}"))?;
        }
        std::fs::rename(&staging, &plan.installed)
            .map_err(|e| format!("could not replace {}: {e}", plan.installed.display()))
    })();
    if let Err(e) = staged {
        let _ = std::fs::remove_file(&staging);
        return Err(format!("{e}; the previous binary is backed up at {}", plan.backup.display()));
    }

    Ok(format!(
        "updated {} from the local project at {}. Backup of the previous binary: {}. Restart Q Control to run the new version.",
        plan.installed.display(),
        plan.source_dir.display(),
        plan.backup.display()
    ))
}

/// Actionable message when no usable source is configured.
pub fn missing_source_message(config_path: &Path) -> String {
    format!(
        "No local update source is configured. Run ./install.sh once from the Q Control project folder; it records that folder in {} so Update can rebuild offline from there. Nothing was downloaded or changed.",
        config_path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakeRunner {
        calls: Mutex<Vec<(String, Vec<OsString>, Option<PathBuf>)>>,
        build_ok: bool,
        selftest_ok: bool,
        produce_built: bool,
        built_path: PathBuf,
    }

    impl FakeRunner {
        fn new(built_path: PathBuf) -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                build_ok: true,
                selftest_ok: true,
                produce_built: true,
                built_path,
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(
            &self,
            program: &str,
            args: &[OsString],
            cwd: Option<&Path>,
        ) -> Result<Output, String> {
            self.calls
                .lock()
                .unwrap()
                .push((program.to_string(), args.to_vec(), cwd.map(Path::to_path_buf)));
            let ok = if program == "cargo" {
                if self.build_ok && self.produce_built {
                    if let Some(parent) = self.built_path.parent() {
                        std::fs::create_dir_all(parent).unwrap();
                    }
                    std::fs::write(&self.built_path, b"new-binary").unwrap();
                }
                self.build_ok
            } else {
                self.selftest_ok
            };
            Ok(Output {
                status: std::process::ExitStatus::from_raw_for_test(ok),
                stdout: Vec::new(),
                stderr: if ok {
                    Vec::new()
                } else {
                    b"fake failure".to_vec()
                },
            })
        }
    }

    trait ExitStatusExt {
        fn from_raw_for_test(ok: bool) -> std::process::ExitStatus;
    }
    impl ExitStatusExt for std::process::ExitStatus {
        fn from_raw_for_test(ok: bool) -> std::process::ExitStatus {
            #[cfg(unix)]
            {
                use std::os::unix::process::ExitStatusExt;
                std::process::ExitStatus::from_raw(if ok { 0 } else { 1 << 8 })
            }
            #[cfg(not(unix))]
            {
                let _ = ok;
                panic!("test helper is unix-only")
            }
        }
    }

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("project");
        std::fs::create_dir_all(source.join("src")).unwrap();
        std::fs::write(source.join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(source.join("src/main.rs"), "fn main() {}\n").unwrap();
        let bin_dir = dir.path().join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let installed = bin_dir.join("q-control");
        std::fs::write(&installed, b"old-binary").unwrap();
        (dir, source, installed)
    }

    #[test]
    fn successful_update_replaces_and_backs_up() {
        let (_dir, source, installed) = fixture();
        let plan = UpdatePlan::new(&source, &installed).unwrap();
        let runner = FakeRunner::new(plan.built_binary());
        let summary = run_update(&plan, &runner).expect("update succeeds");
        assert!(summary.contains("Restart"), "{summary}");
        assert_eq!(std::fs::read(&installed).unwrap(), b"new-binary");
        assert_eq!(std::fs::read(&plan.backup).unwrap(), b"old-binary");
        let calls = runner.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, "cargo");
        assert!(calls[0]
            .1
            .iter()
            .any(|a| a == "--offline"));
        assert!(calls[0]
            .1
            .iter()
            .any(|a| a == "--locked"));
        assert_eq!(calls[0].2.as_deref(), Some(plan.source_dir.as_path()));
        assert_eq!(calls[1].1, vec![OsString::from("--selftest")]);
    }

    #[test]
    fn build_failure_leaves_installed_untouched() {
        let (_dir, source, installed) = fixture();
        let plan = UpdatePlan::new(&source, &installed).unwrap();
        let mut runner = FakeRunner::new(plan.built_binary());
        runner.build_ok = false;
        let err = run_update(&plan, &runner).unwrap_err();
        assert!(err.contains("offline build failed"), "{err}");
        assert_eq!(std::fs::read(&installed).unwrap(), b"old-binary");
        assert!(!plan.backup.exists());
    }

    #[test]
    fn selftest_failure_leaves_installed_untouched() {
        let (_dir, source, installed) = fixture();
        let plan = UpdatePlan::new(&source, &installed).unwrap();
        let mut runner = FakeRunner::new(plan.built_binary());
        runner.selftest_ok = false;
        let err = run_update(&plan, &runner).unwrap_err();
        assert!(err.contains("self-test"), "{err}");
        assert_eq!(std::fs::read(&installed).unwrap(), b"old-binary");
    }

    #[test]
    fn plan_rejects_missing_source() {
        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("q-control");
        std::fs::write(&installed, b"x").unwrap();
        let err = UpdatePlan::new(Path::new("/definitely/missing/q-control-src"), &installed)
            .unwrap_err();
        assert!(err.contains("not available"), "{err}");
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let err = UpdatePlan::new(&empty, &installed).unwrap_err();
        assert!(err.contains("Cargo.toml"), "{err}");
    }

    #[test]
    fn config_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("update.json");
        assert_eq!(load_source_dir(&cfg), None);
        save_source_dir(&cfg, Path::new("/some/project")).unwrap();
        assert_eq!(
            load_source_dir(&cfg),
            Some(PathBuf::from("/some/project"))
        );
        assert!(missing_source_message(&cfg).contains("install.sh"));
    }
}
