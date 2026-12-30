use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use futures_lite::StreamExt;
use zbus::message::{Header, Type as MessageType};
use zbus::object_server::SignalEmitter;
use zbus::{
    Connection, MatchRule, MessageStream, ObjectPath, OwnedObjectPath, OwnedVariant, Variant,
    interface,
};

use crate::capture::{self, CaptureError, XSession};
use crate::consent::{Event, Kind, RegisterError, Registry, State, StateChange, Target};
use crate::indicator::{self, StatusIndicator};
use crate::locale::{self, Catalog, Language};
use crate::policy::{Clock, FlagLock, LockSource, Outcome, PolicyRecord, PolicySink};
use crate::routing;

pub enum ConsentMode {
    Allow,
    Deny,
    Ask,
}

impl ConsentMode {
    pub fn parse(value: &str) -> Option<ConsentMode> {
        match value {
            "allow" => Some(ConsentMode::Allow),
            "deny" => Some(ConsentMode::Deny),
            "ask" => Some(ConsentMode::Ask),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ConsentMode::Allow => "allow",
            ConsentMode::Deny => "deny",
            ConsentMode::Ask => "ask",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RequestView {
    pub id: u64,
    pub kind: Kind,
    pub target: Target,
    pub app_id: String,
    pub parent_window: String,
    pub interactive: bool,
    pub modal: bool,
}

pub enum GateResult {
    Grant,
    Refuse {
        outcome: Outcome,
        reason_key: &'static str,
    },
    Cancelled,
}

pub trait ConsentGate: Send + Sync {
    fn decide(&self, view: RequestView) -> Pin<Box<dyn Future<Output = GateResult> + Send + '_>>;
    fn abort(&self, id: u64);
}

pub struct MissingDialog {
    pub lang: Language,
}

impl ConsentGate for MissingDialog {
    fn decide(&self, _view: RequestView) -> Pin<Box<dyn Future<Output = GateResult> + Send + '_>> {
        Box::pin(async {
            GateResult::Refuse {
                outcome: Outcome::Blocked,
                reason_key: locale::DIALOG_UNAVAILABLE,
            }
        })
    }

    fn abort(&self, _id: u64) {}
}

#[derive(Default)]
struct GateSlot {
    decision: Option<GateResult>,
    waker: Option<Waker>,
}

#[derive(Default)]
struct GateSlots {
    slots: HashMap<u64, GateSlot>,
}

#[derive(Default)]
struct GateEvents {
    entered: Option<u64>,
    entered_waker: Option<Waker>,
    cancelled: u64,
    cancelled_waker: Option<Waker>,
}

pub struct GatedDialog {
    slots: Arc<Mutex<GateSlots>>,
    events: Arc<Mutex<GateEvents>>,
}

impl Default for GatedDialog {
    fn default() -> GatedDialog {
        GatedDialog::new()
    }
}

impl GatedDialog {
    pub fn new() -> GatedDialog {
        GatedDialog {
            slots: Arc::new(Mutex::new(GateSlots::default())),
            events: Arc::new(Mutex::new(GateEvents::default())),
        }
    }

    fn lock<'a, T>(
        guard: Result<
            std::sync::MutexGuard<'a, T>,
            std::sync::PoisonError<std::sync::MutexGuard<'a, T>>,
        >,
    ) -> std::sync::MutexGuard<'a, T> {
        guard.unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn wait_entered(&self) -> Pin<Box<dyn Future<Output = Option<u64>> + Send + '_>> {
        let events = self.events.clone();
        Box::pin(async move {
            std::future::poll_fn(|cx| {
                let mut guard = Self::lock(events.lock());
                if let Some(id) = guard.entered.take() {
                    Poll::Ready(Some(id))
                } else {
                    guard.entered_waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            })
            .await
        })
    }

    pub fn wait_cancelled(&self) -> Pin<Box<dyn Future<Output = u64> + Send + '_>> {
        let events = self.events.clone();
        Box::pin(async move {
            std::future::poll_fn(|cx| {
                let mut guard = Self::lock(events.lock());
                if guard.cancelled > 0 {
                    Poll::Ready(guard.cancelled)
                } else {
                    guard.cancelled_waker = Some(cx.waker().clone());
                    Poll::Pending
                }
            })
            .await
        })
    }

    pub fn resolve(&self, id: u64, result: GateResult) {
        let mut guard = Self::lock(self.slots.lock());
        if let Some(slot) = guard.slots.get_mut(&id) {
            slot.decision = Some(result);
            if let Some(waker) = slot.waker.take() {
                waker.wake();
            }
        }
    }

