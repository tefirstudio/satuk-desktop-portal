#![forbid(unsafe_code)]

mod common;

use std::collections::HashMap;
use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};
use std::time::{Duration, Instant};

use common::harness::*;
use futures_lite::future::race;
use satukportal::dialog::{Decision, DialogModel};
use satukportal::indicator::Model as IndicatorModel;
use satukportal::locale::{Catalog, DIALOG_TIMEOUT, Language};
use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{
    AtomEnum, BUTTON_PRESS_EVENT, ButtonPressEvent, ConnectionExt as _, EventMask, KEY_PRESS_EVENT,
    KeyButMask, KeyPressEvent, Keycode,
};
use x11rb::rust_connection::RustConnection;
use zbus::OwnedObjectPath;
use zbus::OwnedVariant;

const DIALOG_TITLE: &str = "Screen capture permission";
const KEY_TAB: u32 = 0xff09;
const KEY_RETURN: u32 = 0xff0d;
const KEY_ESCAPE: u32 = 0xff1b;
const WINDOW_POLL: Duration = Duration::from_millis(10);
const WINDOW_LIMIT: Duration = Duration::from_secs(10);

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

struct Latch {
    fired: Mutex<bool>,
    waker: Mutex<Option<Waker>>,
}

impl Latch {
    fn new() -> Arc<Latch> {
        Arc::new(Latch {
            fired: Mutex::new(false),
            waker: Mutex::new(None),
        })
    }

