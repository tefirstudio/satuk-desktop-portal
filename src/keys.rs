use std::collections::HashMap;

use x11rb::connection::Connection as _;
use x11rb::protocol::xproto::{ConnectionExt as _, Keysym};
use x11rb::rust_connection::RustConnection;

pub const TAB: Keysym = 0xff09;
pub const RETURN: Keysym = 0xff0d;
pub const KP_ENTER: Keysym = 0xff8d;
pub const ESCAPE: Keysym = 0xff1b;
pub const LEFT: Keysym = 0xff51;
pub const UP: Keysym = 0xff52;
pub const RIGHT: Keysym = 0xff53;
pub const DOWN: Keysym = 0xff54;
pub const SPACE: Keysym = 0x0020;

pub fn load(conn: &RustConnection) -> Result<HashMap<u8, Keysym>, String> {
    let setup = conn.setup();
    let first = setup.min_keycode;
    let count = setup.max_keycode.saturating_sub(first).saturating_add(1);
    let mut map = HashMap::new();
    if count == 0 {
        return Ok(map);
    }
    let cookie = conn
        .get_keyboard_mapping(first, count)
        .map_err(|error| error.to_string())?;
    let reply = cookie.reply().map_err(|error| error.to_string())?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_keys_are_distinct() {
        assert_ne!(RETURN, KP_ENTER);
        assert_ne!(RETURN, SPACE);
        assert_ne!(TAB, RETURN);
        assert_ne!(ESCAPE, RETURN);
    }
}
