#![forbid(unsafe_code)]

mod common;

use std::collections::HashMap;
use std::fs::File;
use std::sync::mpsc::Receiver;
use std::time::{Duration, SystemTime};

use common::harness::*;
use satukportal::indicator::Model as IndicatorModel;
use satukportal::locale::Language;
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, ButtonPressEvent, ConnectionExt as _, EventMask, KEY_PRESS_EVENT,
    KeyButMask, KeyPressEvent, Keycode,
};
use x11rb::rust_connection::RustConnection;
use zbus::OwnedObjectPath;
use zbus::OwnedVariant;

const INDICATOR_TITLE: &str = "Screen being captured";
const STOPPED_REASON: &str = "The screen capture was stopped.";
const KEY_RETURN: u32 = 0xff0d;
const WINDOW_POLL: Duration = Duration::from_millis(10);
const WINDOW_LIMIT: Duration = Duration::from_secs(10);
const ORPHAN_AGE: Duration = Duration::from_secs(2 * 3600);

type Reply = zbus::fdo::Result<(OwnedObjectPath, HashMap<String, OwnedVariant>)>;

fn call_options() -> HashMap<String, OwnedVariant> {
    let mut options = HashMap::new();
    options.insert(
        "interactive".to_owned(),
        zbus::Variant::new(true).try_to_owned().expect("variant"),
    );
    options
}

fn connect_x(display: u32) -> (RustConnection, usize) {
    RustConnection::connect(Some(&format!(":{display}"))).expect("connect to Xvfb")
}

fn root_of(conn: &RustConnection, screen: usize) -> u32 {
    conn.setup().roots[screen].root
}

fn window_with_title(conn: &RustConnection, root: u32, title: &str) -> Option<u32> {
    let tree = conn.query_tree(root).ok()?.reply().ok()?;
    for window in tree.children {
        let cookie = conn
            .get_property(false, window, AtomEnum::WM_NAME, AtomEnum::STRING, 0, 200)
            .ok()?;
        let reply = match cookie.reply() {
            Ok(reply) => reply,
            Err(_) => continue,
        };
        if reply.value.is_empty() {
            continue;
        }
        if String::from_utf8_lossy(&reply.value) == title {
            return Some(window);
        }
    }
    None
}

fn keycode_for_keysym(conn: &RustConnection, keysym: u32) -> Option<Keycode> {
    let setup = conn.setup();
    let first = setup.min_keycode;
    let count = setup.max_keycode.saturating_sub(first).saturating_add(1);
    let cookie = conn.get_keyboard_mapping(first, count).ok()?;
    let reply = cookie.reply().ok()?;
    let per_code = reply.keysyms.len() / count as usize;
    if per_code == 0 {
        return None;
    }
    for index in 0..count as usize {
        if reply.keysyms[index * per_code] == keysym {
            return Some(first + index as u8);
        }
    }
    None
}

fn send_click(conn: &RustConnection, root: u32, window: u32, x: i32, y: i32) {
    let press = ButtonPressEvent {
        response_type: BUTTON_PRESS_EVENT,
        detail: 1,
        sequence: 0,
        time: 0,
        root,
        event: window,
        child: 0,
        root_x: x as i16,
        root_y: y as i16,
        event_x: x as i16,
        event_y: y as i16,
        state: KeyButMask::default(),
        same_screen: true,
    };
    conn.send_event(false, window, EventMask::BUTTON_PRESS, press)
        .expect("send click");
    conn.flush().expect("flush click");
}

fn send_key(conn: &RustConnection, window: u32, keysym: u32) {
    let keycode = keycode_for_keysym(conn, keysym).expect("keycode for keysym");
    let press = KeyPressEvent {
        response_type: KEY_PRESS_EVENT,
        detail: keycode,
        sequence: 0,
        time: 0,
        root: window,
        event: window,
        child: 0,
        root_x: 0,
        root_y: 0,
        event_x: 0,
        event_y: 0,
        state: KeyButMask::default(),
        same_screen: true,
    };
    conn.send_event(false, window, EventMask::KEY_PRESS, press)
        .expect("send key");
    conn.flush().expect("flush key");
}

fn wait_until(mut check: impl FnMut() -> bool, limit: Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if check() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(WINDOW_POLL);
    }
}

fn wait_seen(conn: &RustConnection, root: u32, title: &str) -> bool {
    wait_until(
        || window_with_title(conn, root, title).is_some(),
        WINDOW_LIMIT,
    )
}

