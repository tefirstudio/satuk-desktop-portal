use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{JoinHandle, ThreadId};
use std::time::Duration;

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateGCAux, CreateWindowAux, EventMask, ImageOrder, PropMode,
    Screen, WindowClass,
};
use x11rb::rust_connection::RustConnection;

use crate::capture::{self, ByteOrder, Masks};
use crate::consent::State;
use crate::dialog::Rect;
use crate::glyphs::{self, Surface};
use crate::keys;
use crate::locale::{self, Catalog, Language};

pub const WIDTH: u32 = 260;
pub const HEIGHT: u32 = 120;

const MARGIN: i32 = 16;
const BUTTON_HEIGHT: i32 = 40;
const TEXT_Y: i32 = 18;
const TEXT_SCALE: u32 = 2;
const PACE: Duration = Duration::from_millis(60);
const BOTTOM_GAP: i32 = 24;
const BACKGROUND: [u8; 3] = [0x37, 0x3b, 0x3e];
const BORDER: [u8; 3] = [0x5f, 0x63, 0x68];
const TEXT: [u8; 3] = [0xff, 0xff, 0xff];
const STOP_FACE: [u8; 3] = [0xff, 0xff, 0xff];
const STOP_BORDER: [u8; 3] = [0x9e, 0xa2, 0xa6];
const STOP_TEXT: [u8; 3] = [0x21, 0x23, 0x26];

fn lock<'a, T>(
    guard: Result<MutexGuard<'a, T>, PoisonError<MutexGuard<'a, T>>>,
) -> MutexGuard<'a, T> {
    guard.unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub trait StopSink: Send + Sync {
    fn stop_requested(&self);
}

pub struct Model {
    lang: Language,
}

impl Model {
    pub fn new(lang: Language) -> Model {
        Model { lang }
    }

    pub fn text(&self) -> String {
        Catalog::embedded().text(self.lang, locale::INDICATOR_TEXT)
    }

    pub fn stop_label(&self) -> String {
        Catalog::embedded().text(self.lang, locale::INDICATOR_STOP)
    }

    pub fn visible_for(state: State) -> bool {
        matches!(state, State::Granted | State::Capturing)
    }

    pub fn stop_active_for(state: State) -> bool {
        matches!(state, State::Capturing)
    }

    pub fn stop_rect(&self) -> Rect {
        Rect {
            x: MARGIN,
            y: HEIGHT as i32 - MARGIN - BUTTON_HEIGHT,
            width: WIDTH as i32 - 2 * MARGIN,
            height: BUTTON_HEIGHT,
        }
    }

    pub fn hit_test(&self, x: i32, y: i32) -> bool {
        self.stop_rect().contains(x, y)
    }

    pub fn handles_key(&self, keysym: u32) -> bool {
        matches!(keysym, keys::RETURN | keys::KP_ENTER | keys::SPACE)
    }
}

pub trait StatusIndicator: Send + Sync {
    fn show(&self);
    fn hide(&self);
    fn set_stop_enabled(&self, enabled: bool);
}

pub struct NoopIndicator;

impl StatusIndicator for NoopIndicator {
    fn show(&self) {}

    fn hide(&self) {}

    fn set_stop_enabled(&self, _enabled: bool) {}
}

pub fn attach(
    display: Option<String>,
    lang: Language,
    sink: Arc<dyn StopSink>,
) -> Arc<dyn StatusIndicator> {
    Arc::new(LiveIndicator {
        display,
        lang,
        enabled: Arc::new(AtomicBool::new(false)),
        sink,
        active: Mutex::new(None),
    })
}

struct ActiveWindow {
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
    worker_id: ThreadId,
}

impl Drop for ActiveWindow {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if std::thread::current().id() != self.worker_id {
            let worker = lock(self.worker.lock()).take();
            if let Some(worker) = worker {
                let _ = worker.join();
            }
        }
    }
}

struct LiveIndicator {
    display: Option<String>,
    lang: Language,
    enabled: Arc<AtomicBool>,
    sink: Arc<dyn StopSink>,
    active: Mutex<Option<Arc<ActiveWindow>>>,
}

