#![forbid(unsafe_code)]

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use common::harness::*;
use futures_lite::future::race;
use satukportal::backend::{GateResult, GatedDialog, PortalCore, ScreenshotBackend, TestControl};
use satukportal::consent::State;
use satukportal::locale::Language;
use satukportal::policy::{FlagLock, LockSource, MemoryPolicyLog, PolicySink};

const LOCKED_REASON: &str = "The session is locked, so the screenshot request was refused.";
const DUPLICATE_REASON: &str = "This application already has a pending screenshot request.";

enum Step {
    Prompted(u64),
    Replied,
}

async fn serve(core: &Arc<PortalCore>, bus: &Bus) -> zbus::Connection {
    zbus::connection::Builder::address(bus.address.as_str())
        .name(SERVICE)
        .serve_at(SERVICE_PATH, ScreenshotBackend { core: core.clone() })
        .serve_at(TEST_CONTROL_PATH, TestControl { core: core.clone() })
        .build()
        .await
        .expect("serve the backend")
}

struct Fixture {
    bus: Bus,
    core: Arc<PortalCore>,
    gate: Arc<GatedDialog>,
    policy: Arc<MemoryPolicyLog>,
    runtime: std::path::PathBuf,
    xvfb: Option<Xvfb>,
}

fn fixture(tag: &str, with_display: bool) -> Fixture {
    let bus = Bus::start();
    let gate = Arc::new(GatedDialog::new());
    let policy = Arc::new(MemoryPolicyLog::default());
    let sink: Arc<dyn PolicySink> = policy.clone();
    let flag = Arc::new(FlagLock::new(false));
    let lock: Arc<dyn LockSource> = flag.clone();
    let runtime = fresh_dir(tag);
    let core = Arc::new(PortalCore::new(satukportal::backend::CoreConfig {
        consent: satukportal::backend::ConsentMode::Ask,
        runtime_dir: runtime.clone(),
        lang: Language::English,
        policy: sink,
        gate: gate.clone(),
        lock,
        flag: Some(flag),
    }));
    let xvfb = if with_display {
        let xvfb = Xvfb::start("640x480x24");
        let session = satukportal::capture::connect_x(Some(&format!(":{}", xvfb.display)))
            .expect("connect to Xvfb");
        core.attach_x(session);
        Some(xvfb)
    } else {
        None
    };
    Fixture {
        bus,
        core,
        gate,
        policy,
        runtime,
        xvfb,
    }
}

async fn prompt_or_reply<F: Future>(gate: &GatedDialog, mut call: std::pin::Pin<&mut F>) -> Step {
    let reply = async {
        let _ = call.as_mut().await;
        Step::Replied
    };
    let prompt = async {
        gate.wait_entered()
            .await
            .map_or(Step::Replied, Step::Prompted)
    };
    race(prompt, reply).await
}

#[test]
fn lock_during_prompting_denies_the_request() {
    let mut fx = fixture("lock", false);
    zbus::block_on(async {
        let server = serve(&fx.core, &fx.bus).await;
        let client = fx.bus.connect().await;
        let mut responses = response_stream(&client).await;
        let proxy = ScreenshotPortalProxy::new(&client)
            .await
            .expect("screenshot proxy");
        let mut call =
            Box::pin(proxy.screenshot(dummy_handle(), "org.test.Caller", "", HashMap::new()));
        let id = match bounded(prompt_or_reply(&fx.gate, call.as_mut()), TIMEOUT)
            .await
            .expect("request neither prompted nor replied")
        {
            Step::Prompted(id) => id,
            Step::Replied => panic!("request completed without prompting"),
        };
        fx.core.simulate_lock(true);
        let reply = bounded(call.as_mut(), TIMEOUT)
            .await
            .expect("no reply after the lock")
            .expect("screenshot call failed");
        let (_, results) = reply;
        let reason = variant_text(&results, "reason").expect("locked reason");
        assert_eq!(reason, LOCKED_REASON);
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 1);
        assert_eq!(
            variant_text(&response.1, "reason").as_deref(),
            Some(LOCKED_REASON)
        );
        assert_eq!(fx.core.request_state(id), Some(State::Denied));
        assert!(png_files(&fx.runtime).is_empty());
        assert!(
            fx.policy
                .lines()
                .iter()
                .any(|line| line.contains(&format!("\"id\":{id}")) && line.contains("\"denied\"")),
            "missing denied record for request {id}: {:?}",
            fx.policy.lines()
        );
        drop(client);
        drop(server);
    });
    if let Some(mut server) = fx.xvfb.take() {
        server.stop();
    }
    drop(fx);
}

