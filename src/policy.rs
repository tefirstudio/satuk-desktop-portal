use std::fmt;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::Serialize;

use crate::consent::State;

pub struct Clock {
    start: Instant,
}

impl Clock {
    pub fn new() -> Clock {
        Clock {
            start: Instant::now(),
        }
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.start.elapsed().as_millis().min(u64::MAX as u128) as u64
    }
}

impl Default for Clock {
    fn default() -> Clock {
        Clock::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Delivered,
    Denied,
    Cancelled,
    Revoked,
    Blocked,
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Delivered => "delivered",
            Outcome::Denied => "denied",
            Outcome::Cancelled => "cancelled",
            Outcome::Revoked => "revoked",
            Outcome::Blocked => "blocked",
            Outcome::Failed => "failed",
        }
    }

    pub fn from_terminal_state(state: State) -> Option<Outcome> {
        match state {
            State::Delivered => Some(Outcome::Delivered),
            State::Denied => Some(Outcome::Denied),
            State::Cancelled => Some(Outcome::Cancelled),
            State::Revoked => Some(Outcome::Revoked),
            _ => None,
        }
    }
}

#[derive(Serialize, Debug)]
pub struct PolicyRecord<'a> {
    pub ts_ms: u64,
    pub id: u64,
    pub kind: &'a str,
    pub duration_ms: u64,
    pub outcome: Outcome,
}

pub trait PolicySink: Send + Sync {
    fn record(&self, record: PolicyRecord<'_>);
}

pub struct FilePolicyLog {
    path: PathBuf,
    clock: Clock,
}

impl FilePolicyLog {
    pub fn open(dir: &Path) -> std::io::Result<FilePolicyLog> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("policy.jsonl");
        {
            let file = OpenOptions::new().create(true).append(true).open(&path)?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(FilePolicyLog {
            path,
            clock: Clock::new(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl PolicySink for FilePolicyLog {
    fn record(&self, record: PolicyRecord<'_>) {
        let mut record = record;
        record.ts_ms = self.clock.elapsed_ms();
        if let Ok(line) = serde_json::to_string(&record)
            && let Ok(mut file) = OpenOptions::new().append(true).open(&self.path)
        {
            let _ = writeln!(file, "{line}");
        }
    }
}

#[derive(Default)]
pub struct MemoryPolicyLog {
    lines: Mutex<Vec<String>>,
}

impl MemoryPolicyLog {
    pub fn lines(&self) -> Vec<String> {
        self.lines
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl PolicySink for MemoryPolicyLog {
    fn record(&self, record: PolicyRecord<'_>) {
        let mut record = record;
        record.ts_ms = 0;
        if let Ok(line) = serde_json::to_string(&record) {
            self.lines
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(line);
        }
    }
}

pub trait LockSource: Send + Sync {
    fn locked(&self) -> bool;
    fn describe(&self) -> String;
}

pub struct FlagLock {
    flag: AtomicBool,
}

impl FlagLock {
    pub fn new(initial: bool) -> FlagLock {
        FlagLock {
            flag: AtomicBool::new(initial),
        }
    }

    pub fn set(&self, locked: bool) {
        self.flag.store(locked, Ordering::SeqCst);
    }
}

impl LockSource for FlagLock {
    fn locked(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    fn describe(&self) -> String {
        "flag".to_owned()
    }
}

pub fn shared_lock(lock: Arc<dyn LockSource>) -> Arc<dyn LockSource> {
    lock
}

#[derive(Debug)]
pub enum PolicyError {
    Io(String),
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PolicyError::Io(message) => write!(f, "policy log error: {message}"),
        }
    }
}

impl std::error::Error for PolicyError {}

pub fn current_uid() -> Option<u32> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let first = rest.split_whitespace().next()?;
            return first.parse().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn records_serialize_with_redacted_fields_only() {
        let record = PolicyRecord {
            ts_ms: 42,
            id: 7,
            kind: "screenshot",
            duration_ms: 13,
            outcome: Outcome::Delivered,
        };
        let text = serde_json::to_string(&record).expect("serialize");
        let value: Value = serde_json::from_str(&text).expect("parse");
        let object = value.as_object().expect("object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, vec!["duration_ms", "id", "kind", "outcome", "ts_ms"]);
        assert_eq!(object["outcome"], "delivered");
        assert_eq!(object["kind"], "screenshot");
    }

    #[test]
    fn outcome_names_are_snake_case() {
        let text = serde_json::to_string(&PolicyRecord {
            ts_ms: 0,
            id: 1,
            kind: "screenshot",
            duration_ms: 0,
            outcome: Outcome::Blocked,
        })
        .expect("serialize");
        assert!(text.contains("\"blocked\""));
    }

    #[test]
    fn terminal_states_map_to_outcomes() {
        assert_eq!(
            Outcome::from_terminal_state(State::Delivered),
            Some(Outcome::Delivered)
        );
        assert_eq!(
            Outcome::from_terminal_state(State::Denied),
            Some(Outcome::Denied)
        );
        assert_eq!(
            Outcome::from_terminal_state(State::Cancelled),
            Some(Outcome::Cancelled)
        );
        assert_eq!(
            Outcome::from_terminal_state(State::Revoked),
            Some(Outcome::Revoked)
        );
        assert_eq!(Outcome::from_terminal_state(State::Granted), None);
        assert_eq!(Outcome::from_terminal_state(State::Capturing), None);
    }

    #[test]
    fn flag_lock_reflects_the_flag() {
        let lock = FlagLock::new(false);
        assert!(!lock.locked());
        lock.set(true);
        assert!(lock.locked());
        lock.set(false);
        assert!(!lock.locked());
        let boxed: Arc<dyn LockSource> = Arc::new(FlagLock::new(true));
        assert!(boxed.locked());
    }

    #[test]
    fn file_log_appends_json_lines() {
        let dir = std::env::temp_dir().join(format!("satuk-portal-policy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = FilePolicyLog::open(&dir).expect("open");
        log.record(PolicyRecord {
            ts_ms: 0,
            id: 3,
            kind: "screenshot",
            duration_ms: 9,
            outcome: Outcome::Denied,
        });
        log.record(PolicyRecord {
            ts_ms: 0,
            id: 4,
            kind: "screenshot",
            duration_ms: 11,
            outcome: Outcome::Revoked,
        });
        let content = std::fs::read_to_string(log.path()).expect("read");
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: Value = serde_json::from_str(lines[0]).expect("parse");
        assert_eq!(first["id"], 3);
        assert_eq!(first["outcome"], "denied");
        let second: Value = serde_json::from_str(lines[1]).expect("parse");
        assert_eq!(second["outcome"], "revoked");
        let mode = std::fs::metadata(log.path())
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_log_collects_lines() {
        let log = MemoryPolicyLog::default();
        log.record(PolicyRecord {
            ts_ms: 0,
            id: 5,
            kind: "screenshot",
            duration_ms: 1,
            outcome: Outcome::Cancelled,
        });
        let lines = log.lines();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("cancelled"));
    }

    #[test]
    fn current_uid_is_available() {
        assert!(current_uid().is_some());
    }
}
