pub const SERVICE_NAME: &str = "org.freedesktop.impl.portal.desktop.satuk";
pub const SCREENSHOT_INTERFACE: &str = "org.freedesktop.impl.portal.Screenshot";
pub const REQUEST_INTERFACE: &str = "org.freedesktop.impl.portal.Request";
pub const TEST_CONTROL_INTERFACE: &str = "com.satuk.portal.TestControl";
pub const PORTAL_NAME: &str = "Satuk";
pub const USE_IN_DESKTOP: &str = "Satuk";
pub const SERVICE_PATH: &str = "/org/freedesktop/impl/portal/desktop/satuk";
pub const TEST_CONTROL_PATH: &str = "/com/satuk/portal/testcontrol";
pub const REQUEST_PATH_PREFIX: &str = "/org/freedesktop/impl/portal/desktop/satuk/request/";
pub const PORTALS_CONF_NAME: &str = "satuk-portals.conf";
pub const PORTAL_FILE_NAME: &str = "satuk.portal";
pub const PORTAL_FILE: &str = include_str!("../data/xdg-desktop-portal/portals/satuk.portal");

pub fn request_path(id: u64, suffix: Option<&str>) -> String {
    match suffix {
        Some(extra) => format!("{REQUEST_PATH_PREFIX}{id}-{extra}"),
        None => format!("{REQUEST_PATH_PREFIX}{id}"),
    }
}

pub fn portal_ini() -> &'static str {
    PORTAL_FILE
}

pub fn portals_conf(default_backends: &[&str]) -> String {
    let mut out = String::from("[preferred]\n");
    let non_empty: Vec<&str> = default_backends
        .iter()
        .filter(|backend| !backend.is_empty())
        .copied()
        .collect();
    if !non_empty.is_empty() {
        out.push_str("default=");
        for backend in &non_empty {
            out.push_str(backend);
            out.push(';');
        }
        out.push('\n');
    }
    out.push_str("org.freedesktop.impl.portal.Screenshot=satuk;\n");
    out
}