#[test]
fn requester_vanishing_cancels_without_a_file() {
    let mut fx = fixture("vanish", false);
    zbus::block_on(async {
        let server = serve(&fx.core, &fx.bus).await;
        let watch = satukportal::backend::watch_name_owner_changed(server.clone(), fx.core.clone());
        let body = async {
            let client = fx.bus.connect().await;
            let proxy = ScreenshotPortalProxy::new(&client)
                .await
                .expect("screenshot proxy");
            let mut call =
                Box::pin(proxy.screenshot(dummy_handle(), "org.test.Caller", "", HashMap::new()));
            let id = match bounded(prompt_or_reply(&fx.gate, call.as_mut()), TIMEOUT)
                .await
                .expect("request neither prompted nor replied")
            {
                Step::Prompted(id) => id,
                Step::Replied => panic!("request completed without prompting"),
            };
            drop(call);
            drop(proxy);
            drop(client);
            bounded(fx.gate.wait_cancelled(), TIMEOUT)
                .await
                .expect("the gate was never cancelled");
            assert_eq!(fx.core.request_state(id), Some(State::Cancelled));
            assert!(png_files(&fx.runtime).is_empty());
            assert!(
                fx.policy
                    .lines()
                    .iter()
                    .any(|line| line.contains(&format!("\"id\":{id}"))
                        && line.contains("\"cancelled\"")),
                "missing cancelled record for request {id}: {:?}",
                fx.policy.lines()
            );
        };
        race(
            async {
                body.await;
            },
            async {
                watch.await.ok();
            },
        )
        .await;
    });
    if let Some(mut server) = fx.xvfb.take() {
        server.stop();
    }
    drop(fx);
}

#[test]
fn a_second_request_from_the_same_owner_is_denied() {
    let mut fx = fixture("duplicate", true);
    zbus::block_on(async {
        let server = serve(&fx.core, &fx.bus).await;
        let client = fx.bus.connect().await;
        let mut responses = response_stream(&client).await;
        let proxy = ScreenshotPortalProxy::new(&client)
            .await
            .expect("screenshot proxy");
        let mut call =
            Box::pin(proxy.screenshot(dummy_handle(), "org.test.Caller", "", HashMap::new()));
        let id = match bounded(prompt_or_reply(&fx.gate, call.as_mut()), TIMEOUT)
            .await
            .expect("request neither prompted nor replied")
        {
            Step::Prompted(id) => id,
            Step::Replied => panic!("request completed without prompting"),
        };
        assert_eq!(fx.core.request_state(id), Some(State::Prompting));
        let duplicate = bounded(
            proxy.screenshot(dummy_handle(), "org.test.Caller", "", HashMap::new()),
            TIMEOUT,
        )
        .await
        .expect("duplicate request timed out")
        .expect("duplicate request failed");
        let (path, results) = duplicate;
        assert!(path.as_str().contains("dup"), "{}", path);
        assert_eq!(
            variant_text(&results, "reason").as_deref(),
            Some(DUPLICATE_REASON)
        );
        let response = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(response.0, 1);
        assert_eq!(
            variant_text(&response.1, "reason").as_deref(),
            Some(DUPLICATE_REASON)
        );
        assert!(
            fx.policy
                .lines()
                .iter()
                .any(|line| line.contains(&format!("\"id\":{id}")) && line.contains("\"denied\"")),
            "missing denied record for the duplicate: {:?}",
            fx.policy.lines()
        );
        assert_eq!(fx.core.request_state(id), Some(State::Prompting));
        fx.gate.resolve(id, GateResult::Grant);
        let reply = bounded(call.as_mut(), TIMEOUT)
            .await
            .expect("no reply after the grant")
            .expect("screenshot call failed");
        let (_, results) = reply;
        let uri = variant_text(&results, "uri").expect("uri after the grant");
        let file = uri.strip_prefix("file://").expect("local file path");
        let metadata = std::fs::metadata(file).expect("captured file exists");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(png_files(&fx.runtime).len(), 1);
        let delivered = next_response(&mut responses, TIMEOUT)
            .await
            .expect("no Response signal");
        assert_eq!(delivered.0, 0);
        assert_eq!(
            variant_text(&delivered.1, "uri").as_deref(),
            Some(uri.as_str())
        );
        assert_eq!(fx.core.request_state(id), Some(State::Delivered));
        assert!(
            fx.policy.lines().iter().any(
                |line| line.contains(&format!("\"id\":{id}")) && line.contains("\"delivered\"")
            ),
            "missing delivered record: {:?}",
            fx.policy.lines()
        );
        drop(client);
        drop(server);
    });
    if let Some(mut server) = fx.xvfb.take() {
        server.stop();
    }
    fx.core.shutdown();
    drop(fx);
}
