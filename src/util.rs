//! Small parsers and filesystem/concurrency helpers shared across modules.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};

use crate::error::{CliError, ErrorCode};
use crate::logger::iso;

/// `String.prototype.trim`: strips U+FEFF (BOM), keeps U+0085 (NEL), matching 1.x keychain accounts.
pub fn js_trim(value: &str) -> &str {
    value.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

/// Trimmed non-empty slice (standard whitespace).
pub fn trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|s| !s.is_empty())
}

/// Trimmed non-empty slice (JS whitespace: strips U+FEFF, keeps U+0085).
pub fn js_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(js_trim).filter(|s| !s.is_empty())
}

/// Trimmed value (JS whitespace), or `None` when missing or blank.
pub fn normalize_optional_string(value: Option<&str>) -> Option<String> {
    js_trimmed(value).map(str::to_string)
}

/// Tri-state flag: "true"/"1" is true, "false"/"0" is false, anything else unset.
pub fn parse_boolean_flag(value: Option<&str>) -> Option<bool> {
    match normalize_optional_string(value)?.to_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

/// Parses `500ms`, `30s`, `5m`, `1h`; a bare number is milliseconds.
pub fn parse_duration_ms(input: &str, label: &str) -> Result<u64, CliError> {
    let value = js_trim(input);
    if value.is_empty() {
        return Err(CliError::usage(
            format!("Missing {label}."),
            format!("Provide {label} with a duration like 30s, 5m, or 1h."),
        ));
    }
    let invalid = || {
        CliError::usage(
            format!("Invalid {label} value \"{value}\"."),
            "Use duration values like 500ms, 30s, 5m, or 1h.",
        )
    };
    let end = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let (digits, unit) = value.split_at(end);
    if digits.is_empty() {
        return Err(invalid());
    }
    let mult: u64 = match unit.to_ascii_lowercase().as_str() {
        "" | "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return Err(invalid()),
    };
    digits
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(mult))
        .ok_or_else(invalid)
}

/// Parses an http(s) URL after JS-trimming, or `ConfigInvalid`.
pub fn parse_http_url(raw_url: &str) -> Result<url::Url, CliError> {
    let parsed = url::Url::parse(js_trim(raw_url)).map_err(|_| {
        CliError::new(
            ErrorCode::ConfigInvalid,
            "Invalid JENKINS_URL.",
            "Use a full URL like https://jenkins.example.com.",
        )
    })?;
    if matches!(parsed.scheme(), "http" | "https") {
        Ok(parsed)
    } else {
        Err(CliError::new(
            ErrorCode::ConfigInvalid,
            "Invalid JENKINS_URL protocol.",
            "Use http:// or https:// for JENKINS_URL.",
        ))
    }
}

/// Normalizes and validates a Jenkins controller URL (WHATWG, no trailing slashes).
pub fn normalize_url(raw_url: &str) -> Result<String, CliError> {
    Ok(parse_http_url(raw_url)?
        .as_str()
        .trim_end_matches('/')
        .to_string())
}

pub fn lock_mutex<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn create_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
    }
    #[cfg(not(unix))]
    fs::create_dir_all(dir)
}

pub(crate) fn set_private_file_mode(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Writes `bytes` via a temp file in `dir` and renames it to `path`.
pub(crate) fn write_atomic(
    dir: &Path,
    path: &Path,
    prefix: &str,
    bytes: &[u8],
    private: bool,
) -> io::Result<()> {
    if private {
        create_private_dir(dir)?;
    } else {
        fs::create_dir_all(dir)?;
    }
    let mut temp = tempfile::Builder::new()
        .prefix(prefix)
        .suffix(".tmp")
        .tempfile_in(dir)?;
    temp.write_all(bytes)?;
    if private {
        set_private_file_mode(temp.path())?;
    }
    temp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

const LOCK_TIMEOUT: Duration = Duration::from_millis(1500);
const LOCK_MIN_DELAY_MS: u64 = 1;
const LOCK_MAX_DELAY_MS: u64 = 16;

/// Short, jittered retry delay in `[1ms, cap]` where `cap` grows up to 16 ms.
/// Keeping waits near the ~1 ms critical section and spreading waiters with
/// per-process/per-attempt mixing avoids lockstep retries under 20–50+
/// parallel CLI runs while still failing fast when a lock is held indefinitely.
fn lock_retry_delay(attempt: u32, remaining: Duration) -> Duration {
    let cap = (2u64 << attempt.min(3)).min(LOCK_MAX_DELAY_MS);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_nanos()));
    let mut x = (u64::from(std::process::id()) << 32) ^ u64::from(attempt) ^ nanos;
    x = x.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    let span = cap - LOCK_MIN_DELAY_MS + 1;
    let ms = LOCK_MIN_DELAY_MS + (x % span);
    Duration::from_millis(ms).min(remaining)
}

