use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageData, ClientMessageEvent, ConnectionExt as _, CreateGCAux,
    CreateWindowAux, EventMask, Gcontext, ImageOrder, KeyPressEvent, Keysym, PropMode, WindowClass,
};
use x11rb::rust_connection::RustConnection;

use crate::backend::{ConsentGate, GateResult, RequestView};
use crate::capture::{self, ByteOrder, Masks};
use crate::glyphs::{self, Surface};
use crate::locale::{self, Catalog, Language};
use crate::policy::Outcome;

pub const WIDTH: u32 = 420;
pub const HEIGHT: u32 = 180;

const MARGIN: i32 = 16;
const TITLE_HEIGHT: i32 = 28;
const BUTTON_HEIGHT: i32 = 40;
const COUNTDOWN_AREA: i32 = 24;
const BODY_Y: i32 = 46;
const LINE_ADVANCE: i32 = 20;
const TEXT_SCALE: u32 = 2;
const BODY_MAX_CHARS: usize = 32;

const TICK_ATOM: &str = "SATUK_DIALOG_TICK";

const KEY_TAB: Keysym = 0xff09;
const KEY_RETURN: Keysym = 0xff0d;
const KEY_KP_ENTER: Keysym = 0xff8d;
const KEY_ESCAPE: Keysym = 0xff1b;
const KEY_LEFT: Keysym = 0xff51;
const KEY_UP: Keysym = 0xff52;
const KEY_RIGHT: Keysym = 0xff53;
const KEY_DOWN: Keysym = 0xff54;
const KEY_SPACE: Keysym = 0x0020;

const BACKGROUND: [u8; 3] = [0xf5, 0xf5, 0xf4];
const TITLE_BACKGROUND: [u8; 3] = [0x37, 0x3b, 0x3e];
const TITLE_TEXT: [u8; 3] = [0xff, 0xff, 0xff];
const BODY_TEXT: [u8; 3] = [0x21, 0x23, 0x26];
const MUTED_TEXT: [u8; 3] = [0x5f, 0x63, 0x68];
const BUTTON_FACE: [u8; 3] = [0xff, 0xff, 0xff];
const FOCUSED_FACE: [u8; 3] = [0xdb, 0xe8, 0xfb];
const BORDER: [u8; 3] = [0x9e, 0xa2, 0xa6];
const FOCUS_BORDER: [u8; 3] = [0x1a, 0x63, 0xd6];

