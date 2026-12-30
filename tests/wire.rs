#![forbid(unsafe_code)]

mod common;

use std::collections::HashMap;
use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::Duration;

use common::harness::*;
use satukportal::backend::{ConsentMode, CoreConfig, MissingDialog, PortalCore};
use satukportal::consent::State;
use satukportal::locale::Language;
use satukportal::policy::{FlagLock, MemoryPolicyLog, Outcome, PolicySink};

fn call_options() -> HashMap<String, zbus::OwnedVariant> {
    let mut options = HashMap::new();
    options.insert(
        "handle_token".to_owned(),
        zbus::Variant::new("wire_token")
            .try_to_owned()
            .expect("token variant"),
    );
    options.insert(
        "interactive".to_owned(),
        zbus::Variant::new(true)
            .try_to_owned()
            .expect("bool variant"),
    );
    options.insert(
        "modal".to_owned(),
        zbus::Variant::new(false)
            .try_to_owned()
            .expect("modal variant"),
    );
    options
}

fn decode_png(path: &std::path::Path) -> (u32, u32) {
    let bytes = std::fs::read(path).expect("read capture");
    let decoder = png::Decoder::new(Cursor::new(bytes));
    let mut reader = decoder.read_info().expect("png info");
    let mut buffer = vec![0u8; reader.output_buffer_size().expect("buffer size")];
    let info = reader.next_frame(&mut buffer).expect("png frame");
    (info.width, info.height)
}

fn raw_policy_text(dir: &std::path::Path) -> String {
    std::fs::read_to_string(dir.join("satuk-portal").join("policy.jsonl")).unwrap_or_default()
}

#[test]
fn allow_delivers_one_private_png_and_cleans_up_on_exit() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("allow");
    let mut portal = PortalChild::start(&bus, xvfb.display, &runtime, "allow", &[]);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(
            wait_for_name(&connection, SERVICE, TIMEOUT).await,
            "the backend did not appear on the bus"
        );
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
        assert!(path.as_str().starts_with(REQUEST_PREFIX), "{}", path);
        let uri = variant_text(&results, "uri").expect("uri in method results");
        assert!(uri.starts_with("file://"), "{uri}");
        let file = uri.strip_prefix("file://").expect("local file path");
        let metadata = std::fs::metadata(file).expect("captured file exists");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(decode_png(std::path::Path::new(file)), SCREEN_SIZE);
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 0);
        let response_uri = variant_text(&response.1, "uri").expect("uri in Response");
        assert_eq!(response_uri, uri);
        let entries = policy_lines(&runtime);
        assert!(
            entries
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "delivered"),
            "policy log is missing the delivered record: {entries:?}"
        );
        assert!(
            !raw_policy_text(&runtime).contains("org.test.Caller"),
            "the policy log must not contain the owner name"
        );
    });
    assert_eq!(
        png_files(&runtime).len(),
        1,
        "file must exist while running"
    );
    drop(bus);
    assert!(
        portal.wait_for_exit(Duration::from_secs(10)),
        "backend did not exit when the bus went away"
    );
    assert!(
        png_files(&runtime).is_empty(),
        "delivered files must be removed on exit"
    );
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn deny_answers_with_response_code_one_and_no_file() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("deny");
    let mut portal = PortalChild::start(&bus, xvfb.display, &runtime, "deny", &[]);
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
        assert!(!results.contains_key("uri"));
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 1);
        assert!(!response.1.contains_key("uri"));
        assert!(png_files(&runtime).is_empty());
        let entries = policy_lines(&runtime);
        assert!(
            entries
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "denied"),
            "policy log is missing the denied record: {entries:?}"
        );
    });
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn ask_without_a_display_blocks_with_a_localized_reason() {
    let bus = Bus::start();
    let runtime = fresh_dir("ask");
    let mut portal = PortalChild::start(&bus, 910, &runtime, "ask", &[]);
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
        assert!(!results.contains_key("uri"));
        let reason = variant_text(&results, "reason").expect("blocked reason in results");
        assert!(!reason.trim().is_empty());
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 1);
        let response_reason = variant_text(&response.1, "reason").expect("reason in Response");
        assert_eq!(response_reason, reason);
        assert!(png_files(&runtime).is_empty());
        let entries = policy_lines(&runtime);
        assert!(
            entries
                .iter()
                .any(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "blocked"),
            "policy log is missing the blocked record: {entries:?}"
        );
    });
    drop(bus);
    assert!(
        portal.wait_for_exit(Duration::from_secs(10)),
        "backend did not exit when the bus went away"
    );
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn allow_serves_two_owners_with_separate_files() {
    let bus = Bus::start();
    let xvfb = Xvfb::start("640x480x24");
    let runtime = fresh_dir("two-owners");
    let mut portal = PortalChild::start(&bus, xvfb.display, &runtime, "allow", &[]);
    zbus::block_on(async {
        let connection = bus.connect().await;
        assert!(wait_for_name(&connection, SERVICE, TIMEOUT).await);
        let other = zbus::connection::Builder::address(bus.address.as_str())
            .build()
            .await
            .expect("second client");
        let mut responses = response_stream(&connection).await;
        let first = ScreenshotPortalProxy::new(&connection)
            .await
            .expect("first proxy");
        let second = ScreenshotPortalProxy::new(&other)
            .await
            .expect("second proxy");
        let first_call = first.screenshot(dummy_handle(), "org.test.First", "", call_options());
        let second_call = second.screenshot(dummy_handle(), "org.test.Second", "", call_options());
        let replies = bounded(
            async { Some((first_call.await, second_call.await)) },
            TIMEOUT,
        )
        .await
        .flatten()
        .expect("two screenshots timed out");
        let (first_reply, second_reply) = replies;
        let (first_path, first_results) = first_reply.expect("first screenshot");
        let (second_path, second_results) = second_reply.expect("second screenshot");
        assert_ne!(first_path.as_str(), second_path.as_str());
        assert!(variant_text(&first_results, "uri").is_some());
        assert!(variant_text(&second_results, "uri").is_some());
        let first_response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("first Response");
        let second_response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("second Response");
        assert_eq!(first_response.0, 0);
        assert_eq!(second_response.0, 0);
        let files = png_files(&runtime);
        assert_eq!(files.len(), 2, "each owner gets exactly one file");
        for file in &files {
            let metadata = std::fs::metadata(file).expect("file");
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        }
        let delivered = policy_lines(&runtime)
            .into_iter()
            .filter(|(_, kind, _, outcome)| kind == "screenshot" && outcome == "delivered")
            .count();
        assert_eq!(delivered, 2);
    });
    portal.kill();
    let _ = std::fs::remove_dir_all(&runtime);
}

#[test]
fn a_terminal_request_frees_the_owner_slot() {
    let policy: Arc<dyn PolicySink> = Arc::new(MemoryPolicyLog::default());
    let core = PortalCore::new(CoreConfig {
        consent: ConsentMode::Deny,
        runtime_dir: std::env::temp_dir().join("satuk-portal-core-state"),
        lang: Language::English,
        policy,
        gate: Arc::new(MissingDialog {
            lang: Language::English,
        }),
        lock: Arc::new(FlagLock::new(false)),
        flag: None,
    });
    let id = core.register_screenshot(":1.test").expect("register");
    core.refuse_now(id, Outcome::Denied, None);
    assert_eq!(core.request_state(id), Some(State::Denied));
    assert!(core.register_screenshot(":1.test").is_ok());
    core.shutdown();
}