    fn notify_entered(&self, id: u64) {
        let mut guard = Self::lock(self.events.lock());
        guard.entered = Some(id);
        if let Some(waker) = guard.entered_waker.take() {
            waker.wake();
        }
    }

    fn notify_cancelled(&self) {
        let mut guard = Self::lock(self.events.lock());
        guard.cancelled += 1;
        if let Some(waker) = guard.cancelled_waker.take() {
            waker.wake();
        }
    }
}

struct GateFuture {
    slots: Arc<Mutex<GateSlots>>,
    id: u64,
}

impl Future for GateFuture {
    type Output = GateResult;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<GateResult> {
        let this = self.get_mut();
        let mut guard = this
            .slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(slot) = guard.slots.get_mut(&this.id) {
            if let Some(decision) = slot.decision.take() {
                return Poll::Ready(decision);
            }
            slot.waker = Some(cx.waker().clone());
        }
        Poll::Pending
    }
}

impl ConsentGate for GatedDialog {
    fn decide(&self, view: RequestView) -> Pin<Box<dyn Future<Output = GateResult> + Send + '_>> {
        let slots = self.slots.clone();
        {
            let mut guard = self
                .slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.slots.entry(view.id).or_default();
        }
        self.notify_entered(view.id);
        Box::pin(GateFuture { slots, id: view.id })
    }

    fn abort(&self, id: u64) {
        self.resolve(id, GateResult::Cancelled);
        self.notify_cancelled();
    }
}

pub enum FlowOutcome {
    Delivered {
        uri: String,
    },
    Refused {
        outcome: Outcome,
        reason_key: Option<&'static str>,
    },
    Cancelled,
}

pub struct FileRecord {
    pub path: PathBuf,
    pub id: u64,
    pub created: Instant,
}

#[derive(Default)]
struct CaptureHold {
    paused: bool,
    wakers: Vec<Waker>,
}

pub struct CoreConfig {
    pub consent: ConsentMode,
    pub runtime_dir: PathBuf,
    pub lang: Language,
    pub policy: Arc<dyn PolicySink>,
    pub gate: Arc<dyn ConsentGate>,
    pub lock: Arc<dyn LockSource>,
    pub flag: Option<Arc<FlagLock>>,
}

pub struct PortalCore {
    consent: ConsentMode,
    runtime_dir: PathBuf,
    lang: Language,
    catalog: &'static Catalog,
    registry: Mutex<Registry>,
    policy: Arc<dyn PolicySink>,
    gate: Arc<dyn ConsentGate>,
    lock: Arc<dyn LockSource>,
    flag: Option<Arc<FlagLock>>,
    files: Mutex<Vec<FileRecord>>,
    x: Mutex<Option<XSession>>,
    indicator: Mutex<Arc<dyn StatusIndicator>>,
    hold: Mutex<CaptureHold>,
    terminating: AtomicBool,
    clock: Clock,
    duplicate_counter: AtomicU64,
}

impl PortalCore {
    pub fn new(config: CoreConfig) -> PortalCore {
        PortalCore {
            consent: config.consent,
            runtime_dir: config.runtime_dir,
            lang: config.lang,
            catalog: Catalog::embedded(),
            registry: Mutex::new(Registry::new()),
            policy: config.policy,
            gate: config.gate,
            lock: config.lock,
            flag: config.flag,
            files: Mutex::new(Vec::new()),
            x: Mutex::new(None),
            indicator: Mutex::new(Arc::new(indicator::NoopIndicator)),
            hold: Mutex::new(CaptureHold::default()),
            terminating: AtomicBool::new(false),
            clock: Clock::new(),
            duplicate_counter: AtomicU64::new(0),
        }
    }

    pub fn attach_x(&self, session: XSession) {
        let mut guard = self
            .x
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(session);
    }

    pub fn attach_indicator(&self, sink: Arc<dyn StatusIndicator>) {
        let mut guard = self
            .indicator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = sink;
    }

    pub fn is_locked(&self) -> bool {
        self.lock.locked()
    }

    pub fn is_terminating(&self) -> bool {
        self.terminating.load(Ordering::SeqCst)
    }

    pub fn set_capture_hold(&self, paused: bool) {
        let mut guard = self
            .hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.paused = paused;
        if !paused {
            Self::wake_paused(&mut guard);
        }
    }

