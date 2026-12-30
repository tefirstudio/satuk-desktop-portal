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