    fn fire(&self) {
        let mut fired = self.fired.lock().unwrap();
        *fired = true;
        let waker = self.waker.lock().unwrap().take();
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    async fn wait(&self) {
        std::future::poll_fn(|cx| {
            let fired = self.fired.lock().unwrap();
            if *fired {
                Poll::Ready(())
            } else {
                *self.waker.lock().unwrap() = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await
    }
}

struct Watcher {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn watch_window(
    display: u32,
    title: &'static str,
    appear: Arc<Latch>,
    vanish: Arc<Latch>,
) -> Watcher {
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = stop.clone();
    let handle = std::thread::spawn(move || {
        let (conn, screen) = connect_x(display);
        let root = root_of(&conn, screen);
        let mut seen = false;
        while !stop_clone.load(Ordering::SeqCst) {
            match window_with_title(&conn, root, title) {
                Some(_) if !seen => {
                    seen = true;
                    appear.fire();
                }
                None if seen => {
                    vanish.fire();
                    return;
                }
                _ => {}
            }
            std::thread::sleep(WINDOW_POLL);
        }
    });
    Watcher {
        stop,
        handle: Some(handle),
    }
}

fn spawn_call(address: String) -> std::sync::mpsc::Receiver<Reply> {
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

fn spawn_vanishing_call(address: String, shown: Arc<Latch>) {
    std::thread::spawn(move || {
        zbus::block_on(async {
            let connection = zbus::connection::Builder::address(address.as_str())
                .build()
                .await
                .expect("client bus");
            let proxy = ScreenshotPortalProxy::new(&connection)
                .await
                .expect("screenshot proxy");
            {
                let call =
                    pin!(proxy.screenshot(dummy_handle(), "org.test.Caller", "", call_options()));
                let _ = race(
                    async {
                        let _ = call.await;
                    },
                    async {
                        shown.wait().await;
                    },
                )
                .await;
            }
            drop(proxy);
            drop(connection);
        });
    });
}

fn wait_until(mut check: impl FnMut() -> bool, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if check() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(WINDOW_POLL);
    }
}

fn wait_dialog(conn: &RustConnection, root: u32) -> u32 {
    assert!(
        wait_until(
            || window_with_title(conn, root, DIALOG_TITLE).is_some(),
            WINDOW_LIMIT
        ),
        "the dialog window never appeared"
    );
    window_with_title(conn, root, DIALOG_TITLE).expect("dialog window")
}

fn wait_gone(conn: &RustConnection, root: u32, title: &str) -> bool {
    wait_until(
        || window_with_title(conn, root, title).is_none(),
        WINDOW_LIMIT,
    )
}

fn wait_seen(conn: &RustConnection, root: u32, title: &str) -> bool {
    wait_until(
        || window_with_title(conn, root, title).is_some(),
        WINDOW_LIMIT,
    )
}

fn decode_png(path: &std::path::Path) -> (u32, u32) {
    let bytes = std::fs::read(path).expect("read capture");
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("png info");
    let mut buffer = vec![0u8; reader.output_buffer_size().expect("buffer size")];
    let info = reader.next_frame(&mut buffer).expect("png frame");
    (info.width, info.height)
}

#[test]
fn clicking_allow_grants_and_shows_the_indicator() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("dialog-allow");
    let mut portal = PortalChild::start(&bus, xvfb.display, &runtime, "ask", &[]);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let mut responses = response_stream(&connection).await;
        let (xconn, screen) = connect_x(xvfb.display);
        let root = root_of(&xconn, screen);
        let model = DialogModel::new(1, Language::English, 30);
        let (allow_x, allow_y) = model.buttons()[Decision::Allow.index()].center();
        let indicator_title = IndicatorModel::new(Language::English).text();
        let rx = spawn_call(bus.address.clone());
        let dialog = wait_dialog(&xconn, root);
        assert!(
            window_with_title(&xconn, root, &indicator_title).is_none(),
            "the indicator must not show while prompting"
        );
        send_click(&xconn, root, dialog, allow_x, allow_y);
        assert!(
            wait_seen(&xconn, root, &indicator_title),
            "the indicator did not appear during capture"
        );
        assert!(
            wait_gone(&xconn, root, &indicator_title),
            "the indicator stayed after delivery"
        );
        let reply = rx
            .recv_timeout(TIMEOUT)
            .expect("screenshot reply timed out")
            .expect("screenshot call failed");
        let (path, results) = reply;
        assert!(path.as_str().starts_with(REQUEST_PREFIX), "{}", path);
        let uri = variant_text(&results, "uri").expect("uri in method results");
        let file = uri.strip_prefix("file://").expect("local file path");
        let metadata = std::fs::metadata(file).expect("captured file exists");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(decode_png(std::path::Path::new(file)), SCREEN_SIZE);
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 0);
        assert_eq!(
            variant_text(&response.1, "uri").as_deref(),
            Some(uri.as_str())
        );
        let entries = policy_lines(&runtime);
        assert!(
            entries
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "delivered"),
            "policy log is missing the delivered record: {entries:?}"
        );
        assert!(
            wait_gone(&xconn, root, DIALOG_TITLE),
            "the dialog stayed after the decision"
        );
    });
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn clicking_deny_refuses_with_code_one() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("dialog-deny");
    let mut portal = PortalChild::start(&bus, xvfb.display, &runtime, "ask", &[]);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let mut responses = response_stream(&connection).await;
        let (xconn, screen) = connect_x(xvfb.display);
        let root = root_of(&xconn, screen);
        let model = DialogModel::new(1, Language::English, 30);
        let (deny_x, deny_y) = model.buttons()[Decision::Deny.index()].center();
        let rx = spawn_call(bus.address.clone());
        let dialog = wait_dialog(&xconn, root);
        send_click(&xconn, root, dialog, deny_x, deny_y);
        let reply = rx
            .recv_timeout(TIMEOUT)
            .expect("screenshot reply timed out")
            .expect("screenshot call failed");
        let (path, results) = reply;
        assert!(path.as_str().starts_with(REQUEST_PREFIX));
        assert!(!results.contains_key("uri"));
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 1);
        assert!(png_files(&runtime).is_empty());
        let entries = policy_lines(&runtime);
        assert!(
            entries
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "denied"),
            "policy log is missing the denied record: {entries:?}"
        );
        assert!(
            wait_gone(&xconn, root, DIALOG_TITLE),
            "the dialog stayed after the denial"
        );
    });
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn tab_then_return_activates_allow() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("dialog-keys");
    let mut portal = PortalChild::start(&bus, xvfb.display, &runtime, "ask", &[]);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let mut responses = response_stream(&connection).await;
        let (xconn, screen) = connect_x(xvfb.display);
        let root = root_of(&xconn, screen);
        let rx = spawn_call(bus.address.clone());
        let dialog = wait_dialog(&xconn, root);
        send_key(&xconn, dialog, KEY_TAB);
        send_key(&xconn, dialog, KEY_RETURN);
        let reply = rx
            .recv_timeout(TIMEOUT)
            .expect("screenshot reply timed out")
            .expect("screenshot call failed");
        let (_, results) = reply;
        let uri = variant_text(&results, "uri").expect("uri after keyboard grant");
        let file = uri.strip_prefix("file://").expect("local file path");
        assert_eq!(decode_png(std::path::Path::new(file)), SCREEN_SIZE);
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 0);
        assert!(
            policy_lines(&runtime)
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "delivered"),
            "policy log is missing the delivered record"
        );
        assert!(wait_gone(&xconn, root, DIALOG_TITLE));
    });
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn escape_denies_the_dialog() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("dialog-escape");
    let mut portal = PortalChild::start(&bus, xvfb.display, &runtime, "ask", &[]);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let mut responses = response_stream(&connection).await;
        let (xconn, screen) = connect_x(xvfb.display);
        let root = root_of(&xconn, screen);
        let rx = spawn_call(bus.address.clone());
        let dialog = wait_dialog(&xconn, root);
        send_key(&xconn, dialog, KEY_ESCAPE);
        let reply = rx
            .recv_timeout(TIMEOUT)
            .expect("screenshot reply timed out")
            .expect("screenshot call failed");
        let (_, results) = reply;
        assert!(!results.contains_key("uri"));
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 1);
        assert!(png_files(&runtime).is_empty());
        let entries = policy_lines(&runtime);
        assert!(
            entries
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "denied"),
            "policy log is missing the denied record: {entries:?}"
        );
        assert!(wait_gone(&xconn, root, DIALOG_TITLE));
    });
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn the_dialog_timeout_denies_the_request() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("dialog-timeout");
    let mut portal = PortalChild::start(
        &bus,
        xvfb.display,
        &runtime,
        "ask",
        &["--dialog-timeout-secs", "1"],
    );
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let mut responses = response_stream(&connection).await;
        let (xconn, screen) = connect_x(xvfb.display);
        let root = root_of(&xconn, screen);
        let rx = spawn_call(bus.address.clone());
        wait_dialog(&xconn, root);
        let reply = rx
            .recv_timeout(Duration::from_secs(15))
            .expect("timeout reply never arrived")
            .expect("screenshot call failed");
        let (path, results) = reply;
        assert!(path.as_str().starts_with(REQUEST_PREFIX));
        assert!(!results.contains_key("uri"));
        let reason = variant_text(&results, "reason").expect("timeout reason");
        assert_eq!(
            reason,
            Catalog::embedded().text(Language::English, DIALOG_TIMEOUT)
        );
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 1);
        assert_eq!(
            variant_text(&response.1, "reason").as_deref(),
            Some(reason.as_str())
        );
        assert!(png_files(&runtime).is_empty());
        let entries = policy_lines(&runtime);
        assert!(
            entries
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "denied"),
            "policy log is missing the denied record: {entries:?}"
        );
        assert!(
            wait_gone(&xconn, root, DIALOG_TITLE),
            "the dialog stayed after the timeout"
        );
    });
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn a_vanishing_requester_leaves_no_dialog() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("dialog-vanish");
    let mut portal = PortalChild::start(&bus, xvfb.display, &runtime, "ask", &[]);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let mut responses = response_stream(&connection).await;
        let (xconn, screen) = connect_x(xvfb.display);
        let root = root_of(&xconn, screen);
        let appear = Latch::new();
        let vanish = Latch::new();
        let watcher = watch_window(xvfb.display, DIALOG_TITLE, appear.clone(), vanish.clone());
        spawn_vanishing_call(bus.address.clone(), appear.clone());
        bounded(appear.wait(), TIMEOUT)
            .await
            .expect("the dialog never appeared");
        bounded(vanish.wait(), WINDOW_LIMIT)
            .await
            .expect("the dialog never vanished");
        assert!(window_with_title(&xconn, root, DIALOG_TITLE).is_none());
        assert!(png_files(&runtime).is_empty());
        let entries = policy_lines(&runtime);
        assert!(
            entries
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "cancelled"),
            "policy log is missing the cancelled record: {entries:?}"
        );
        let rx = spawn_call(bus.address.clone());
        let dialog = wait_dialog(&xconn, root);
        send_key(&xconn, dialog, KEY_ESCAPE);
        let reply = rx
            .recv_timeout(TIMEOUT)
            .expect("screenshot reply timed out")
            .expect("screenshot call failed");
        let (_, results) = reply;
        assert!(!results.contains_key("uri"));
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 1);
        drop(watcher);
    });
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}
