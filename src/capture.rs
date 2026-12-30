use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{ConnectionExt as _, Format, ImageFormat, ImageOrder, Visualtype};
use x11rb::rust_connection::RustConnection;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ByteOrder {
    Little,
    Big,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Masks {
    pub red: u32,
    pub green: u32,
    pub blue: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FrameSpec {
    pub width: u32,
    pub height: u32,
    pub bytes_per_pixel: usize,
    pub byte_order: ByteOrder,
    pub scanline_pad_bits: usize,
    pub masks: Masks,
}

#[derive(Debug)]
pub enum CaptureError {
    X(String),
    UnsupportedDepth(u8),
    UnsupportedBitsPerPixel(usize),
    VisualNotFound,
    MissingScreen,
    ShortData { have: usize, need: usize },
    TooLarge,
    EmptyFrame,
    Encode(String),
    Io(String),
    NoDisplay,
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureError::X(message) => write!(f, "X11 error: {message}"),
            CaptureError::UnsupportedDepth(depth) => {
                write!(
                    f,
                    "unsupported root depth {depth}, only 24 and 32 are supported"
                )
            }
            CaptureError::UnsupportedBitsPerPixel(bpp) => {
                write!(f, "unsupported bits per pixel {bpp}")
            }
            CaptureError::VisualNotFound => write!(f, "root visual not found"),
            CaptureError::MissingScreen => write!(f, "X server reports no screen"),
            CaptureError::ShortData { have, need } => {
                write!(f, "image data truncated: have {have} bytes, need {need}")
            }
            CaptureError::TooLarge => write!(f, "image size overflows"),
            CaptureError::EmptyFrame => write!(f, "empty frame"),
            CaptureError::Encode(message) => write!(f, "png encode error: {message}"),
            CaptureError::Io(message) => write!(f, "io error: {message}"),
            CaptureError::NoDisplay => write!(f, "no X display is available"),
        }
    }
}

impl std::error::Error for CaptureError {}

fn x_error(error: impl fmt::Display) -> CaptureError {
    CaptureError::X(error.to_string())
}

pub fn row_stride(width: usize, bytes_per_pixel: usize, scanline_pad_bits: usize) -> usize {
    if scanline_pad_bits == 0 {
        return width.saturating_mul(bytes_per_pixel);
    }
    let unit = scanline_pad_bits / 8;
    if unit == 0 {
        return width.saturating_mul(bytes_per_pixel);
    }
    let row = width.saturating_mul(bytes_per_pixel);
    row.div_ceil(unit).saturating_mul(unit)
}

pub fn expand_bits(bits: u32, value: u32) -> u8 {
    if bits == 0 {
        return 0;
    }
    if bits >= 8 {
        return ((value >> (bits - 8)) & 0xff) as u8;
    }
    let mut out: u32 = 0;
    let mut filled: u32 = 0;
    while filled < 8 {
        let take = u32::min(8 - filled, bits);
        out = (out << take) | ((value >> (bits - take)) & ((1u32 << take) - 1));
        filled += take;
    }
    out as u8
}

fn channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    expand_bits(bits, (pixel & mask) >> shift)
}

pub fn pixel_to_rgb(pixel: u32, masks: &Masks) -> [u8; 3] {
    [
        channel(pixel, masks.red),
        channel(pixel, masks.green),
        channel(pixel, masks.blue),
    ]
}

fn read_pixel(data: &[u8], offset: usize, bytes_per_pixel: usize, order: ByteOrder) -> u32 {
    let slice = &data[offset..offset + bytes_per_pixel];
    match (bytes_per_pixel, order) {
        (1, _) => u32::from(slice[0]),
        (2, ByteOrder::Little) => u32::from(u16::from_le_bytes([slice[0], slice[1]])),
        (2, ByteOrder::Big) => u32::from(u16::from_be_bytes([slice[0], slice[1]])),
        (4, ByteOrder::Little) => u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]),
        (4, ByteOrder::Big) => u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]),
        _ => 0,
    }
}

