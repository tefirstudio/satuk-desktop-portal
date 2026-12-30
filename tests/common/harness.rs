#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::future::Future;
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant, UNIX_EPOCH};

use futures_lite::{StreamExt, future::race};
use zbus::message::Type as MessageType;
use zbus::{Connection, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant};

pub const SERVICE: &str = "org.freedesktop.impl.portal.desktop.satuk";
pub const SCREENSHOT_INTERFACE: &str = "org.freedesktop.impl.portal.Screenshot";
pub const REQUEST_INTERFACE: &str = "org.freedesktop.impl.portal.Request";
pub const SERVICE_PATH: &str = "/org/freedesktop/impl/portal/desktop/satuk";
pub const REQUEST_PREFIX: &str = "/org/freedesktop/impl/portal/desktop/satuk/request/";
pub const TEST_CONTROL_PATH: &str = "/com/satuk/portal/testcontrol";
pub const REQUESTER_HANDLE: &str = "/org/freedesktop/portal/frontend/request/r1";
pub const TIMEOUT: Duration = Duration::from_secs(20);
pub const SCREEN_SIZE: (u32, u32) = (640, 480);

#[zbus::proxy(
    interface = "org.freedesktop.impl.portal.Screenshot",
    default_service = "org.freedesktop.impl.portal.desktop.satuk",
    default_path = "/org/freedesktop/impl/portal/desktop/satuk"
)]
pub trait ScreenshotPortal {
    async fn screenshot(
        &self,
        handle: OwnedObjectPath,
        app_id: &str,
        parent_window: &str,
        options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<(zbus::OwnedObjectPath, HashMap<String, OwnedVariant>)>;
}

#[zbus::proxy(
    interface = "com.satuk.portal.TestControl",
    default_service = "org.freedesktop.impl.portal.desktop.satuk",
    default_path = "/com/satuk/portal/testcontrol"
)]
pub trait TestControl {
    async fn simulate_lock(&self) -> zbus::fdo::Result<()>;
    async fn simulate_unlock(&self) -> zbus::fdo::Result<()>;
    async fn hold_captures(&self) -> zbus::fdo::Result<()>;
    async fn resume_captures(&self) -> zbus::fdo::Result<()>;
}

pub struct Bus {
    child: Child,
    pub address: String,
}

impl Bus {
    pub fn start() -> Bus {
        let mut child = Command::new("dbus-daemon")
            .args([
                "--session",
                "--nopidfile",
                "--nofork",
                "--print-address=1",
                "--print-pid=1",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start dbus-daemon");
        let stdout = child.stdout.take().expect("bus stdout");
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let reader = std::io::BufReader::new(stdout);
            let mut lines = Vec::new();
            for line in reader.lines().take(2) {
                match line {
                    Ok(text) => lines.push(text),
                    Err(_) => break,
                }
            }
            let _ = sender.send(lines);
        });
        let lines = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("dbus-daemon did not print its address");
        assert!(lines.len() >= 2, "dbus-daemon printed {lines:?}");
        Bus {
            child,
            address: lines[0].clone(),
        }
    }