fn open_lock_file(path: &Path, private: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    if private {
        set_private_file_mode(path)?;
    }
    Ok(file)
}

/// RAII guard for an exclusive `flock` lock. Explicitly calls `unlock()` on
/// drop instead of relying on `close(fd)`, because on Unix a sibling thread's
/// concurrent `fork()` briefly duplicates the fd into the child until `exec()`,
/// keeping the open file description—and its lock—alive past `close(fd)`.
pub(crate) struct FileLock(File);

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(crate) fn lock_flock(
    path: &Path,
    private: bool,
    busy_msg: &'static str,
) -> io::Result<FileLock> {
    let file = open_lock_file(path, private)?;
    let deadline = Instant::now() + LOCK_TIMEOUT;
    let mut attempt = 0u32;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(FileLock(file)),
            Err(TryLockError::WouldBlock) => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(map_lock_err(TryLockError::WouldBlock, busy_msg));
                };
                if remaining.is_zero() {
                    return Err(map_lock_err(TryLockError::WouldBlock, busy_msg));
                }
                std::thread::sleep(lock_retry_delay(attempt, remaining));
                attempt = attempt.saturating_add(1);
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

pub(crate) async fn lock_flock_async(
    path: &Path,
    private: bool,
    busy_msg: &'static str,
) -> io::Result<FileLock> {
    let file = open_lock_file(path, private)?;
    let deadline = Instant::now() + LOCK_TIMEOUT;
    let mut attempt = 0u32;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(FileLock(file)),
            Err(TryLockError::WouldBlock) => {
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(map_lock_err(TryLockError::WouldBlock, busy_msg));
                };
                if remaining.is_zero() {
                    return Err(map_lock_err(TryLockError::WouldBlock, busy_msg));
                }
                tokio::time::sleep(lock_retry_delay(attempt, remaining)).await;
                attempt = attempt.saturating_add(1);
            }
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// Atomically creates a marker file (`create_new`) so only one concurrent
/// process launches a detached refresh worker. A marker older than `ttl_ms`
/// (from a worker that died) is removed and retried once. If the marker is
/// empty/unparseable (for example right after `create_new` before the winner
/// writes its timestamp), its mtime is checked before treating it as stale.
pub(crate) fn acquire_refresh_marker(lock_path: &Path, ttl_ms: i64) -> bool {
    for _ in 0..2 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(lock_path)
        {
            Ok(mut file) => {
                let _ = file.write_all(iso(Utc::now()).as_bytes());
                return true;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                let fresh = match fs::read_to_string(lock_path)
                    .ok()
                    .and_then(|t| DateTime::parse_from_rfc3339(t.trim()).ok())
                {
                    Some(started) => {
                        (Utc::now() - started.with_timezone(&Utc)).num_milliseconds() < ttl_ms
                    }
                    None => fs::metadata(lock_path)
                        .and_then(|m| m.modified())
                        .is_ok_and(|mtime| {
                            (Utc::now() - DateTime::<Utc>::from(mtime)).num_milliseconds() < ttl_ms
                        }),
                };
                if fresh {
                    return false;
                }
                let _ = fs::remove_file(lock_path);
            }
            Err(_) => return false,
        }
    }
    false
}