    fn release_capture_hold(&self) {
        let mut guard = self
            .hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.paused = false;
        Self::wake_paused(&mut guard);
    }

    fn wake_paused(hold: &mut CaptureHold) {
        for waker in hold.wakers.drain(..) {
            waker.wake();
        }
    }

    async fn wait_for_capture_turn(&self, id: u64) {
        std::future::poll_fn(|cx| {
            let mut guard = self
                .hold
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !guard.paused {
                return Poll::Ready(());
            }
            let capturing = self.with_registry(|registry| {
                registry.get(id).map(|request| request.state) == Some(State::Capturing)
            });
            if !capturing {
                return Poll::Ready(());
            }
            guard.wakers.push(cx.waker().clone());
            Poll::Pending
        })
        .await;
    }

    pub fn lang(&self) -> Language {
        self.lang
    }

    pub fn catalog_text(&self, key: &str) -> String {
        self.catalog.text(self.lang, key)
    }

    pub fn consent(&self) -> &ConsentMode {
        &self.consent
    }

    pub fn simulate_lock(&self, locked: bool) {
        if let Some(flag) = &self.flag {
            flag.set(locked);
        }
        if locked {
            self.lock_changed();
        }
    }

    pub fn lock_changed(&self) {
        if !self.lock.locked() {
            return;
        }
        let changes = self.with_registry(|registry| registry.apply_lock());
        for change in &changes {
            if change.from == State::Prompting {
                self.gate.abort(change.id);
            }
            self.log_terminal(change);
        }
        self.release_capture_hold();
    }

    pub fn owner_gone(&self, owner: &str) {
        let changes = self.with_registry(|registry| registry.apply_owner_gone(owner));
        for change in &changes {
            self.gate.abort(change.id);
            self.log_terminal(change);
        }
        self.release_capture_hold();
    }

    pub fn has_owner(&self, owner: &str) -> bool {
        self.with_registry(|registry| registry.has_owner(owner))
    }

    pub fn close_request(&self, id: u64, requester: &str) -> bool {
        let owner = self.with_registry(|registry| registry.request_owner(id).map(str::to_owned));
        if owner.as_deref() != Some(requester) {
            return false;
        }
        let change = self.with_registry(|registry| registry.apply(id, Event::RequesterGone).ok());
        match change {
            Some(change) => {
                self.gate.abort(id);
                self.log_terminal(&change);
                self.release_capture_hold();
                true
            }
            None => false,
        }
    }

    pub fn register_screenshot(&self, owner: &str) -> Result<u64, RegisterError> {
        self.with_registry(|registry| registry.register(owner, Kind::Screenshot, Target::Output))
    }

    pub fn request_state(&self, id: u64) -> Option<State> {
        self.with_registry(|registry| registry.get(id).map(|request| request.state))
    }

    pub fn log_duplicate(&self, pending_id: u64) {
        self.log(pending_id, Outcome::Denied);
    }

    pub fn refuse_now(
        &self,
        id: u64,
        outcome: Outcome,
        reason_key: Option<&'static str>,
    ) -> FlowOutcome {
        let applied = self.with_registry(|registry| registry.apply(id, Event::Deny).ok());
        match applied {
            Some(_) => {
                self.log(id, outcome);
                FlowOutcome::Refused {
                    outcome,
                    reason_key,
                }
            }
            None => self.outcome_for_state(id),
        }
    }

    pub async fn resolve_screenshot(&self, id: u64, view: RequestView) -> FlowOutcome {
        match self.consent {
            ConsentMode::Allow => {
                if self.grant(id) {
                    self.deliver(id).await
                } else {
                    self.outcome_for_state(id)
                }
            }
            ConsentMode::Deny => self.refuse_now(id, Outcome::Denied, None),
            ConsentMode::Ask => {
                let prompted =
                    self.with_registry(|registry| registry.apply(id, Event::Prompt).ok());
                if prompted.is_none() {
                    return self.outcome_for_state(id);
                }
                match self.gate.decide(view).await {
                    GateResult::Grant => {
                        if self.grant(id) {
                            self.deliver(id).await
                        } else {
                            self.outcome_for_state(id)
                        }
                    }
                    GateResult::Refuse {
                        outcome,
                        reason_key,
                    } => self.refuse_now(id, outcome, Some(reason_key)),
                    GateResult::Cancelled => self.outcome_for_state(id),
                }
            }
        }
    }

    fn grant(&self, id: u64) -> bool {
        self.with_registry(|registry| registry.apply(id, Event::Grant).ok())
            .is_some()
    }

