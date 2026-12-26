use std::path::PathBuf;
use std::process::Command;

const ENV_CHILD_DIR: &str = "WSLC_GUI_LOGGING_TEST_DIR";
const MARKER: &str = "wslc-gui console logging smoke marker";

#[test]
fn init_logging_emits_to_both_console_and_daily_file() {
    if let Ok(dir) = std::env::var(ENV_CHILD_DIR) {
        let guard =
            wslc_gui::logging::init_logging(&PathBuf::from(dir)).expect("init_logging in child");
        tracing::info!("{MARKER}");
        drop(guard);
        return;
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let exe = std::env::current_exe().expect("current test binary");
    let output = Command::new(exe)
        .env(ENV_CHILD_DIR, tmp.path())
        .env_remove("RUST_LOG")
        .args([
            "--exact",
            "init_logging_emits_to_both_console_and_daily_file",
            "--nocapture",
        ])
        .output()
        .expect("spawn child test process");

    assert!(
        output.status.success(),
        "child process failed: stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stderr.contains(MARKER) || stdout.contains(MARKER),
        "expected log marker on console output (stderr/stdout), got stderr={stderr:?} stdout={stdout:?}"
    );

    let log_files: Vec<PathBuf> = std::fs::read_dir(tmp.path())
        .expect("read logs dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    assert!(
        !log_files.is_empty(),
        "expected a daily rolling log file under {}",
        tmp.path().display()
    );
    let file_contents: String = log_files
        .iter()
        .filter_map(|p| std::fs::read_to_string(p).ok())
        .collect();
    assert!(
        file_contents.contains(MARKER),
        "expected log marker in rolling log file, got {file_contents:?}"
    );
}
