use std::io;

use signal_hook::consts::SIGTERM;
use signal_hook::iterator::Signals;

pub fn watch() -> io::Result<Signals> {
    Signals::new([SIGTERM])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::Duration;

    #[test]
    fn the_watch_wakes_when_the_signal_arrives() {
        let mut watch = Signals::new([signal_hook::consts::SIGWINCH]).expect("register the signal");
        let waiter = std::thread::spawn(move || watch.forever().next());
        let kill = Command::new("kill")
            .args(["-s", "WINCH", &std::process::id().to_string()])
            .output()
            .expect("run kill");
        assert!(
            kill.status.success(),
            "{}",
            String::from_utf8_lossy(&kill.stderr)
        );
        for _ in 0..500 {
            if waiter.is_finished() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(waiter.is_finished(), "the watch did not wake");
        assert!(waiter.join().expect("join the waiter").is_some());
    }
}
