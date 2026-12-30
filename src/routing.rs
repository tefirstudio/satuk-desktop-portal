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
        Some(extra) => format!("{REQUEST_PATH_PREFIX}r{id}{extra}"),
        None => format!("{REQUEST_PATH_PREFIX}r{id}"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::ObjectPath;

    fn ini_entries(text: &str) -> Vec<(String, String)> {
        text.lines()
            .filter(|line| line.contains('=') && !line.starts_with('['))
            .map(|line| {
                let (key, value) = line.split_once('=').expect("entry");
                (key.trim().to_owned(), value.trim().to_owned())
            })
            .collect()
    }

    #[test]
    fn portal_file_declares_the_backend() {
        assert!(PORTAL_FILE.starts_with("[portal]\n"));
        let entries = ini_entries(PORTAL_FILE);
        let name = entries.iter().find(|(key, _)| key == "Name").expect("Name");
        assert_eq!(name.1, PORTAL_NAME);
        let dbus_name = entries
            .iter()
            .find(|(key, _)| key == "DBusName")
            .expect("DBusName");
        assert_eq!(dbus_name.1, SERVICE_NAME);
        let interfaces = entries
            .iter()
            .find(|(key, _)| key == "Interfaces")
            .expect("Interfaces");
        assert_eq!(interfaces.1, format!("{SCREENSHOT_INTERFACE};"));
        let use_in = entries
            .iter()
            .find(|(key, _)| key == "UseIn")
            .expect("UseIn");
        assert_eq!(use_in.1, format!("{USE_IN_DESKTOP};"));
    }

    #[test]
    fn preferred_conf_lists_default_backends_and_the_screenshot_route() {
        let conf = portals_conf(&["kde", "gnome"]);
        assert_eq!(
            conf,
            "[preferred]\ndefault=kde;gnome;\norg.freedesktop.impl.portal.Screenshot=satuk;\n"
        );
        assert!(conf.contains("[preferred]"));
        let entries = ini_entries(&conf);
        let default = entries
            .iter()
            .find(|(key, _)| key == "default")
            .expect("default");
        assert_eq!(default.1, "kde;gnome;");
        let route = entries
            .iter()
            .find(|(key, _)| key == SCREENSHOT_INTERFACE)
            .expect("screenshot route");
        assert_eq!(route.1, "satuk;");
    }

    #[test]
    fn preferred_conf_without_backends_omits_the_default_line() {
        let conf = portals_conf(&[]);
        assert_eq!(
            conf,
            "[preferred]\norg.freedesktop.impl.portal.Screenshot=satuk;\n"
        );
        assert!(!conf.contains("default="));
        let conf = portals_conf(&["", "kde", ""]);
        assert_eq!(
            conf,
            "[preferred]\ndefault=kde;\norg.freedesktop.impl.portal.Screenshot=satuk;\n"
        );
    }

    #[test]
    fn request_paths_live_under_the_service_namespace() {
        assert_eq!(
            request_path(3, None),
            "/org/freedesktop/impl/portal/desktop/satuk/request/r3"
        );
        assert_eq!(
            request_path(4, Some("dup0")),
            "/org/freedesktop/impl/portal/desktop/satuk/request/r4dup0"
        );
        ObjectPath::try_from(request_path(1, None)).expect("valid object path");
        ObjectPath::try_from(request_path(2, Some("dup1"))).expect("valid object path");
    }
}