fn map_lock_err(err: TryLockError, busy_msg: &'static str) -> io::Error {
    match err {
        TryLockError::WouldBlock => io::Error::new(io::ErrorKind::WouldBlock, busy_msg),
        TryLockError::Error(e) => e,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boolean_flags_are_tri_state() {
        assert_eq!(parse_boolean_flag(Some(" TRUE ")), Some(true));
        assert_eq!(parse_boolean_flag(Some("1")), Some(true));
        assert_eq!(parse_boolean_flag(Some("false")), Some(false));
        assert_eq!(parse_boolean_flag(Some("0")), Some(false));
        assert_eq!(parse_boolean_flag(Some("yes")), None);
        assert_eq!(parse_boolean_flag(Some("")), None);
        assert_eq!(parse_boolean_flag(None), None);
    }

    #[test]
    fn durations_parse_like_ts() {
        assert_eq!(parse_duration_ms("500", "--timeout"), Ok(500));
        assert_eq!(parse_duration_ms("500ms", "--timeout"), Ok(500));
        assert_eq!(parse_duration_ms(" 30S ", "--timeout"), Ok(30_000));
        assert_eq!(parse_duration_ms("2m", "--timeout"), Ok(120_000));
        assert_eq!(parse_duration_ms("1h", "--timeout"), Ok(3_600_000));
        let invalid = parse_duration_ms("1.5s", "--timeout").unwrap_err();
        assert_eq!(invalid.message, "Invalid --timeout value \"1.5s\".");
        assert_eq!(invalid.code, ErrorCode::InvalidUsage);
        assert_eq!(
            parse_duration_ms("  ", "JENKINS_TIMEOUT_MS")
                .unwrap_err()
                .message,
            "Missing JENKINS_TIMEOUT_MS."
        );
    }

    #[test]
    fn urls_normalize_like_whatwg() {
        assert_eq!(
            normalize_url(" https://JENKINS.Example.COM:443/path// ").unwrap(),
            "https://jenkins.example.com/path"
        );
        assert_eq!(
            normalize_url("http://localhost:8080").unwrap(),
            "http://localhost:8080"
        );
        assert_eq!(
            normalize_url("ftp://x").unwrap_err().message,
            "Invalid JENKINS_URL protocol."
        );
        assert_eq!(
            normalize_url("not a url").unwrap_err().message,
            "Invalid JENKINS_URL."
        );
    }

    #[cfg(unix)]
    #[test]
    fn file_lock_drop_unlocks_even_with_cloned_fd() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.flock");
        let held = lock_flock(&path, false, "locked").unwrap();
        // Mirrors a sibling thread's fork() duplicating the fd before exec()
        // closes O_CLOEXEC descriptors: both fds share one open file description.
        let inherited = held.0.try_clone().unwrap();
        let second = OpenOptions::new().write(true).open(&path).unwrap();
        assert!(matches!(second.try_lock(), Err(TryLockError::WouldBlock)));
        drop(held);
        assert!(second.try_lock().is_ok());
        drop(inherited);
    }

    #[test]
    fn acquire_refresh_marker_preserves_empty_fresh_marker_and_replaces_stale() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("policy.refreshing");
        // Empty brand-new marker (e.g. winner between create_new and write_all)
        // must not be deleted as stale by a concurrent peer; once its mtime
        // expires (crashed before write_all), it must be reclaimed.
        {
            let file = File::create(&marker).unwrap();
            assert!(!acquire_refresh_marker(&marker, 60_000));
            file.set_modified(SystemTime::now() - Duration::from_secs(120))
                .unwrap();
        }
        assert!(acquire_refresh_marker(&marker, 60_000));
        assert!(!acquire_refresh_marker(&marker, 60_000));
        // An expired RFC 3339 timestamp is treated as stale and replaced.
        fs::write(&marker, "2000-01-01T00:00:00.000Z").unwrap();
        assert!(acquire_refresh_marker(&marker, 60_000));
        assert!(!acquire_refresh_marker(&marker, 60_000));
    }

    #[test]
    fn lock_flock_async_handles_50_concurrent_writers() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

        let dir = tempfile::tempdir().unwrap();
        let lock_path = dir.path().join("state.flock");
        let in_critical = Arc::new(AtomicBool::new(false));
        let completed = Arc::new(AtomicU32::new(0));

        // Hold the lock briefly while 50 async writers start across real OS
        // threads so every writer hits WouldBlock and exercises jittered retry
        // backoff. Check mutual exclusion in memory instead of doing 50
        // sequential file truncations inside the lock: on Azure CI runners
        // each /tmp write takes ~35ms, so 50 serialized writes exceed the
        // 1.5s LOCK_TIMEOUT on disk I/O rather than lock contention.
        let held = lock_flock(&lock_path, false, "locked").unwrap();
        let barrier = std::sync::Barrier::new(5);
        std::thread::scope(|scope| {
            for chunk in [13usize, 13, 12, 12] {
                let lock_path = &lock_path;
                let in_critical = &in_critical;
                let completed = &completed;
                let barrier = &barrier;
                scope.spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_time()
                        .build()
                        .unwrap();
                    rt.block_on(async move {
                        let mut tasks = Vec::with_capacity(chunk);
                        for _ in 0..chunk {
                            let lock_path = lock_path.clone();
                            let in_critical = Arc::clone(in_critical);
                            let completed = Arc::clone(completed);
                            tasks.push(tokio::spawn(async move {
                                let _guard =
                                    lock_flock_async(&lock_path, false, "locked").await.unwrap();
                                assert!(
                                    !in_critical.swap(true, Ordering::SeqCst),
                                    "two writers entered the flock critical section concurrently"
                                );
                                std::thread::yield_now();
                                completed.fetch_add(1, Ordering::Relaxed);
                                in_critical.store(false, Ordering::SeqCst);
                            }));
                        }
                        // Poll all spawned tasks once so they hit WouldBlock on `held`.
                        tokio::task::yield_now().await;
                        barrier.wait();
                        for task in tasks {
                            task.await.unwrap();
                        }
                    });
                });
            }
            barrier.wait();
            drop(held);
        });
        assert_eq!(completed.load(Ordering::SeqCst), 50);
    }
}
