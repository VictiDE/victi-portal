//! The files in `data/` agree with what the service serves.

use std::path::PathBuf;

use victi_portal::dbus::BUS_NAME;

fn read(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("data")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn value<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines()
        .find_map(|l| l.strip_prefix(&format!("{key}=")))
        .unwrap_or_else(|| panic!("no {key}"))
}

#[test]
fn portal_file_names_the_service_and_its_interfaces() {
    let portal = read("victi.portal");
    assert_eq!(value(&portal, "DBusName"), BUS_NAME);
    let interfaces: Vec<&str> = value(&portal, "Interfaces")
        .split(';')
        .filter(|s| !s.is_empty())
        .collect();
    assert_eq!(
        interfaces,
        [
            "org.freedesktop.impl.portal.Access",
            "org.freedesktop.impl.portal.Inhibit",
            "org.freedesktop.impl.portal.ScreenCast",
            "org.freedesktop.impl.portal.Screenshot",
            "org.freedesktop.impl.portal.Settings",
            "org.freedesktop.impl.portal.Wallpaper"
        ]
    );
}

#[test]
fn portals_conf_routes_capture_and_settings_to_victi_and_the_rest_to_gtk() {
    let conf = read("victi-portals.conf");
    assert!(conf.contains("[preferred]"));
    assert_eq!(value(&conf, "default"), "gtk");
    assert_eq!(
        value(&conf, "org.freedesktop.impl.portal.ScreenCast"),
        "victi"
    );
    assert_eq!(
        value(&conf, "org.freedesktop.impl.portal.Screenshot"),
        "victi"
    );
    // The frontend asks Access before a screenshot: ours, like the dialogs.
    assert_eq!(value(&conf, "org.freedesktop.impl.portal.Access"), "victi");
    assert_eq!(value(&conf, "org.freedesktop.impl.portal.Inhibit"), "victi");
    assert_eq!(
        value(&conf, "org.freedesktop.impl.portal.Wallpaper"),
        "victi"
    );
    // Alone: gtk's Settings would answer with gsettings and win or merge.
    assert_eq!(
        value(&conf, "org.freedesktop.impl.portal.Settings"),
        "victi"
    );
    assert_eq!(
        value(&conf, "org.freedesktop.impl.portal.FileChooser"),
        "gtk"
    );
}

#[test]
fn activation_files_agree() {
    let service = read("org.freedesktop.impl.portal.desktop.victi.service");
    assert_eq!(value(&service, "Name"), BUS_NAME);
    let unit_name = value(&service, "SystemdService");
    let unit = read(unit_name);
    assert_eq!(value(&unit, "BusName"), BUS_NAME);
    assert_eq!(value(&unit, "Type"), "dbus");
    assert_eq!(value(&unit, "ExecStart"), value(&service, "Exec"));
}
