use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::Local;

static LOG_PATH: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
const MAX_LOG_BYTES: u64 = 1024 * 1024;

fn log_cell() -> &'static Mutex<Option<PathBuf>> {
    LOG_PATH.get_or_init(|| Mutex::new(None))
}

/// Resolves the directory containing the running `.exe` (falling back to current working dir).
pub fn resolve_exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

/// Initializes `<exe_dir>\larpcity-launcher.log` right next to the running `.exe`,
/// rotates if > 1 MiB, writes a startup banner, and installs a panic hook.
pub fn init_in_exe_dir() -> PathBuf {
    let exe_dir = resolve_exe_dir();
    let log_path = exe_dir.join("larpcity-launcher.log");
    init_at_path(log_path.clone());
    install_panic_hook();
    log_path
}

fn init_at_path(log_path: PathBuf) {
    if let Some(parent) = log_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(meta) = fs::metadata(&log_path)
        && meta.len() > MAX_LOG_BYTES
    {
        let rotated = log_path.with_extension("log.old");
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(&log_path, &rotated);
    }
    if let Ok(mut guard) = log_cell().lock() {
        *guard = Some(log_path.clone());
    }
    append_entry(
        &log_path,
        "INFO",
        &format!(
            "=== LarpCity Launcher {} startup (exe_dir={}) ===",
            crate::self_update::LAUNCHER_VERSION,
            log_path
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        ),
    );
}

fn install_panic_hook() {
    static HOOK_SET: OnceLock<()> = OnceLock::new();
    HOOK_SET.get_or_init(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let msg = format!("PANIC: {info}");
            log_error(&msg);
            prev(info);
        }));
    });
}

fn append_entry(path: &Path, level: &str, msg: &str) {
    let ts = Local::now().format("%Y-%m-%d %H:%M:%S");
    let clean = msg.replace(['\r', '\n'], " ");
    let line = format!("[{ts}] [{level}] {clean}\r\n");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Logs an informational line to `<exe_dir>\larpcity-launcher.log`.
pub fn log_info(msg: &str) {
    if let Some(p) = log_file_path() {
        append_entry(&p, "INFO", msg);
    }
}

/// Logs a warning line to `<exe_dir>\larpcity-launcher.log`.
pub fn log_warn(msg: &str) {
    if let Some(p) = log_file_path() {
        append_entry(&p, "WARN", msg);
    }
}

/// Logs an error line to `<exe_dir>\larpcity-launcher.log`.
pub fn log_error(msg: &str) {
    if let Some(p) = log_file_path() {
        append_entry(&p, "ERROR", msg);
    }
}

/// Returns the active log file path when initialized.
pub fn log_file_path() -> Option<PathBuf> {
    log_cell().lock().ok().and_then(|g| g.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn logger_writes_entries_to_explicit_path() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_dir = std::env::temp_dir().join(format!("larp_logger_test_{nonce}"));
        fs::create_dir_all(&tmp_dir).unwrap();
        let log_path = tmp_dir.join("larpcity-launcher.log");

        append_entry(&log_path, "INFO", "hello logger");
        append_entry(&log_path, "ERROR", "sample error\nnext");
        let content = fs::read_to_string(&log_path).unwrap();
        assert!(content.contains("[INFO] hello logger"));
        assert!(content.contains("[ERROR] sample error next"));

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