impl StatusIndicator for LiveIndicator {
    fn show(&self) {
        let mut guard = lock(self.active.lock());
        if guard.is_some() {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let display = self.display.clone();
        let lang = self.lang;
        let enabled = self.enabled.clone();
        let sink = self.sink.clone();
        let worker_stop = stop.clone();
        let handle = std::thread::spawn(move || {
            window_loop(display.as_deref(), lang, worker_stop, enabled, sink);
        });
        let worker_id = handle.thread().id();
        guard.replace(Arc::new(ActiveWindow {
            stop,
            worker: Mutex::new(Some(handle)),
            worker_id,
        }));
    }

    fn hide(&self) {
        drop(lock(self.active.lock()).take());
    }

    fn set_stop_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }
}

#[derive(Debug)]
enum WindowError {
    X(String),
    MissingScreen,
}

fn x_error(error: impl std::fmt::Display) -> WindowError {
    WindowError::X(error.to_string())
}

impl WindowError {
    fn message(&self) -> String {
        match self {
            WindowError::X(message) => message.clone(),
            WindowError::MissingScreen => "the X server reports no screen".to_owned(),
        }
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

fn intern(conn: &RustConnection, name: &str) -> Result<u32, WindowError> {
    let cookie = conn.intern_atom(false, name.as_bytes()).map_err(x_error)?;
    let reply = cookie.reply().map_err(x_error)?;
    Ok(reply.atom)
}

fn paint(model: &Model, masks: Masks, order: ByteOrder) -> Surface {
    let mut surface = Surface::new(WIDTH, HEIGHT, masks, order);
    surface.fill(BACKGROUND);
    surface.fill_rect(0, 0, WIDTH as i32, 2, BORDER);
    surface.fill_rect(0, HEIGHT as i32 - 2, WIDTH as i32, 2, BORDER);
    let text = model.text();
    let label_width = glyphs::text_width(text.chars().count(), TEXT_SCALE) as i32;
    let label_x = (WIDTH as i32 - label_width) / 2;
    surface.draw_text(label_x, TEXT_Y, &text, TEXT_SCALE, TEXT);
    paint_stop(&mut surface, model);
    surface
}

fn paint_stop(surface: &mut Surface, model: &Model) {
    let rect = model.stop_rect();
    surface.fill_rect(rect.x, rect.y, rect.width, rect.height, STOP_FACE);
    surface.fill_rect(rect.x - 1, rect.y - 1, rect.width + 2, 1, STOP_BORDER);
    surface.fill_rect(
        rect.x - 1,
        rect.y + rect.height,
        rect.width + 2,
        1,
        STOP_BORDER,
    );
    surface.fill_rect(rect.x - 1, rect.y, 1, rect.height, STOP_BORDER);
    surface.fill_rect(rect.x + rect.width, rect.y, 1, rect.height, STOP_BORDER);
    let label = model.stop_label();
    let label_width = glyphs::text_width(label.chars().count(), TEXT_SCALE) as i32;
    let label_x = rect.x + (rect.width - label_width) / 2;
    let label_y = rect.y + (rect.height - (glyphs::GLYPH_HEIGHT as u32 * TEXT_SCALE) as i32) / 2;
    surface.draw_text(label_x, label_y, &label, TEXT_SCALE, STOP_TEXT);
}

fn window_loop(
    display: Option<&str>,
    lang: Language,
    stop: Arc<AtomicBool>,
    enabled: Arc<AtomicBool>,
    sink: Arc<dyn StopSink>,
) {
    let (conn, screen) = match RustConnection::connect(display) {
        Ok(pair) => pair,
        Err(_) => return,
    };
    let model = Model::new(lang);
    if let Err(error) = run_window(&conn, screen, &model, &stop, &enabled, sink.as_ref()) {
        eprintln!("satuk-portal: {}", error.message());
    }
}

fn run_window(
    conn: &RustConnection,
    screen: usize,
    model: &Model,
    stop: &AtomicBool,
    enabled: &AtomicBool,
    sink: &dyn StopSink,
) -> Result<(), WindowError> {
    let setup = conn.setup();
    let info = setup.roots.get(screen).ok_or(WindowError::MissingScreen)?;
    let mut masks = None;
    for depth_info in &info.allowed_depths {
        if let Some(found) = capture::masks_for_visual(&depth_info.visuals, info.root_visual) {
            masks = Some(found);
        }
    }
    let masks = masks.ok_or(WindowError::MissingScreen)?;
    let order = byte_order(setup.image_byte_order);
    let depth = info.root_depth;
    let window = conn.generate_id().map_err(x_error)?;
    let outcome = open_window(
        conn, info, window, model, masks, order, depth, stop, enabled, sink,
    );
    let _ = conn.destroy_window(window);
    let _ = conn.flush();
    outcome
}

#[allow(clippy::too_many_arguments)]
fn open_window(
    conn: &RustConnection,
    info: &Screen,
    window: u32,
    model: &Model,
    masks: Masks,
    order: ByteOrder,
    depth: u8,
    stop: &AtomicBool,
    enabled: &AtomicBool,
    sink: &dyn StopSink,
) -> Result<(), WindowError> {
    let gc = conn.generate_id().map_err(x_error)?;
    let x = position(info.width_in_pixels as i32, WIDTH as i32);
    let y = (info.height_in_pixels as i32 - HEIGHT as i32 - BOTTOM_GAP).max(0) as i16;
    let text = model.text();
    let event_mask = EventMask::BUTTON_PRESS
        | EventMask::KEY_PRESS
        | EventMask::EXPOSURE
        | EventMask::STRUCTURE_NOTIFY;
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
            .event_mask(event_mask)
            .override_redirect(1),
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
        text.len() as u32,
        text.as_bytes(),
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
            text.len() as u32,
            text.as_bytes(),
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
    conn.create_gc(gc, window, &CreateGCAux::new())
        .map_err(x_error)?
        .check()
        .map_err(x_error)?;
    let keymap = keys::load(conn).map_err(WindowError::X)?;
    let surface = paint(model, masks, order);
    glyphs::put_surface(conn, gc, window, depth, &surface).map_err(WindowError::X)?;
    conn.map_window(window)
        .map_err(x_error)?
        .check()
        .map_err(x_error)?;
    conn.flush().map_err(x_error)?;
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        match conn.poll_for_event() {
            Ok(Some(Event::Expose(expose))) if expose.window == window && expose.count == 0 => {
                glyphs::put_surface(conn, gc, window, depth, &surface).map_err(WindowError::X)?;
            }
            Ok(Some(Event::ButtonPress(press))) if press.event == window => {
                if enabled.load(Ordering::SeqCst)
                    && model.hit_test(i32::from(press.event_x), i32::from(press.event_y))
                {
                    sink.stop_requested();
                }
            }
            Ok(Some(Event::KeyPress(press))) if press.event == window => {
                if let Some(keysym) = keymap.get(&press.detail)
                    && enabled.load(Ordering::SeqCst)
                    && model.handles_key(*keysym)
                {
                    sink.stop_requested();
                }
            }
            Ok(Some(Event::DestroyNotify(notify))) if notify.window == window => {
                return Ok(());
            }
            Ok(Some(_)) => {}
            Ok(None) => {}
            Err(_) => return Ok(()),
        }
        std::thread::sleep(PACE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_matches_the_catalog() {
        assert_eq!(
            Model::new(Language::English).text(),
            "Screen being captured"
        );
        assert_eq!(
            Model::new(Language::Turkish).text(),
            "Ekran görüntüsü alınıyor"
        );
    }

    #[test]
    fn the_stop_label_is_localized() {
        assert_eq!(Model::new(Language::English).stop_label(), "Stop");
        assert_eq!(Model::new(Language::Turkish).stop_label(), "Durdur");
    }

    #[test]
    fn visibility_follows_the_lifecycle_state() {
        for state in [State::Granted, State::Capturing] {
            assert!(
                Model::visible_for(state),
                "{state:?} must show the indicator"
            );
        }
        for state in [
            State::Requested,
            State::Prompting,
            State::Delivered,
            State::Denied,
            State::Cancelled,
            State::Revoked,
        ] {
            assert!(
                !Model::visible_for(state),
                "{state:?} must hide the indicator"
            );
        }
    }

    #[test]
    fn the_stop_control_is_active_only_while_capturing() {
        assert!(Model::stop_active_for(State::Capturing));
        for state in [
            State::Requested,
            State::Prompting,
            State::Granted,
            State::Delivered,
            State::Denied,
            State::Cancelled,
            State::Revoked,
        ] {
            assert!(
                !Model::stop_active_for(state),
                "{state:?} must disable the stop control"
            );
        }
    }

    #[test]
    fn the_stop_region_is_inside_the_window() {
        let model = Model::new(Language::English);
        let rect = model.stop_rect();
        assert!(rect.x >= 0, "{rect:?}");
        assert!(rect.y >= 0, "{rect:?}");
        assert!(rect.x + rect.width <= WIDTH as i32, "{rect:?}");
        assert!(rect.y + rect.height <= HEIGHT as i32, "{rect:?}");
        assert_eq!(rect.height, 40);
        assert!(
            rect.y > TEXT_Y + 14,
            "the label and the button must not overlap"
        );
    }

    #[test]
    fn hit_test_accepts_only_the_stop_region() {
        let model = Model::new(Language::English);
        let rect = model.stop_rect();
        let center = rect.center();
        assert!(model.hit_test(center.0, center.1));
        assert!(model.hit_test(rect.x, rect.y));
        assert!(!model.hit_test(rect.x - 1, rect.y));
        assert!(!model.hit_test(0, 0));
        assert!(!model.hit_test(WIDTH as i32, HEIGHT as i32));
        let text_y = TEXT_Y + 4;
        assert!(!model.hit_test(WIDTH as i32 / 2, text_y));
    }

    #[test]
    fn return_and_space_activate_the_stop_control() {
        let model = Model::new(Language::English);
        assert!(model.handles_key(keys::RETURN));
        assert!(model.handles_key(keys::KP_ENTER));
        assert!(model.handles_key(keys::SPACE));
        assert!(!model.handles_key(keys::TAB));
        assert!(!model.handles_key(keys::ESCAPE));
        assert!(!model.handles_key(keys::LEFT));
        assert!(!model.handles_key(b'a' as u32));
    }

    #[test]
    fn paint_renders_the_stop_button_without_a_display() {
        let masks = Masks {
            red: 0xff0000,
            green: 0xff00,
            blue: 0xff,
        };
        let model = Model::new(Language::English);
        let surface = paint(&model, masks, ByteOrder::Little);
        assert_eq!(surface.width(), WIDTH);
        assert_eq!(surface.height(), HEIGHT);
        let rect = model.stop_rect();
        let face = (rect.x + 10, rect.y + 10);
        let border = (rect.x - 1, rect.y + 10);
        assert_eq!(pixel(&surface, face), STOP_FACE);
        assert_eq!(pixel(&surface, border), STOP_BORDER);
        let mut label_found = false;
        for x in rect.x..rect.x + rect.width {
            for y in rect.y..rect.y + rect.height {
                if pixel(&surface, (x, y)) == STOP_TEXT {
                    label_found = true;
                }
            }
        }
        assert!(label_found, "the stop label is missing from the surface");
        let mut caption_found = false;
        for x in 0..WIDTH as i32 {
            for y in TEXT_Y..TEXT_Y + 14 {
                if pixel(&surface, (x, y)) == TEXT {
                    caption_found = true;
                }
            }
        }
        assert!(caption_found, "the indicator caption is missing");
    }

    fn pixel(surface: &Surface, point: (i32, i32)) -> [u8; 3] {
        let offset = (point.1 as usize * surface.width() as usize + point.0 as usize) * 4;
        let data = surface.data();
        [data[offset + 2], data[offset + 1], data[offset]]
    }
}