    async fn deliver(&self, id: u64) -> FlowOutcome {
        let started = self.with_registry(|registry| registry.apply(id, Event::StartCapture).ok());
        if started.is_none() {
            return self.outcome_for_state(id);
        }
        let indicator = self
            .indicator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if indicator::Model::visible_for(State::Capturing) {
            indicator.set_stop_enabled(indicator::Model::stop_active_for(State::Capturing));
            indicator.show();
        }
        self.wait_for_capture_turn(id).await;
        let captured = {
            let guard = self
                .x
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.as_ref() {
                Some(session) => capture::capture_root(&session.conn, session.screen),
                None => Err(CaptureError::NoDisplay),
            }
        };
        indicator.hide();
        let png = match captured {
            Ok(frame) => frame.png,
            Err(error) => return self.fail_capture(id, error),
        };
        if self.request_state(id) != Some(State::Capturing) {
            return self.outcome_for_state(id);
        }
        let path = match capture::write_png_file(&self.runtime_dir, &png) {
            Ok(path) => path,
            Err(error) => return self.fail_capture(id, error),
        };
        self.files
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(FileRecord {
                path: path.clone(),
                id,
                created: Instant::now(),
            });
        let delivered = self.with_registry(|registry| registry.apply(id, Event::Deliver).ok());
        if delivered.is_none() {
            capture::remove_file(&path);
            self.files
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|recorded| recorded.path != path);
            return self.outcome_for_state(id);
        }
        self.log(id, Outcome::Delivered);
        FlowOutcome::Delivered {
            uri: capture::file_uri(&path),
        }
    }

    fn fail_capture(&self, id: u64, error: CaptureError) -> FlowOutcome {
        eprintln!("satuk-portal: {error}");
        let _ = self.with_registry(|registry| registry.apply(id, Event::Fail).ok());
        self.log(id, Outcome::Failed);
        FlowOutcome::Refused {
            outcome: Outcome::Failed,
            reason_key: Some(locale::CAPTURE_FAILED),
        }
    }

    fn outcome_for_state(&self, id: u64) -> FlowOutcome {
        let found = self.with_registry(|registry| {
            registry
                .get(id)
                .map(|request| (request.state, request.stopped))
        });
        let (state, stopped) = found.unwrap_or((State::Cancelled, false));
        match state {
            State::Denied => FlowOutcome::Refused {
                outcome: Outcome::Denied,
                reason_key: Some(locale::LOCKED),
            },
            State::Revoked => FlowOutcome::Refused {
                outcome: Outcome::Revoked,
                reason_key: Some(if stopped {
                    locale::STOPPED
                } else {
                    locale::LOCKED
                }),
            },
            _ => FlowOutcome::Cancelled,
        }
    }

    fn log_terminal(&self, change: &StateChange) {
        let outcome = Outcome::from_terminal_state(change.to).unwrap_or(Outcome::Denied);
        self.log(change.id, outcome);
    }

    fn log(&self, id: u64, outcome: Outcome) {
        let duration_ms = self
            .with_registry(|registry| {
                registry.get(id).map(|request| {
                    request.started.elapsed().as_millis().min(u64::MAX as u128) as u64
                })
            })
            .unwrap_or(0);
        self.policy.record(PolicyRecord {
            ts_ms: self.clock.elapsed_ms(),
            id,
            kind: "screenshot",
            duration_ms,
            outcome,
        });
    }

    pub fn terminate(&self) {
        self.terminating.store(true, Ordering::SeqCst);
        let changes = self.with_registry(|registry| registry.apply_termination());
        for change in &changes {
            if change.from == State::Prompting {
                self.gate.abort(change.id);
            }
            self.log_terminal(change);
        }
        self.release_capture_hold();
        let indicator = self
            .indicator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        indicator.set_stop_enabled(false);
        indicator.hide();
        let mut files = self
            .files
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for record in files.drain(..) {
            capture::remove_file(&record.path);
        }
    }

    pub fn stop_captures(&self) {
        let changes = self.with_registry(|registry| registry.apply_stop());
        for change in &changes {
            self.log_terminal(change);
        }
        self.release_capture_hold();
        let indicator = self
            .indicator
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        indicator.set_stop_enabled(false);
        indicator.hide();
    }

    pub fn shutdown(&self) {
        let mut files = self
            .files
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for record in files.drain(..) {
            capture::remove_file(&record.path);
        }
    }

    fn with_registry<R>(&self, body: impl FnOnce(&mut Registry) -> R) -> R {
        let mut guard = self
            .registry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        body(&mut guard)
    }

    fn duplicate_path(&self, pending_id: u64) -> String {
        let serial = self.duplicate_counter.fetch_add(1, Ordering::Relaxed);
        routing::request_path(pending_id, Some(&format!("dup{serial}")))
    }
}

