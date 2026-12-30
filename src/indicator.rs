use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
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
use crate::glyphs::{self, Surface};
use crate::locale::{self, Catalog, Language};

pub const WIDTH: u32 = 220;
pub const HEIGHT: u32 = 40;

const PACE: Duration = Duration::from_millis(60);
const BOTTOM_GAP: i32 = 24;
const TEXT_SCALE: u32 = 2;
const BACKGROUND: [u8; 3] = [0x37, 0x3b, 0x3e];
const BORDER: [u8; 3] = [0x5f, 0x63, 0x68];
const TEXT: [u8; 3] = [0xff, 0xff, 0xff];

fn lock<'a, T>(
    guard: Result<MutexGuard<'a, T>, PoisonError<MutexGuard<'a, T>>>,
) -> MutexGuard<'a, T> {
    guard.unwrap_or_else(|poisoned| poisoned.into_inner())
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

    pub fn visible_for(state: State) -> bool {
        matches!(state, State::Granted | State::Capturing)
    }
}

pub trait StatusIndicator: Send + Sync {
    fn show(&self);
    fn hide(&self);
}

pub struct NoopIndicator;

impl StatusIndicator for NoopIndicator {
    fn show(&self) {}

    fn hide(&self) {}
}

pub fn attach(display: Option<String>, lang: Language) -> Arc<dyn StatusIndicator> {
    Arc::new(LiveIndicator {
        display,
        model: Model::new(lang),
        active: Mutex::new(None),
    })
}

struct ActiveWindow {
    stop: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for ActiveWindow {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let worker = lock(self.worker.lock()).take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

struct LiveIndicator {
    display: Option<String>,
    model: Model,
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
        let text = self.model.text();
        let worker_stop = stop.clone();
        let handle = std::thread::spawn(move || {
            window_loop(display.as_deref(), text, worker_stop);
        });
        guard.replace(Arc::new(ActiveWindow {
            stop,
            worker: Mutex::new(Some(handle)),
        }));
    }

    fn hide(&self) {
        drop(lock(self.active.lock()).take());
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

fn paint(text: &str, masks: Masks, order: ByteOrder) -> Surface {
    let mut surface = Surface::new(WIDTH, HEIGHT, masks, order);
    surface.fill(BACKGROUND);
    surface.fill_rect(0, 0, WIDTH as i32, 2, BORDER);
    surface.fill_rect(0, HEIGHT as i32 - 2, WIDTH as i32, 2, BORDER);
    let label_width = glyphs::text_width(text.chars().count(), TEXT_SCALE) as i32;
    let label_x = (WIDTH as i32 - label_width) / 2;
    let label_y = (HEIGHT as i32 - (glyphs::GLYPH_HEIGHT as u32 * TEXT_SCALE) as i32) / 2;
    surface.draw_text(label_x, label_y, text, TEXT_SCALE, TEXT);
    surface
}

fn window_loop(display: Option<&str>, text: String, stop: Arc<AtomicBool>) {
    let (conn, screen) = match RustConnection::connect(display) {
        Ok(pair) => pair,
        Err(_) => return,
    };
    if let Err(error) = run_window(&conn, screen, &text, &stop) {
        eprintln!("satuk-portal: {}", error.message());
    }
}

fn run_window(
    conn: &RustConnection,
    screen: usize,
    text: &str,
    stop: &AtomicBool,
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
    let outcome = open_window(conn, info, window, text, masks, order, depth, stop);
    let _ = conn.destroy_window(window);
    let _ = conn.flush();
    outcome
}

#[allow(clippy::too_many_arguments)]
fn open_window(
    conn: &RustConnection,
    info: &Screen,
    window: u32,
    text: &str,
    masks: Masks,
    order: ByteOrder,
    depth: u8,
    stop: &AtomicBool,
) -> Result<(), WindowError> {
    let gc = conn.generate_id().map_err(x_error)?;
    let x = position(info.width_in_pixels as i32, WIDTH as i32);
    let y = (info.height_in_pixels as i32 - HEIGHT as i32 - BOTTOM_GAP).max(0) as i16;
    let event_mask = EventMask::EXPOSURE | EventMask::STRUCTURE_NOTIFY;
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
    let surface = paint(text, masks, order);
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
    fn paint_fits_the_fixed_size() {
        let masks = Masks {
            red: 0xff0000,
            green: 0xff00,
            blue: 0xff,
        };
        let surface = paint("Screen being captured", masks, ByteOrder::Little);
        assert_eq!(surface.width(), WIDTH);
        assert_eq!(surface.height(), HEIGHT);
        let data = surface.data();
        assert!(
            data.as_chunks::<4>().0.iter().any(|pixel| pixel[0] == 0xff),
            "white text pixels are missing"
        );
        assert!(
            data.as_chunks::<4>().0.iter().any(|pixel| pixel[2] == 0x37),
            "background pixels are missing"
        );
    }
}
