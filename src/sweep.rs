use std::ffi::OsStr;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::policy::{Outcome, PolicyRecord, PolicySink};

pub const ORPHAN_AGE: Duration = Duration::from_secs(3600);
const MAX_REMOVALS: usize = 1000;

pub fn startup_sweep(dir: &Path, sink: &dyn PolicySink) -> usize {
    sweep(dir, ORPHAN_AGE, MAX_REMOVALS, sink)
}

pub fn sweep(dir: &Path, max_age: Duration, cap: usize, sink: &dyn PolicySink) -> usize {
    let now = SystemTime::now();
    let cutoff = now
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|from_epoch| from_epoch.checked_sub(max_age))
        .map(|rest| UNIX_EPOCH + rest);
    let cutoff = match cutoff {
        Some(cutoff) => cutoff,
        None => return 0,
    };
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        if removed >= cap {
            break;
        }
        let path = entry.path();
        if !is_capture_file(path.file_name()) {
            continue;
        }
        let metadata = match std::fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if !metadata.is_file() {
            continue;
        }
        let modified = match metadata.modified() {
            Ok(modified) => modified,
            Err(_) => continue,
        };
        if modified > cutoff {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            sink.record(PolicyRecord {
                ts_ms: 0,
                id: 0,
                kind: "sweep",
                duration_ms: 0,
                outcome: Outcome::Cancelled,
            });
            removed += 1;
        }
    }
    removed
}

fn is_capture_file(name: Option<&OsStr>) -> bool {
    let Some(name) = name.and_then(OsStr::to_str) else {
        return false;
    };
    let Some(body) = name
        .strip_prefix("capture-")
        .and_then(|rest| rest.strip_suffix(".png"))
    else {
        return false;
    };
    !body.is_empty() && body.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture;
    use crate::policy::MemoryPolicyLog;
    use std::fs::File;
    use std::time::Duration as StdDuration;

    const OLD: Duration = Duration::from_secs(2 * 3600);

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "satuk-portal-sweep-{tag}-{}-{}",
            std::process::id(),
            capture::random_id(4)
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn seed(dir: &Path, name: &str, age: Option<StdDuration>) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"png").expect("seed file");
        if let Some(age) = age {
            let file = File::options().write(true).open(&path).expect("open");
            file.set_modified(SystemTime::now() - age).expect("age");
        }
        path
    }

    #[test]
    fn aged_orphans_are_removed_and_traced() {
        let dir = scratch("aged");
        let orphan = seed(&dir, "capture-ab12cd34.png", Some(OLD));
        let log = MemoryPolicyLog::default();
        let removed = sweep(&dir, ORPHAN_AGE, MAX_REMOVALS, &log);
        assert_eq!(removed, 1);
        assert!(!orphan.exists());
        let lines = log.lines();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("\"kind\":\"sweep\""), "{}", lines[0]);
        assert!(lines[0].contains("\"id\":0"), "{}", lines[0]);
        assert!(lines[0].contains("\"cancelled\""), "{}", lines[0]);
        assert!(!lines[0].contains("capture-ab12"), "{}", lines[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fresh_and_foreign_files_survive() {
        let dir = scratch("fresh");
        let fresh = seed(&dir, "capture-9999fe01.png", None);
        let foreign = seed(&dir, "capture-ab12cd34.png.tmp", Some(OLD));
        let other = seed(&dir, "other.png", Some(OLD));
        let log = MemoryPolicyLog::default();
        let removed = sweep(&dir, ORPHAN_AGE, MAX_REMOVALS, &log);
        assert_eq!(removed, 0);
        assert!(fresh.exists());
        assert!(foreign.exists());
        assert!(other.exists());
        assert!(log.lines().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_sweep_is_bounded() {
        let dir = scratch("cap");
        for body in ["aa00", "aa01", "aa02", "aa03", "aa04"] {
            seed(&dir, &format!("capture-{body}.png"), Some(OLD));
        }
        let log = MemoryPolicyLog::default();
        let removed = sweep(&dir, ORPHAN_AGE, 2, &log);
        assert_eq!(removed, 2);
        assert_eq!(log.lines().len(), 2);
        let left = std::fs::read_dir(&dir).expect("read").count();
        assert_eq!(left, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_directory_is_not_an_error() {
        let dir = scratch("missing-dir").join("nope");
        let log = MemoryPolicyLog::default();
        assert_eq!(sweep(&dir, ORPHAN_AGE, MAX_REMOVALS, &log), 0);
        assert!(log.lines().is_empty());
    }

    #[test]
    fn capture_names_are_recognized() {
        assert!(is_capture_file(Some(OsStr::new("capture-ab12.png"))));
        assert!(is_capture_file(Some(OsStr::new("capture-ABCDEF01.png"))));
        assert!(!is_capture_file(Some(OsStr::new("capture-ab12"))));
        assert!(!is_capture_file(Some(OsStr::new("capture-.png"))));
        assert!(!is_capture_file(Some(OsStr::new("capture-zz.png"))));
        assert!(!is_capture_file(Some(OsStr::new("policy.jsonl"))));
        assert!(!is_capture_file(None));
    }
}