impl indicator::StopSink for PortalCore {
    fn stop_requested(&self) {
        self.stop_captures();
    }
}

pub struct ScreenshotBackend {
    pub core: Arc<PortalCore>,
}

fn option_bool(options: &HashMap<String, OwnedVariant>, key: &str) -> Option<bool> {
    let value = options.get(key)?;
    bool::try_from(value).ok()
}

#[interface(name = "org.freedesktop.impl.portal.Screenshot")]
impl ScreenshotBackend {
    async fn screenshot(
        &self,
        handle: OwnedObjectPath,
        app_id: String,
        parent_window: String,
        options: HashMap<String, OwnedVariant>,
        #[zbus(header)] header: Header<'_>,
        #[zbus(connection)] connection: &Connection,
    ) -> zbus::fdo::Result<(OwnedObjectPath, HashMap<String, OwnedVariant>)> {
        let _ = handle;
        if self.core.is_terminating() {
            return Err(zbus::fdo::Error::Failed(
                "the portal is shutting down".to_owned(),
            ));
        }
        let owner = header
            .sender()
            .map(|name| name.as_str().to_owned())
            .ok_or_else(|| zbus::fdo::Error::Failed("missing sender".into()))?;
        let interactive = option_bool(&options, "interactive").unwrap_or(false);
        let modal = option_bool(&options, "modal").unwrap_or(false);

        let registered = self.core.register_screenshot(owner.as_str());
        let (id, path_string) = match registered {
            Ok(id) => (Some(id), routing::request_path(id, None)),
            Err(RegisterError::PendingDuplicate { pending_id }) => {
                self.core.log_duplicate(pending_id);
                (None, self.core.duplicate_path(pending_id))
            }
        };
        let object_path = ObjectPath::try_from(path_string)
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;
        let owned_path = OwnedObjectPath::from(object_path.clone());
        connection
            .object_server()
            .at(
                &object_path,
                PortalRequest {
                    core: self.core.clone(),
                    id: id.unwrap_or(0),
                    owner: owner.clone(),
                },
            )
            .await
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;

        let flow = match id {
            Some(id) => {
                if self.core.is_locked() {
                    self.core
                        .refuse_now(id, Outcome::Denied, Some(locale::LOCKED))
                } else {
                    let view = RequestView {
                        id,
                        kind: Kind::Screenshot,
                        target: Target::Output,
                        app_id,
                        parent_window,
                        interactive,
                        modal,
                    };
                    self.core.resolve_screenshot(id, view).await
                }
            }
            None => FlowOutcome::Refused {
                outcome: Outcome::Denied,
                reason_key: Some(locale::DUPLICATE),
            },
        };

        let mut results: HashMap<String, OwnedVariant> = HashMap::new();
        let code = match &flow {
            FlowOutcome::Delivered { uri } => {
                let value = Variant::new(uri.clone())
                    .try_to_owned()
                    .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;
                results.insert("uri".to_owned(), value);
                0u32
            }
            FlowOutcome::Refused {
                outcome: _,
                reason_key,
            } => {
                if let Some(key) = reason_key {
                    let text = self.core.catalog_text(key);
                    let value = Variant::new(text)
                        .try_to_owned()
                        .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;
                    results.insert("reason".to_owned(), value);
                }
                1u32
            }
            FlowOutcome::Cancelled => {
                let _ = connection
                    .object_server()
                    .remove::<PortalRequest, _>(&object_path)
                    .await;
                return Ok((owned_path, results));
            }
        };

        let emitter = SignalEmitter::new(connection, &object_path)
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;
        PortalRequestSignals::response(&emitter, code, results.clone())
            .await
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;
        let _ = connection
            .object_server()
            .remove::<PortalRequest, _>(&object_path)
            .await;
        Ok((owned_path, results))
    }
}

pub struct PortalRequest {
    core: Arc<PortalCore>,
    id: u64,
    owner: String,
}