    pub async fn connect(&self) -> Connection {
        zbus::connection::Builder::address(self.address.as_str())
            .build()
            .await
            .expect("connect to the private bus")
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static NEXT_DISPLAY: AtomicU32 = AtomicU32::new(500);

pub struct Xvfb {
    child: Child,
    pub display: u32,
}

impl Xvfb {
    pub fn start(geometry: &str) -> Xvfb {
        for _ in 0..8 {
            let display = NEXT_DISPLAY.fetch_add(1, Ordering::SeqCst);
            let name = format!(":{display}");
            let child = Command::new("Xvfb")
                .args([&name, "-screen", "0", geometry, "-nolisten", "tcp"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start Xvfb");
            let mut server = Xvfb { child, display };
            if server.wait_ready() {
                return server;
            }
            server.stop();
        }
        panic!("no free display for Xvfb");
    }

    fn wait_ready(&mut self) -> bool {
        let name = format!(":{}", self.display);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let status = Command::new("xdpyinfo")
                .arg("-display")
                .arg(&name)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if let Ok(status) = status
                && status.success()
            {
                return true;
            }
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    pub fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Xvfb {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct PortalChild {
    child: Child,
}

impl PortalChild {
    pub fn start(
        bus: &Bus,
        display: u32,
        runtime_dir: &Path,
        consent: &str,
        extra: &[&str],
    ) -> PortalChild {
        let child = Command::new(env!("CARGO_BIN_EXE_satuk-portal"))
            .arg("--consent")
            .arg(consent)
            .arg("--display")
            .arg(format!(":{display}"))
            .args(extra)
            .env("DBUS_SESSION_BUS_ADDRESS", &bus.address)
            .env("XDG_RUNTIME_DIR", runtime_dir)
            .env_remove("LC_ALL")
            .env_remove("LC_MESSAGES")
            .env("LANG", "C")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start satuk-portal");
        PortalChild { child }
    }

    pub fn wait_for_exit(&mut self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => return false,
            }
        }
        false
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn terminate(&mut self) -> bool {
        Command::new("kill")
            .args(["-s", "TERM", &self.child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    pub fn exit_code(&mut self, limit: Duration) -> Option<i32> {
        let deadline = Instant::now() + limit;
        while Instant::now() < deadline {
            match self.child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(_) => return None,
            }
        }
        None
    }

    pub fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for PortalChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct DeadlineShared {
    fired: bool,
    waker: Option<Waker>,
}

pub struct Deadline {
    shared: Arc<Mutex<DeadlineShared>>,
}

pub fn deadline(limit: Duration) -> Deadline {
    let shared = Arc::new(Mutex::new(DeadlineShared {
        fired: false,
        waker: None,
    }));
    let clone = shared.clone();
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        let mut guard = clone.lock().unwrap();
        guard.fired = true;
        if let Some(waker) = guard.waker.take() {
            waker.wake();
        }
    });
    Deadline { shared }
}

impl Future for Deadline {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        let mut guard = this.shared.lock().unwrap();
        if guard.fired {
            Poll::Ready(())
        } else {
            guard.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

pub async fn bounded<F: Future>(future: F, limit: Duration) -> Option<F::Output> {
    race(async { Some(future.await) }, async {
        deadline(limit).await;
        None
    })
    .await
}

pub async fn wait_for_name(connection: &Connection, name: &str, limit: Duration) -> bool {
    let already = connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &(name,),
        )
        .await;
    if already.is_ok() {
        return true;
    }
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender("org.freedesktop.DBus")
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .add_arg(name)
        .build()
        .expect("name rule");
    let mut stream = MessageStream::for_match_rule(rule, connection, None)
        .await
        .expect("name stream");
    let wait = async {
        while let Some(item) = stream.next().await {
            let Ok(message) = item else {
                continue;
            };
            let Ok((_, _, new_owner)) = message.body().deserialize::<(String, String, String)>()
            else {
                continue;
            };
            if !new_owner.is_empty() {
                return true;
            }
        }
        false
    };
    bounded(wait, limit).await.unwrap_or(false)
}

pub async fn response_stream(connection: &Connection) -> MessageStream {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .interface(REQUEST_INTERFACE)
        .member("Response")
        .build()
        .expect("response rule");
    MessageStream::for_match_rule(rule, connection, None)
        .await
        .expect("response stream")
}

pub type Response = (u32, HashMap<String, OwnedVariant>);

pub async fn next_response(stream: &mut MessageStream, limit: Duration) -> Option<Response> {
    let item = bounded(stream.next(), limit).await.flatten()?;
    message_body(item)
}

fn message_body(message: Result<zbus::Message, zbus::Error>) -> Option<Response> {
    let message = message.ok()?;
    message.body().deserialize::<Response>().ok()
}

pub fn fresh_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "satuk-portal-it-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("create test dir");
    dir
}

pub fn png_files(runtime_dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut roots = vec![runtime_dir.to_path_buf()];
    roots.push(runtime_dir.join("satuk-portal"));
    for root in roots {
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) == Some("png") {
                    files.push(path);
                }
            }
        }
    }
    files.sort();
    files
}

pub fn policy_lines(dir: &Path) -> Vec<(u64, String, u64, String)> {
    let path = dir.join("satuk-portal").join("policy.jsonl");
    let content = std::fs::read_to_string(path).unwrap_or_default();
    let mut out = Vec::new();
    for line in content.lines() {
        let value: serde_json::Value = serde_json::from_str(line).expect("policy line");
        out.push((
            value["id"].as_u64().unwrap_or(0),
            value["kind"].as_str().unwrap_or("").to_owned(),
            value["duration_ms"].as_u64().unwrap_or(0),
            value["outcome"].as_str().unwrap_or("").to_owned(),
        ));
    }
    out
}

pub fn variant_text(results: &HashMap<String, OwnedVariant>, key: &str) -> Option<String> {
    let value = results.get(key)?;
    let text: &str = std::convert::TryFrom::try_from(value).ok()?;
    Some(text.to_owned())
}

pub fn dummy_handle() -> OwnedObjectPath {
    OwnedObjectPath::try_from(REQUESTER_HANDLE.to_owned()).expect("handle path")
}