pub fn convert_zimage(data: &[u8], spec: &FrameSpec) -> Result<Vec<u8>, CaptureError> {
    if !matches!(spec.bytes_per_pixel, 1 | 2 | 4) {
        return Err(CaptureError::UnsupportedBitsPerPixel(spec.bytes_per_pixel));
    }
    if spec.width == 0 || spec.height == 0 {
        return Err(CaptureError::EmptyFrame);
    }
    let stride = row_stride(
        spec.width as usize,
        spec.bytes_per_pixel,
        spec.scanline_pad_bits,
    );
    let needed = stride
        .checked_mul(spec.height as usize)
        .ok_or(CaptureError::TooLarge)?;
    if data.len() < needed {
        return Err(CaptureError::ShortData {
            have: data.len(),
            need: needed,
        });
    }
    let mut out = Vec::with_capacity(
        (spec.width as usize)
            .checked_mul(spec.height as usize)
            .and_then(|pixels| pixels.checked_mul(3))
            .ok_or(CaptureError::TooLarge)?,
    );
    for y in 0..spec.height as usize {
        let row_start = y * stride;
        for x in 0..spec.width as usize {
            let offset = row_start + x * spec.bytes_per_pixel;
            let pixel = read_pixel(data, offset, spec.bytes_per_pixel, spec.byte_order);
            let [red, green, blue] = pixel_to_rgb(pixel, &spec.masks);
            out.push(red);
            out.push(green);
            out.push(blue);
        }
    }
    Ok(out)
}

pub fn encode_png(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>, CaptureError> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|error| CaptureError::Encode(error.to_string()))?;
        writer
            .write_image_data(rgb)
            .map_err(|error| CaptureError::Encode(error.to_string()))?;
    }
    Ok(out)
}

pub struct Captured {
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}

pub fn masks_for_visual(screen_visuals: &[Visualtype], visual_id: u32) -> Option<Masks> {
    for visual in screen_visuals {
        if visual.visual_id == visual_id {
            return Some(Masks {
                red: visual.red_mask,
                green: visual.green_mask,
                blue: visual.blue_mask,
            });
        }
    }
    None
}

fn format_for_depth(formats: &[Format], depth: u8) -> Option<&Format> {
    formats.iter().find(|format| format.depth == depth)
}

pub fn capture_root(conn: &RustConnection, screen_number: usize) -> Result<Captured, CaptureError> {
    let setup = conn.setup();
    let screen = setup
        .roots
        .get(screen_number)
        .ok_or(CaptureError::MissingScreen)?;
    if screen.root_depth != 24 && screen.root_depth != 32 {
        return Err(CaptureError::UnsupportedDepth(screen.root_depth));
    }
    let format = format_for_depth(&setup.pixmap_formats, screen.root_depth)
        .ok_or(CaptureError::UnsupportedDepth(screen.root_depth))?;
    let byte_order = if setup.image_byte_order == ImageOrder::LSB_FIRST {
        ByteOrder::Little
    } else {
        ByteOrder::Big
    };
    let reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            screen.root,
            0,
            0,
            screen.width_in_pixels,
            screen.height_in_pixels,
            u32::MAX,
        )
        .map_err(x_error)?
        .reply()
        .map_err(x_error)?;
    let mut masks = None;
    for depth in &screen.allowed_depths {
        if let Some(found) = masks_for_visual(&depth.visuals, reply.visual) {
            masks = Some(found);
        }
    }
    let masks = masks.ok_or(CaptureError::VisualNotFound)?;
    let width = u32::from(screen.width_in_pixels);
    let height = u32::from(screen.height_in_pixels);
    let bits_per_pixel = usize::from(format.bits_per_pixel);
    if bits_per_pixel % 8 != 0 {
        return Err(CaptureError::UnsupportedBitsPerPixel(bits_per_pixel));
    }
    let spec = FrameSpec {
        width,
        height,
        bytes_per_pixel: bits_per_pixel / 8,
        byte_order,
        scanline_pad_bits: usize::from(format.scanline_pad),
        masks,
    };
    let rgb = convert_zimage(&reply.data, &spec)?;
    let png = encode_png(&rgb, width, height)?;
    Ok(Captured { width, height, png })
}

pub struct XSession {
    pub conn: RustConnection,
    pub screen: usize,
}

pub fn connect_x(display: Option<&str>) -> Result<XSession, CaptureError> {
    let (conn, screen) = RustConnection::connect(display).map_err(x_error)?;
    Ok(XSession { conn, screen })
}

fn fallback_id() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut state = nanos ^ (u64::from(std::process::id()) << 32);
    let mut out = 0u64;
    for _ in 0..8 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        out = (out << 8) | (state >> 33);
    }
    out
}

static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn random_id(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    let mut ok = false;
    if let Ok(mut file) = File::open("/dev/urandom") {
        ok = file.read_exact(&mut buf).is_ok();
    }
    if !ok {
        let seed = fallback_id()
            ^ FALLBACK_COUNTER
                .fetch_add(1, Ordering::Relaxed)
                .wrapping_mul(0x9e3779b97f4a7c15);
        for (index, byte) in buf.iter_mut().enumerate() {
            *byte = ((seed >> ((index % 8) * 8)) & 0xff) as u8;
        }
    }
    let mut out = String::with_capacity(bytes * 2);
    for byte in &buf {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

pub fn write_png_file(dir: &Path, png: &[u8]) -> Result<PathBuf, CaptureError> {
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(dir)
        .map_err(|error| CaptureError::Io(error.to_string()))?;
    let mut last = None;
    for _ in 0..8 {
        let path = dir.join(format!("capture-{}.png", random_id(8)));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(png)
                    .map_err(|error| CaptureError::Io(error.to_string()))?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                last = Some(error);
            }
            Err(error) => return Err(CaptureError::Io(error.to_string())),
        }
    }
    Err(CaptureError::Io(
        last.map(|error| error.to_string())
            .unwrap_or_else(|| "could not allocate a fresh capture file name".to_owned()),
    ))
}