#[interface(name = "org.freedesktop.impl.portal.Request")]
impl PortalRequest {
    async fn close(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let sender = header.sender().map(|name| name.to_owned());
        if sender.as_deref() == Some(self.owner.as_str())
            && self.core.close_request(self.id, &self.owner)
        {
            let _ = PortalRequestSignals::response(&emitter, 1, HashMap::new()).await;
        }
        Ok(())
    }

    #[zbus(signal)]
    async fn response(
        signal_emitter: &SignalEmitter<'_>,
        response: u32,
        results: HashMap<String, OwnedVariant>,
    ) -> zbus::Result<()>;
}

pub struct TestControl {
    pub core: Arc<PortalCore>,
}

#[interface(name = "com.satuk.portal.TestControl")]
impl TestControl {
    async fn simulate_lock(&self) -> zbus::fdo::Result<()> {
        self.core.simulate_lock(true);
        Ok(())
    }

    async fn simulate_unlock(&self) -> zbus::fdo::Result<()> {
        self.core.simulate_lock(false);
        Ok(())
    }

    async fn hold_captures(&self) -> zbus::fdo::Result<()> {
        self.core.set_capture_hold(true);
        Ok(())
    }

    async fn resume_captures(&self) -> zbus::fdo::Result<()> {
        self.core.set_capture_hold(false);
        Ok(())
    }
}

pub async fn build_connection(
    core: Arc<PortalCore>,
    test_control: bool,
) -> zbus::Result<Connection> {
    let connection = zbus::connection::Builder::session()
        .name(routing::SERVICE_NAME)
        .serve_at(
            routing::SERVICE_PATH,
            ScreenshotBackend { core: core.clone() },
        )
        .build()
        .await?;
    if test_control {
        connection
            .object_server()
            .at(routing::TEST_CONTROL_PATH, TestControl { core })
            .await?;
    }
    Ok(connection)
}

pub async fn watch_name_owner_changed(
    connection: Connection,
    core: Arc<PortalCore>,
) -> zbus::Result<()> {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender("org.freedesktop.DBus")
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .build()?;
    let mut stream = MessageStream::for_match_rule(rule, &connection, None).await?;
    while let Some(message) = stream.next().await {
        let message = match message {
            Ok(message) => message,
            Err(_) => break,
        };
        let header = message.header();
        if header.member().map(|member| member.as_str()) != Some("NameOwnerChanged") {
            continue;
        }
        let (name, _old, new): (String, String, String) = match message.body().deserialize() {
            Ok(fields) => fields,
            Err(_) => continue,
        };
        if !new.is_empty() {
            continue;
        }
        if core.has_owner(&name) {
            core.owner_gone(&name);
        }
    }
    Ok(())
}

pub struct LogindSetup {
    pub connection: Connection,
    pub session: ObjectPath<'static>,
    pub initial_locked: bool,
}

pub async fn read_locked_hint(connection: &Connection, session: &ObjectPath<'_>) -> Option<bool> {
    let reply = connection
        .call_method(
            Some("org.freedesktop.login1"),
            session,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.login1.Session", "LockedHint"),
        )
        .await
        .ok()?;
    let body = reply.body();
    let value: Variant = body.deserialize().ok()?;
    value.downcast_ref::<bool>().ok()
}

pub async fn try_logind(uid: Option<u32>) -> Option<LogindSetup> {
    let uid = uid?;
    let connection = Connection::system().await.ok()?;
    let reply = connection
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "ListSessions",
            &(),
        )
        .await
        .ok()?;
    let body = reply.body();
    let sessions: Vec<(String, u32, String, String, OwnedObjectPath)> = body.deserialize().ok()?;
    let session = sessions
        .iter()
        .find(|entry| entry.1 == uid)
        .map(|entry| entry.4.clone())?;
    let initial_locked = read_locked_hint(&connection, &session)
        .await
        .unwrap_or(false);
    Some(LogindSetup {
        connection,
        session: session.into(),
        initial_locked,
    })
}

pub async fn watch_logind(
    connection: Connection,
    session: ObjectPath<'static>,
    flag: Arc<FlagLock>,
    core: Arc<PortalCore>,
) -> zbus::Result<()> {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender("org.freedesktop.login1")
        .path(session.clone())
        .build()?;
    let mut stream = MessageStream::for_match_rule(rule, &connection, None).await?;
    while let Some(message) = stream.next().await {
        if message.is_err() {
            break;
        }
        if let Some(locked) = read_locked_hint(&connection, &session).await
            && flag.locked() != locked
        {
            flag.set(locked);
            if locked {
                core.lock_changed();
            }
        }
    }
    Ok(())
}