fn lock<'a, T>(
    guard: Result<MutexGuard<'a, T>, PoisonError<MutexGuard<'a, T>>>,
) -> MutexGuard<'a, T> {
    guard.unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }

    pub fn center(&self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Decision {
    Allow,
    Deny,
}

impl Decision {
    pub fn index(self) -> usize {
        match self {
            Decision::Allow => 0,
            Decision::Deny => 1,
        }
    }
}

pub fn button_rects() -> [Rect; 2] {
    let width = (WIDTH as i32 - 3 * MARGIN) / 2;
    let y = HEIGHT as i32 - MARGIN - BUTTON_HEIGHT;
    [
        Rect {
            x: MARGIN,
            y,
            width,
            height: BUTTON_HEIGHT,
        },
        Rect {
            x: 2 * MARGIN + width,
            y,
            width,
            height: BUTTON_HEIGHT,
        },
    ]
}

pub fn wrap_text(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let mut rest = word.to_owned();
        loop {
            let rest_len = rest.chars().count();
            if rest_len <= max_chars {
                if current.is_empty() {
                    current = rest;
                } else if current.chars().count() + 1 + rest_len <= max_chars {
                    current.push(' ');
                    current.push_str(&rest);
                } else {
                    lines.push(std::mem::take(&mut current));
                    current = rest;
                }
                break;
            }
            if !current.is_empty() {
                lines.push(std::mem::take(&mut current));
            }
            let head: String = rest.chars().take(max_chars).collect();
            rest = rest.chars().skip(max_chars).collect();
            lines.push(head);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

pub struct DialogModel {
    id: u64,
    lang: Language,
    focus: Decision,
    remaining: u64,
    buttons: [Rect; 2],
}

impl DialogModel {
    pub fn new(id: u64, lang: Language, timeout_secs: u64) -> DialogModel {
        DialogModel {
            id,
            lang,
            focus: Decision::Deny,
            remaining: timeout_secs.max(1),
            buttons: button_rects(),
        }
    }

    pub fn request_label(&self) -> String {
        format!("r{}", self.id)
    }

    pub fn title(&self) -> String {
        Catalog::embedded().text(self.lang, locale::DIALOG_TITLE)
    }

    pub fn body(&self) -> String {
        Catalog::embedded().fill(self.lang, locale::DIALOG_BODY, &self.request_label())
    }

    pub fn body_lines(&self) -> Vec<String> {
        wrap_text(&self.body(), BODY_MAX_CHARS)
    }

    pub fn countdown_text(&self) -> String {
        Catalog::embedded().fill(
            self.lang,
            locale::DIALOG_COUNTDOWN,
            &self.remaining.to_string(),
        )
    }

    pub fn button_label(&self, decision: Decision) -> String {
        let key = match decision {
            Decision::Allow => locale::DIALOG_ALLOW,
            Decision::Deny => locale::DIALOG_DENY,
        };
        Catalog::embedded().text(self.lang, key)
    }

    pub fn buttons(&self) -> &[Rect; 2] {
        &self.buttons
    }

    pub fn focus(&self) -> Decision {
        self.focus
    }

    pub fn move_focus(&mut self, step: i32) {
        if step % 2 != 0 {
            self.focus = match self.focus {
                Decision::Allow => Decision::Deny,
                Decision::Deny => Decision::Allow,
            };
        }
    }

    pub fn activate(&mut self) -> Decision {
        self.focus
    }

    pub fn hit_test(&self, x: i32, y: i32) -> Option<Decision> {
        let mut found = None;
        for decision in [Decision::Allow, Decision::Deny] {
            if self.buttons[decision.index()].contains(x, y) {
                found = Some(decision);
            }
        }
        found
    }

    pub fn tick(&mut self) -> Option<Decision> {
        if self.remaining <= 1 {
            self.remaining = 0;
            Some(Decision::Deny)
        } else {
            self.remaining -= 1;
            None
        }
    }

    pub fn remaining(&self) -> u64 {
        self.remaining
    }
}

pub fn paint(model: &DialogModel, masks: Masks, order: ByteOrder) -> Surface {
    let mut surface = Surface::new(WIDTH, HEIGHT, masks, order);
    surface.fill(BACKGROUND);
    surface.fill_rect(0, 0, WIDTH as i32, TITLE_HEIGHT, TITLE_BACKGROUND);
    let title_y = (TITLE_HEIGHT - (glyphs::GLYPH_HEIGHT as u32 * TEXT_SCALE) as i32) / 2;
    surface.draw_text(MARGIN, title_y, &model.title(), TEXT_SCALE, TITLE_TEXT);
    let mut y = BODY_Y;
    for line in model.body_lines() {
        surface.draw_text(MARGIN, y, &line, TEXT_SCALE, BODY_TEXT);
        y += LINE_ADVANCE;
    }
    let countdown_y = HEIGHT as i32 - MARGIN - BUTTON_HEIGHT - COUNTDOWN_AREA;
    surface.draw_text(
        MARGIN,
        countdown_y,
        &model.countdown_text(),
        TEXT_SCALE,
        MUTED_TEXT,
    );
    for decision in [Decision::Allow, Decision::Deny] {
        paint_button(&mut surface, model, decision);
    }
    surface
}

fn paint_button(surface: &mut Surface, model: &DialogModel, decision: Decision) {
    let rect = model.buttons()[decision.index()];
    let focused = model.focus() == decision;
    let face = if focused { FOCUSED_FACE } else { BUTTON_FACE };
    let border = if focused { FOCUS_BORDER } else { BORDER };
    let thickness = if focused { 3 } else { 1 };
    surface.fill_rect(rect.x, rect.y, rect.width, rect.height, face);
    surface.fill_rect(
        rect.x - thickness,
        rect.y - thickness,
        rect.width + 2 * thickness,
        thickness,
        border,
    );
    surface.fill_rect(
        rect.x - thickness,
        rect.y + rect.height,
        rect.width + 2 * thickness,
        thickness,
        border,
    );
    surface.fill_rect(rect.x - thickness, rect.y, thickness, rect.height, border);
    surface.fill_rect(rect.x + rect.width, rect.y, thickness, rect.height, border);
    let label = model.button_label(decision);
    let label_width = glyphs::text_width(label.chars().count(), TEXT_SCALE) as i32;
    let label_x = rect.x + (rect.width - label_width) / 2;
    let label_y = rect.y + (rect.height - (glyphs::GLYPH_HEIGHT as u32 * TEXT_SCALE) as i32) / 2;
    surface.draw_text(label_x, label_y, &label, TEXT_SCALE, BODY_TEXT);
}

#[derive(Debug)]
enum DialogError {
    X(String),
    MissingScreen,
}

fn x_error(error: impl std::fmt::Display) -> DialogError {
    DialogError::X(error.to_string())
}

impl DialogError {
    fn message(&self) -> String {
        match self {
            DialogError::X(message) => message.clone(),
            DialogError::MissingScreen => "the X server reports no screen".to_owned(),
        }
    }
}

fn blocked_result() -> GateResult {
    GateResult::Refuse {
        outcome: Outcome::Blocked,
        reason_key: locale::DIALOG_UNAVAILABLE,
    }
}

fn timeout_result() -> GateResult {
    GateResult::Refuse {
        outcome: Outcome::Denied,
        reason_key: locale::DIALOG_TIMEOUT,
    }
}

fn decision_result(decision: Decision) -> GateResult {
    match decision {
        Decision::Allow => GateResult::Grant,
        Decision::Deny => GateResult::Refuse {
            outcome: Outcome::Denied,
            reason_key: locale::DENIED,
        },
    }
}

struct Parts {
    gc: Gcontext,
    tick_atom: u32,
    wm_protocols: u32,
    wm_delete_window: u32,
    ticker: Arc<AtomicBool>,
    keysyms: HashMap<u8, Keysym>,
    masks: Masks,
    order: ByteOrder,
    depth: u8,
}

struct DialogWindow {
    conn: RustConnection,
    window: u32,
    gc: Gcontext,
    depth: u8,
    tick_atom: u32,
    wm_protocols: u32,
    wm_delete_window: u32,
    ticker: Arc<AtomicBool>,
    keysyms: HashMap<u8, Keysym>,
    model: DialogModel,
    masks: Masks,
    order: ByteOrder,
}

enum KeyAction {
    Next,
    Prev,
    Activate,
    Deny,
}

fn key_action(keysym: Keysym) -> Option<KeyAction> {
    match keysym {
        KEY_TAB | KEY_RIGHT | KEY_DOWN => Some(KeyAction::Next),
        KEY_LEFT | KEY_UP => Some(KeyAction::Prev),
        KEY_RETURN | KEY_KP_ENTER | KEY_SPACE => Some(KeyAction::Activate),
        KEY_ESCAPE => Some(KeyAction::Deny),
        _ => None,
    }
}

fn byte_order(order: ImageOrder) -> ByteOrder {
    if order == ImageOrder::LSB_FIRST {
        ByteOrder::Little
    } else {
        ByteOrder::Big
    }
}

fn position(total: i32, needed: i32) -> i16 {
    (total.saturating_sub(needed).max(0) / 2).min(i16::MAX as i32) as i16
}

fn intern(conn: &RustConnection, name: &str) -> Result<u32, DialogError> {
    let cookie = conn.intern_atom(false, name.as_bytes()).map_err(x_error)?;
    let reply = cookie.reply().map_err(x_error)?;
    Ok(reply.atom)
}

fn load_keysyms(conn: &RustConnection) -> Result<HashMap<u8, Keysym>, DialogError> {
    let setup = conn.setup();
    let first = setup.min_keycode;
    let count = setup.max_keycode.saturating_sub(first).saturating_add(1);
    let mut map = HashMap::new();
    if count == 0 {
        return Ok(map);
    }
    let cookie = conn.get_keyboard_mapping(first, count).map_err(x_error)?;
    let reply = cookie.reply().map_err(x_error)?;
    let per_code = reply.keysyms.len() / count as usize;
    if per_code == 0 {
        return Ok(map);
    }
    for index in 0..count as usize {
        let keysym = reply.keysyms[index * per_code];
        if keysym != 0 {
            map.entry(first + index as u8).or_insert(keysym);
        }
    }
    Ok(map)
}

fn prepare(
    conn: &RustConnection,
    screen: usize,
    window: u32,
    model: &DialogModel,
) -> Result<Parts, DialogError> {
    let setup = conn.setup();
    let info = setup.roots.get(screen).ok_or(DialogError::MissingScreen)?;
    let mut masks = None;
    for depth_info in &info.allowed_depths {
        if let Some(found) = capture::masks_for_visual(&depth_info.visuals, info.root_visual) {
            masks = Some(found);
        }
    }
    let masks = masks.ok_or(DialogError::MissingScreen)?;
    let order = byte_order(setup.image_byte_order);
    let depth = info.root_depth;
    let x = position(info.width_in_pixels as i32, WIDTH as i32);
    let y = position(info.height_in_pixels as i32, HEIGHT as i32);
    let event_mask = EventMask::BUTTON_PRESS
        | EventMask::KEY_PRESS
        | EventMask::EXPOSURE
        | EventMask::STRUCTURE_NOTIFY;
    let title = model.title();
    conn.create_window(
        depth,
        window,
        info.root,
        x,
        y,
        WIDTH as u16,
        HEIGHT as u16,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new()
            .background_pixel(glyphs::pixel_value(BACKGROUND, &masks))
            .event_mask(event_mask),
    )
    .map_err(x_error)?
    .check()
    .map_err(x_error)?;
    conn.change_property(
        PropMode::REPLACE,
        window,
        AtomEnum::WM_NAME,
        AtomEnum::STRING,
        8,
        title.len() as u32,
        title.as_bytes(),
    )
    .map_err(x_error)?
    .check()
    .map_err(x_error)?;
    let utf8_name = intern(conn, "_NET_WM_NAME")?;
    let utf8_string = intern(conn, "UTF8_STRING")?;
    let _ = conn
        .change_property(
            PropMode::REPLACE,
            window,
            utf8_name,
            utf8_string,
            8,
            title.len() as u32,
            title.as_bytes(),
        )
        .map(|cookie| cookie.check());
    let net_type = intern(conn, "_NET_WM_WINDOW_TYPE")?;
    let type_dialog = intern(conn, "_NET_WM_WINDOW_TYPE_DIALOG")?;
    let _ = conn
        .change_property(
            PropMode::REPLACE,
            window,
            net_type,
            AtomEnum::ATOM,
            32,
            1,
            &type_dialog.to_ne_bytes(),
        )
        .map(|cookie| cookie.check());
    let net_state = intern(conn, "_NET_WM_STATE")?;
    let state_above = intern(conn, "_NET_WM_STATE_ABOVE")?;
    let _ = conn
        .change_property(
            PropMode::REPLACE,
            window,
            net_state,
            AtomEnum::ATOM,
            32,
            1,
            &state_above.to_ne_bytes(),
        )
        .map(|cookie| cookie.check());
    let wm_protocols = intern(conn, "WM_PROTOCOLS")?;
    let wm_delete_window = intern(conn, "WM_DELETE_WINDOW")?;
    let _ = conn
        .change_property(
            PropMode::REPLACE,
            window,
            wm_protocols,
            AtomEnum::ATOM,
            32,
            1,
            &wm_delete_window.to_ne_bytes(),
        )
        .map(|cookie| cookie.check());
    let gc = conn.generate_id().map_err(x_error)?;
    conn.create_gc(gc, window, &CreateGCAux::new())
        .map_err(x_error)?
        .check()
        .map_err(x_error)?;
    let tick_atom = intern(conn, TICK_ATOM)?;
    let keysyms = load_keysyms(conn)?;
    let surface = paint(model, masks, order);
    glyphs::put_surface(conn, gc, window, depth, &surface).map_err(DialogError::X)?;
    conn.map_window(window)
        .map_err(x_error)?
        .check()
        .map_err(x_error)?;
    conn.flush().map_err(x_error)?;
    Ok(Parts {
        gc,
        tick_atom,
        wm_protocols,
        wm_delete_window,
        ticker: Arc::new(AtomicBool::new(false)),
        keysyms,
        masks,
        order,
        depth,
    })
}

impl DialogWindow {
    fn open(
        display: Option<&str>,
        id: u64,
        lang: Language,
        timeout_secs: u64,
    ) -> Result<DialogWindow, DialogError> {
        let (conn, screen) = RustConnection::connect(display).map_err(x_error)?;
        let model = DialogModel::new(id, lang, timeout_secs);
        let window = conn.generate_id().map_err(x_error)?;
        let parts = match prepare(&conn, screen, window, &model) {
            Ok(parts) => parts,
            Err(error) => {
                let _ = conn.destroy_window(window);
                let _ = conn.flush();
                return Err(error);
            }
        };
        let ticker_display = display.map(str::to_owned);
        let ticker_window = window;
        let ticker_atom = parts.tick_atom;
        let ticker_stop = parts.ticker.clone();
        std::thread::spawn(move || {
            ticker_loop(
                ticker_display.as_deref(),
                ticker_window,
                ticker_atom,
                ticker_stop,
            );
        });
        Ok(DialogWindow {
            conn,
            window,
            gc: parts.gc,
            depth: parts.depth,
            tick_atom: parts.tick_atom,
            wm_protocols: parts.wm_protocols,
            wm_delete_window: parts.wm_delete_window,
            ticker: parts.ticker,
            keysyms: parts.keysyms,
            model,
            masks: parts.masks,
            order: parts.order,
        })
    }

    fn run(&mut self, session: &Session) -> GateResult {
        let mut next_tick = Instant::now() + Duration::from_secs(1);
        let outcome = loop {
            let _ = self.conn.flush();
            let event = match self.conn.wait_for_event() {
                Ok(event) => event,
                Err(_) => break blocked_result(),
            };
            if let Some(result) = self.handle(event) {
                break result;
            }
            if session.cancel_requested() {
                break GateResult::Cancelled;
            }
            if Instant::now() >= next_tick {
                next_tick = Instant::now() + Duration::from_secs(1);
                if let Some(Decision::Deny) = self.model.tick() {
                    break timeout_result();
                }
                if self.repaint().is_err() {
                    break blocked_result();
                }
            }
        };
        self.close();
        outcome
    }

    fn handle(&mut self, event: Event) -> Option<GateResult> {
        match event {
            Event::ButtonPress(press) if press.event == self.window => self
                .model
                .hit_test(i32::from(press.event_x), i32::from(press.event_y))
                .map(decision_result),
            Event::KeyPress(press) => self.handle_key(press),
            Event::ClientMessage(message)
                if message.type_ == self.wm_protocols
                    && message.data.as_data32()[0] == self.wm_delete_window =>
            {
                Some(decision_result(Decision::Deny))
            }
            Event::ClientMessage(message) if message.type_ == self.tick_atom => None,
            Event::ClientMessage(_) => None,
            Event::DestroyNotify(notify) if notify.window == self.window => {
                Some(decision_result(Decision::Deny))
            }
            Event::Expose(expose) if expose.window == self.window => {
                if self.repaint().is_err() {
                    return Some(blocked_result());
                }
                None
            }
            _ => None,
        }
    }

    fn handle_key(&mut self, press: KeyPressEvent) -> Option<GateResult> {
        let keysym = self.keysyms.get(&press.detail).copied()?;
        match key_action(keysym)? {
            KeyAction::Next => self.refocus(1),
            KeyAction::Prev => self.refocus(-1),
            KeyAction::Activate => Some(decision_result(self.model.activate())),
            KeyAction::Deny => Some(decision_result(Decision::Deny)),
        }
    }

    fn refocus(&mut self, step: i32) -> Option<GateResult> {
        self.model.move_focus(step);
        if self.repaint().is_err() {
            return Some(blocked_result());
        }
        None
    }

    fn repaint(&mut self) -> Result<(), DialogError> {
        let surface = paint(&self.model, self.masks, self.order);
        glyphs::put_surface(&self.conn, self.gc, self.window, self.depth, &surface)
            .map_err(DialogError::X)
    }

    fn close(&mut self) {
        self.ticker.store(true, Ordering::SeqCst);
        let _ = self.conn.destroy_window(self.window);
        let _ = self.conn.flush();
    }
}

fn ticker_loop(display: Option<&str>, window: u32, atom: u32, stop: Arc<AtomicBool>) {
    let (conn, _) = match RustConnection::connect(display) {
        Ok(pair) => pair,
        Err(_) => return,
    };
    let data = ClientMessageData::from([0u32; 5]);
    while !stop.load(Ordering::SeqCst) {
        let event = ClientMessageEvent::new(32, window, atom, data);
        if conn
            .send_event(false, window, EventMask::NO_EVENT, event)
            .is_err()
        {
            break;
        }
        if conn.flush().is_err() {
            break;
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn start_and_run(
    display: Option<&str>,
    id: u64,
    lang: Language,
    timeout_secs: u64,
    session: &Session,
) -> GateResult {
    match DialogWindow::open(display, id, lang, timeout_secs) {
        Ok(mut window) => window.run(session),
        Err(error) => {
            eprintln!("satuk-portal: {}", error.message());
            blocked_result()
        }
    }
}

struct Session {
    inner: Mutex<SessionInner>,
    cancelled: AtomicBool,
}

struct SessionInner {
    decision: Option<GateResult>,
    waker: Option<Waker>,
}

impl Session {
    fn new() -> Session {
        Session {
            inner: Mutex::new(SessionInner {
                decision: None,
                waker: None,
            }),
            cancelled: AtomicBool::new(false),
        }
    }

    fn resolve(&self, result: GateResult) {
        let mut guard = lock(self.inner.lock());
        if guard.decision.is_none() {
            guard.decision = Some(result);
            if let Some(waker) = guard.waker.take() {
                waker.wake();
            }
        }
    }

    fn request_cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    fn cancel_requested(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn poll_decision(&self, cx: &mut Context<'_>) -> Poll<GateResult> {
        let mut guard = lock(self.inner.lock());
        match guard.decision.take() {
            Some(result) => Poll::Ready(result),
            None => {
                guard.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

pub struct Gate {
    display: Option<String>,
    timeout_secs: u64,
    lang: Language,
    sessions: Arc<Mutex<HashMap<u64, Arc<Session>>>>,
}

impl Gate {
    pub fn new(display: Option<String>, timeout_secs: u64, lang: Language) -> Gate {
        Gate {
            display,
            timeout_secs,
            lang,
            sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl ConsentGate for Gate {
    fn decide(&self, view: RequestView) -> Pin<Box<dyn Future<Output = GateResult> + Send + '_>> {
        let session = Arc::new(Session::new());
        lock(self.sessions.lock()).insert(view.id, session.clone());
        let display = self.display.clone();
        let timeout_secs = self.timeout_secs;
        let lang = self.lang;
        let worker = session.clone();
        std::thread::spawn(move || {
            let result = start_and_run(display.as_deref(), view.id, lang, timeout_secs, &worker);
            worker.resolve(result);
        });
        let sessions = self.sessions.clone();
        let pending = session;
        Box::pin(async move {
            let result = std::future::poll_fn(|cx| pending.poll_decision(cx)).await;
            lock(sessions.lock()).remove(&view.id);
            result
        })
    }

    fn abort(&self, id: u64) {
        let session = lock(self.sessions.lock()).get(&id).cloned();
        if let Some(session) = session {
            session.request_cancel();
            session.resolve(GateResult::Cancelled);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIMEOUT: u64 = 30;

    #[test]
    fn geometry_places_two_side_by_side_buttons_inside_the_surface() {
        let buttons = button_rects();
        assert_eq!(buttons.len(), 2);
        assert!(buttons[1].x > buttons[0].x);
        for rect in &buttons {
            assert!(rect.x >= 0, "{rect:?}");
            assert!(rect.y >= 0, "{rect:?}");
            assert!(rect.x + rect.width <= WIDTH as i32, "{rect:?}");
            assert!(rect.y + rect.height <= HEIGHT as i32, "{rect:?}");
            assert_eq!(rect.height, 40);
        }
        let gap = buttons[1].x - (buttons[0].x + buttons[0].width);
        assert!(gap > 0);
    }

    #[test]
    fn hit_test_resolves_the_button_under_a_point() {
        let model = DialogModel::new(3, Language::English, TIMEOUT);
        let allow = model.buttons()[Decision::Allow.index()].center();
        let deny = model.buttons()[Decision::Deny.index()].center();
        assert_eq!(model.hit_test(allow.0, allow.1), Some(Decision::Allow));
        assert_eq!(model.hit_test(deny.0, deny.1), Some(Decision::Deny));
        assert_eq!(
            model.hit_test(model.buttons()[0].x, model.buttons()[0].y),
            Some(Decision::Allow)
        );
    }

    #[test]
    fn hit_test_ignores_points_outside_the_buttons() {
        let model = DialogModel::new(3, Language::English, TIMEOUT);
        assert_eq!(model.hit_test(0, 0), None);
        assert_eq!(model.hit_test(WIDTH as i32, HEIGHT as i32), None);
        let middle_x = (model.buttons()[0].x + model.buttons()[0].width + model.buttons()[1].x) / 2;
        assert_eq!(model.hit_test(middle_x, model.buttons()[0].y), None);
        assert_eq!(model.hit_test(middle_x, 0), None);
    }

    #[test]
    fn focus_starts_on_deny_and_cycles_with_the_keyboard() {
        let mut model = DialogModel::new(3, Language::English, TIMEOUT);
        assert_eq!(model.focus(), Decision::Deny);
        model.move_focus(1);
        assert_eq!(model.focus(), Decision::Allow);
        model.move_focus(1);
        assert_eq!(model.focus(), Decision::Deny);
        model.move_focus(-1);
        assert_eq!(model.focus(), Decision::Allow);
        model.move_focus(-3);
        assert_eq!(model.focus(), Decision::Deny);
        model.move_focus(2);
        assert_eq!(model.focus(), Decision::Deny);
    }

    #[test]
    fn activating_the_focused_button_matches_the_focus() {
        let mut model = DialogModel::new(3, Language::English, TIMEOUT);
        assert_eq!(model.activate(), Decision::Deny);
        model.move_focus(1);
        assert_eq!(model.activate(), Decision::Allow);
    }

    #[test]
    fn countdown_expiry_denies_after_the_full_timeout() {
        let mut model = DialogModel::new(3, Language::English, TIMEOUT);
        assert_eq!(model.remaining(), TIMEOUT);
        for expected in (1..TIMEOUT).rev() {
            assert_eq!(model.tick(), None, "tick for {expected}");
            assert_eq!(model.remaining(), expected);
        }
        assert_eq!(model.tick(), Some(Decision::Deny));
        assert_eq!(model.remaining(), 0);
    }

    #[test]
    fn a_one_second_timeout_denies_on_the_first_tick() {
        let mut model = DialogModel::new(3, Language::English, 1);
        assert_eq!(model.remaining(), 1);
        assert_eq!(model.tick(), Some(Decision::Deny));
    }

    #[test]
    fn the_request_is_shown_redacted() {
        let model = DialogModel::new(7, Language::English, TIMEOUT);
        assert_eq!(model.request_label(), "r7");
        assert!(model.body().contains("r7"), "{}", model.body());
        assert!(!model.body().contains(':'), "{}", model.body());
    }

    #[test]
    fn strings_are_localized() {
        let english = DialogModel::new(3, Language::English, TIMEOUT);
        assert_eq!(english.title(), "Screen capture permission");
        assert_eq!(english.button_label(Decision::Allow), "Allow");
        assert_eq!(english.button_label(Decision::Deny), "Deny");
        let turkish = DialogModel::new(3, Language::Turkish, TIMEOUT);
        assert_eq!(turkish.title(), "Ekran görüntüsü izni");
        assert_eq!(turkish.button_label(Decision::Allow), "İzin ver");
        assert_eq!(turkish.button_label(Decision::Deny), "Reddet");
    }

    #[test]
    fn body_lines_wrap_within_the_dialog_width() {
        let model = DialogModel::new(1234, Language::English, TIMEOUT);
        let lines = model.body_lines();
        assert!(lines.len() >= 2, "{lines:?}");
        for line in &lines {
            assert!(line.chars().count() <= BODY_MAX_CHARS, "{line}");
        }
        assert_eq!(lines.join(" "), model.body());
    }

    #[test]
    fn wrap_text_splits_words_overlong_lines() {
        assert_eq!(wrap_text("a b c", 10), vec!["a b c".to_owned()]);
        assert_eq!(
            wrap_text("aaaaa bb ccccccccccc", 5),
            vec![
                "aaaaa".to_owned(),
                "bb".to_owned(),
                "ccccc".to_owned(),
                "ccccc".to_owned(),
                "c".to_owned()
            ]
        );
        assert!(wrap_text("", 5).is_empty());
    }

    #[test]
    fn countdown_text_shows_the_remaining_seconds() {
        let mut model = DialogModel::new(3, Language::English, TIMEOUT);
        assert!(
            model.countdown_text().contains("30"),
            "{}",
            model.countdown_text()
        );
        model.tick();
        assert!(
            model.countdown_text().contains("29"),
            "{}",
            model.countdown_text()
        );
        let turkish = DialogModel::new(3, Language::Turkish, 5);
        assert!(
            turkish.countdown_text().contains("5"),
            "{}",
            turkish.countdown_text()
        );
    }

    #[test]
    fn paint_renders_the_focused_state_without_a_display() {
        let masks = Masks {
            red: 0xff0000,
            green: 0xff00,
            blue: 0xff,
        };
        let mut model = DialogModel::new(3, Language::English, TIMEOUT);
        let surface = paint(&model, masks, ByteOrder::Little);
        assert_eq!(surface.width(), WIDTH);
        assert_eq!(surface.height(), HEIGHT);
        let allow = inside(model.buttons()[Decision::Allow.index()]);
        let deny = inside(model.buttons()[Decision::Deny.index()]);
        assert_eq!(pixel(&surface, allow), BUTTON_FACE);
        assert_eq!(pixel(&surface, deny), FOCUSED_FACE);
        assert_eq!(pixel(&surface, (10, TITLE_HEIGHT / 2)), TITLE_BACKGROUND);
        model.move_focus(1);
        let focused = paint(&model, masks, ByteOrder::Little);
        assert_eq!(pixel(&focused, allow), FOCUSED_FACE);
        assert_eq!(pixel(&focused, deny), BUTTON_FACE);
    }

    #[test]
    fn paint_renders_the_countdown_text() {
        let masks = Masks {
            red: 0xff0000,
            green: 0xff00,
            blue: 0xff,
        };
        let model = DialogModel::new(3, Language::English, TIMEOUT);
        let surface = paint(&model, masks, ByteOrder::Little);
        let countdown_y = HEIGHT as i32 - MARGIN - BUTTON_HEIGHT - COUNTDOWN_AREA;
        let mut found = false;
        for x in 0..WIDTH as i32 {
            for y in countdown_y..countdown_y + 14 {
                if pixel(&surface, (x, y)) == MUTED_TEXT {
                    found = true;
                }
            }
        }
        assert!(found, "the countdown text is missing from the surface");
    }

    fn pixel(surface: &Surface, point: (i32, i32)) -> [u8; 3] {
        let offset = (point.1 as usize * surface.width() as usize + point.0 as usize) * 4;
        let data = surface.data();
        [data[offset + 2], data[offset + 1], data[offset]]
    }

    fn inside(rect: Rect) -> (i32, i32) {
        (rect.x + 10, rect.y + 10)
    }
}