fn wait_gone(conn: &RustConnection, root: u32, title: &str) -> bool {
    wait_until(
        || window_with_title(conn, root, title).is_none(),
        WINDOW_LIMIT,
    )
}

fn spawn_call(address: String) -> Receiver<Reply> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = zbus::block_on(async {
            let connection = zbus::connection::Builder::address(address.as_str())
                .build()
                .await
                .expect("client bus");
            let proxy = ScreenshotPortalProxy::new(&connection)
                .await
                .expect("screenshot proxy");
            proxy
                .screenshot(dummy_handle(), "org.test.Caller", "", call_options())
                .await
        });
        let _ = sender.send(result);
    });
    receiver
}

fn seed_capture(dir: &std::path::Path, name: &str, age: Option<Duration>) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, b"stale pixels").expect("seed capture file");
    if let Some(age) = age {
        let file = File::options().write(true).open(&path).expect("open");
        file.set_modified(SystemTime::now() - age)
            .expect("age file");
    }
    path
}

fn start_holding_portal(bus: &Bus, display: u32, runtime: &std::path::Path) -> PortalChild {
    PortalChild::start(bus, display, runtime, "allow", &["--test-control"])
}

#[test]
fn clicking_stop_refuses_and_removes_the_capture() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("stop-click");
    let mut portal = start_holding_portal(&bus, xvfb.display, &runtime);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let control = TestControlProxy::new(&connection)
            .await
            .expect("control proxy");
        control.hold_captures().await.expect("hold captures");
        let mut responses = response_stream(&connection).await;
        let (xconn, screen) = connect_x(xvfb.display);
        let root = root_of(&xconn, screen);
        let rx = spawn_call(bus.address.clone());
        assert!(
            wait_seen(&xconn, root, INDICATOR_TITLE),
            "the indicator did not appear during the capture"
        );
        let window = window_with_title(&xconn, root, INDICATOR_TITLE).expect("indicator window");
        let model = IndicatorModel::new(Language::English);
        let (x, y) = model.stop_rect().center();
        send_click(&xconn, root, window, x, y);
        let reply = rx
            .recv_timeout(TIMEOUT)
            .expect("screenshot reply timed out")
            .expect("screenshot call failed");
        let (path, results) = reply;
        assert!(path.as_str().starts_with(REQUEST_PREFIX), "{}", path);
        assert!(!results.contains_key("uri"));
        let reason = variant_text(&results, "reason").expect("stopped reason");
        assert_eq!(reason, STOPPED_REASON);
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 1);
        assert_eq!(
            variant_text(&response.1, "reason").as_deref(),
            Some(STOPPED_REASON)
        );
        assert!(png_files(&runtime).is_empty());
        let entries = policy_lines(&runtime);
        assert!(
            entries
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "revoked"),
            "missing revoked record: {entries:?}"
        );
        assert!(
            wait_gone(&xconn, root, INDICATOR_TITLE),
            "the indicator stayed after the stop"
        );
        drop(control);
        drop(connection);
    });
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn return_key_stops_the_capture() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("stop-key");
    let mut portal = start_holding_portal(&bus, xvfb.display, &runtime);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let control = TestControlProxy::new(&connection)
            .await
            .expect("control proxy");
        control.hold_captures().await.expect("hold captures");
        let mut responses = response_stream(&connection).await;
        let (xconn, screen) = connect_x(xvfb.display);
        let root = root_of(&xconn, screen);
        let rx = spawn_call(bus.address.clone());
        assert!(
            wait_seen(&xconn, root, INDICATOR_TITLE),
            "the indicator did not appear during the capture"
        );
        let window = window_with_title(&xconn, root, INDICATOR_TITLE).expect("indicator window");
        send_key(&xconn, window, KEY_RETURN);
        let reply = rx
            .recv_timeout(TIMEOUT)
            .expect("screenshot reply timed out")
            .expect("screenshot call failed");
        let (path, results) = reply;
        assert!(path.as_str().starts_with(REQUEST_PREFIX));
        assert!(!results.contains_key("uri"));
        let reason = variant_text(&results, "reason").expect("stopped reason");
        assert_eq!(reason, STOPPED_REASON);
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 1);
        assert!(png_files(&runtime).is_empty());
        assert!(
            policy_lines(&runtime)
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "revoked"),
            "missing revoked record"
        );
        assert!(
            wait_gone(&xconn, root, INDICATOR_TITLE),
            "the indicator stayed after the stop"
        );
        drop(control);
        drop(connection);
    });
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn sigterm_during_a_capture_exits_zero_without_files() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("stop-term-capture");
    let mut portal = start_holding_portal(&bus, xvfb.display, &runtime);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let control = TestControlProxy::new(&connection)
            .await
            .expect("control proxy");
        control.hold_captures().await.expect("hold captures");
        let (xconn, screen) = connect_x(xvfb.display);
        let root = root_of(&xconn, screen);
        spawn_call(bus.address.clone());
        assert!(
            wait_seen(&xconn, root, INDICATOR_TITLE),
            "the indicator did not appear during the capture"
        );
        drop(control);
        drop(connection);
    });
    assert!(
        portal.terminate(),
        "the test could not deliver SIGTERM to the portal"
    );
    assert_eq!(
        portal.exit_code(Duration::from_secs(10)),
        Some(0),
        "the portal must exit zero on SIGTERM"
    );
    assert!(png_files(&runtime).is_empty());
    let entries = policy_lines(&runtime);
    assert!(
        entries
            .iter()
            .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "revoked"),
        "missing revoked record after SIGTERM: {entries:?}"
    );
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn sigterm_after_delivery_removes_the_delivered_file() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("stop-term-delivered");
    let mut portal = PortalChild::start(&bus, xvfb.display, &runtime, "allow", &[]);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let mut responses = response_stream(&connection).await;
        let proxy = ScreenshotPortalProxy::new(&connection)
            .await
            .expect("screenshot proxy");
        let reply = bounded(
            proxy.screenshot(dummy_handle(), "org.test.Caller", "", call_options()),
            TIMEOUT,
        )
        .await
        .expect("screenshot call timed out")
        .expect("screenshot call failed");
        let (path, results) = reply;
        assert!(path.as_str().starts_with(REQUEST_PREFIX));
        let uri = variant_text(&results, "uri").expect("uri in method results");
        let file = uri.strip_prefix("file://").expect("local file path");
        assert!(
            std::fs::metadata(file).expect("delivered file").len() > 0,
            "the delivered file must not be empty"
        );
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 0);
        let (xconn, screen) = connect_x(xvfb.display);
        let root = root_of(&xconn, screen);
        assert!(
            wait_gone(&xconn, root, INDICATOR_TITLE),
            "the indicator must already be gone once the capture is delivered"
        );
        drop(proxy);
        drop(connection);
    });
    assert_eq!(
        png_files(&runtime).len(),
        1,
        "the file must exist while running"
    );
    assert!(
        portal.terminate(),
        "the test could not deliver SIGTERM to the portal"
    );
    assert_eq!(
        portal.exit_code(Duration::from_secs(10)),
        Some(0),
        "the portal must exit zero on SIGTERM"
    );
    assert!(
        png_files(&runtime).is_empty(),
        "delivered files must be removed on SIGTERM"
    );
    let entries = policy_lines(&runtime);
    assert!(
        entries
            .iter()
            .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "delivered"),
        "missing delivered record: {entries:?}"
    );
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn startup_sweep_removes_aged_orphans_and_keeps_fresh_ones() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("stop-sweep");
    let portal_dir = runtime.join("satuk-portal");
    std::fs::create_dir_all(&portal_dir).expect("seed the portal runtime dir");
    let aged = seed_capture(&portal_dir, "capture-aaaabbbb.png", Some(ORPHAN_AGE));
    let fresh = seed_capture(&portal_dir, "capture-ccccdddd.png", None);
    let foreign = seed_capture(&portal_dir, "other-aaaabbbb.png", Some(ORPHAN_AGE));
    let mut portal = PortalChild::start(&bus, xvfb.display, &runtime, "deny", &[]);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(
            wait_for_name(&connection, SERVICE, TIMEOUT).await,
            "the backend did not appear on the bus"
        );
    });
    assert!(
        !aged.exists(),
        "the startup sweep must remove the aged orphan"
    );
    assert!(fresh.exists(), "the startup sweep must keep the fresh file");
    assert!(
        foreign.exists(),
        "the startup sweep must keep files it does not own"
    );
    let entries = policy_lines(&runtime);
    assert!(
        entries
            .iter()
            .any(|(id, kind, _, outcome)| *id == 0 && kind == "sweep" && outcome == "cancelled"),
        "missing sweep record: {entries:?}"
    );
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}