pub fn remove_file(path: &Path) {
    let _ = std::fs::remove_file(path);
}

pub fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut out = String::from("file://");
    for byte in text.as_bytes() {
        let character = *byte as char;
        let safe =
            character.is_ascii_alphanumeric() || matches!(character, '-' | '.' | '_' | '~' | '/');
        if safe {
            out.push(character);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::os::unix::fs::PermissionsExt;

    const TRUECOLOR: Masks = Masks {
        red: 0xff0000,
        green: 0xff00,
        blue: 0xff,
    };

    const RGB565: Masks = Masks {
        red: 0xf800,
        green: 0x07e0,
        blue: 0x001f,
    };

    #[test]
    fn row_stride_pads_to_the_scanline_unit() {
        assert_eq!(row_stride(3, 4, 32), 12);
        assert_eq!(row_stride(1, 4, 32), 4);
        assert_eq!(row_stride(5, 2, 32), 12);
        assert_eq!(row_stride(2, 1, 32), 4);
        assert_eq!(row_stride(4, 4, 32), 16);
        assert_eq!(row_stride(0, 4, 32), 0);
    }

    #[test]
    fn expand_bits_replicates_short_values() {
        assert_eq!(expand_bits(8, 0xab), 0xab);
        assert_eq!(expand_bits(8, 0xff), 0xff);
        assert_eq!(expand_bits(10, 1023), 255);
        assert_eq!(expand_bits(5, 31), 255);
        assert_eq!(expand_bits(5, 0), 0);
        assert_eq!(expand_bits(5, 16), 132);
        assert_eq!(expand_bits(6, 63), 255);
        assert_eq!(expand_bits(6, 33), 134);
        assert_eq!(expand_bits(3, 7), 255);
        assert_eq!(expand_bits(0, 7), 0);
    }

    #[test]
    fn pixel_to_rgb_splits_truecolor_channels() {
        assert_eq!(pixel_to_rgb(0x00302010, &TRUECOLOR), [0x30, 0x20, 0x10]);
        assert_eq!(pixel_to_rgb(0x00ff0000, &TRUECOLOR), [255, 0, 0]);
        assert_eq!(pixel_to_rgb(0x000000ff, &TRUECOLOR), [0, 0, 255]);
        assert_eq!(
            pixel_to_rgb(
                0x123456,
                &Masks {
                    red: 0,
                    green: 0,
                    blue: 0
                }
            ),
            [0, 0, 0]
        );
    }

    #[test]
    fn conversion_honors_little_endian_bpp32() {
        let spec = FrameSpec {
            width: 2,
            height: 2,
            bytes_per_pixel: 4,
            byte_order: ByteOrder::Little,
            scanline_pad_bits: 32,
            masks: TRUECOLOR,
        };
        let mut data = Vec::new();
        for pixel in [0x00ff0000u32, 0x0000ff00, 0x000000ff, 0x00102030] {
            data.extend_from_slice(&pixel.to_le_bytes());
        }
        let rgb = convert_zimage(&data, &spec).expect("convert");
        assert_eq!(rgb, vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 0x10, 0x20, 0x30]);
    }

    #[test]
    fn conversion_honors_big_endian_bpp32() {
        let spec = FrameSpec {
            width: 2,
            height: 1,
            bytes_per_pixel: 4,
            byte_order: ByteOrder::Big,
            scanline_pad_bits: 32,
            masks: TRUECOLOR,
        };
        let mut data = Vec::new();
        for pixel in [0x00102030u32, 0x00ff0000] {
            data.extend_from_slice(&pixel.to_be_bytes());
        }
        let rgb = convert_zimage(&data, &spec).expect("convert");
        assert_eq!(rgb, vec![0x10, 0x20, 0x30, 255, 0, 0]);
    }

    #[test]
    fn conversion_ignores_row_padding() {
        let spec = FrameSpec {
            width: 3,
            height: 1,
            bytes_per_pixel: 4,
            byte_order: ByteOrder::Little,
            scanline_pad_bits: 32,
            masks: TRUECOLOR,
        };
        let mut data = Vec::new();
        data.extend_from_slice(&[0x01, 0x02, 0x03, 0x00]);
        data.extend_from_slice(&[0x04, 0x05, 0x06, 0x00]);
        data.extend_from_slice(&[0x07, 0x08, 0x09, 0x00]);
        data.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        let rgb = convert_zimage(&data, &spec).expect("convert");
        assert_eq!(rgb.len(), 9);
        assert_eq!(rgb[0..3], [3, 2, 1]);
        assert_eq!(rgb[6..9], [9, 8, 7]);
    }

    #[test]
    fn conversion_handles_bpp16_and_bpp8() {
        let spec16 = FrameSpec {
            width: 3,
            height: 1,
            bytes_per_pixel: 2,
            byte_order: ByteOrder::Little,
            scanline_pad_bits: 32,
            masks: RGB565,
        };
        let mut data = Vec::new();
        for pixel in [0xf800u16, 0x07e0, 0x001f] {
            data.extend_from_slice(&pixel.to_le_bytes());
        }
        data.extend_from_slice(&[0xaa, 0xbb]);
        let rgb = convert_zimage(&data, &spec16).expect("convert");
        assert_eq!(rgb, vec![255, 0, 0, 0, 255, 0, 0, 0, 255]);

        let spec8 = FrameSpec {
            width: 1,
            height: 1,
            bytes_per_pixel: 1,
            byte_order: ByteOrder::Little,
            scanline_pad_bits: 32,
            masks: Masks {
                red: 0xe0,
                green: 0x1c,
                blue: 0x03,
            },
        };
        let rgb = convert_zimage(&[0xe0, 0x00, 0x00, 0x00], &spec8).expect("convert");
        assert_eq!(rgb, vec![255, 0, 0]);
    }

    #[test]
    fn conversion_validates_the_layout() {
        let spec = FrameSpec {
            width: 1,
            height: 1,
            bytes_per_pixel: 3,
            byte_order: ByteOrder::Little,
            scanline_pad_bits: 32,
            masks: TRUECOLOR,
        };
        assert!(matches!(
            convert_zimage(&[0, 0, 0, 0], &spec),
            Err(CaptureError::UnsupportedBitsPerPixel(3))
        ));
        let plain = FrameSpec {
            bytes_per_pixel: 4,
            ..spec
        };
        let empty = FrameSpec { width: 0, ..plain };
        assert!(matches!(
            convert_zimage(&[], &empty),
            Err(CaptureError::EmptyFrame)
        ));
        let short = FrameSpec {
            width: 8,
            height: 2,
            ..plain
        };
        assert!(matches!(
            convert_zimage(&[0u8; 8], &short),
            Err(CaptureError::ShortData { have: 8, need: 64 })
        ));
    }

    #[test]
    fn png_round_trip_preserves_rgb() {
        let rgb = vec![255u8, 0, 0, 0, 255, 0, 0, 0, 255, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        let png = encode_png(&rgb, 3, 2).expect("encode");
        let decoder = png::Decoder::new(Cursor::new(&png));
        let mut reader = decoder.read_info().expect("info");
        let mut out = vec![0u8; reader.output_buffer_size().expect("buffer size")];
        let info = reader.next_frame(&mut out).expect("frame");
        assert_eq!(info.width, 3);
        assert_eq!(info.height, 2);
        out.truncate(rgb.len());
        assert_eq!(out, rgb);
    }

    #[test]
    fn random_ids_differ_and_hex_encode() {
        let a = random_id(8);
        let b = random_id(8);
        assert_eq!(a.len(), 16);
        assert_eq!(b.len(), 16);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn file_uris_are_percent_encoded() {
        assert_eq!(file_uri(Path::new("/tmp/a b.png")), "file:///tmp/a%20b.png");
        assert_eq!(
            file_uri(Path::new("/tmp/plain.png")),
            "file:///tmp/plain.png"
        );
    }

    #[test]
    fn written_png_files_are_private() {
        let dir = std::env::temp_dir().join(format!("satuk-portal-test-{}", random_id(8)));
        let png = encode_png(&[10u8, 20, 30], 1, 1).expect("encode");
        let path = write_png_file(&dir, &png).expect("write");
        let metadata = std::fs::metadata(&path).expect("metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        let dir_metadata = std::fs::metadata(&dir).expect("dir metadata");
        assert_eq!(dir_metadata.permissions().mode() & 0o777, 0o700);
        assert_eq!(path.extension().map(|ext| ext.to_str()), Some(Some("png")));
        remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn capture_errors_render_messages() {
        assert!(CaptureError::NoDisplay.to_string().contains("display"));
        assert!(
            CaptureError::UnsupportedDepth(16)
                .to_string()
                .contains("16")
        );
        assert!(CaptureError::VisualNotFound.to_string().contains("visual"));
    }
}
