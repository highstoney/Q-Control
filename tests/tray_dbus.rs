//! Synthetic D-Bus proof for the tray item and menu.
//!
//! Spawns a private `dbus-daemon` session bus, serves the real
//! StatusNotifierItem + DBusMenu interfaces on it (watcher registration
//! skipped, as no watcher exists on a private bus), then drives them over
//! D-Bus exactly as KDE would: property reads, `GetLayout`, menu `Event`
//! clicks and icon `Activate`. No desktop session, HID, or install needed.
//! Skips cleanly when `dbus-daemon` is unavailable.

use q_control::tray::{spawn_tray, TrayAction, TrayServerConfig, TrayShared, MENU_PATH, STATUS_NOTIFIER_PATH};
use std::collections::HashSet;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

const SERVICE: &str = "org.kde.StatusNotifierItem-4242-1";

fn start_private_bus() -> Option<(String, u32)> {
    let probe = Command::new("dbus-daemon")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if !matches!(probe, Ok(s) if s.success()) {
        return None;
    }
    let output = Command::new("dbus-daemon")
        .args(["--session", "--fork", "--print-address=1", "--print-pid=1"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut address = None;
    let mut pid = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with("unix:") {
            address = Some(line.to_string());
        } else if let Ok(n) = line.parse::<u32>() {
            pid = Some(n);
        }
    }
    Some((address?, pid?))
}

fn value_to_string(value: &zbus::zvariant::OwnedValue) -> Option<String> {
    let value: zbus::zvariant::Value<'_> = value.clone().into();
    match value {
        zbus::zvariant::Value::Str(s) => Some(s.to_string()),
        zbus::zvariant::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

#[test]
fn tray_item_and_menu_work_over_a_private_bus() {
    let Some((address, daemon_pid)) = start_private_bus() else {
        eprintln!("dbus-daemon unavailable; skipping synthetic tray test");
        return;
    };
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address);

    let (tx, rx) = mpsc::channel();
    let shared = TrayShared::new();
    let config = TrayServerConfig {
        service_name: SERVICE.to_string(),
        title: "Q Control".to_string(),
        icon_name: "q-control".to_string(),
        id: "q-control".to_string(),
        register_with_watcher: false,
    };
    let _handle = spawn_tray(tx, shared.clone(), config);

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !shared.snapshot().serving && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let snap = shared.snapshot();
    assert!(snap.serving, "tray not serving: {snap:?}");
    assert!(snap.registered, "test mode registers once serving: {snap:?}");

    let conn = zbus::blocking::Connection::session().expect("client connection");

    // --- StatusNotifierItem properties ----------------------------------
    let title_msg = conn
        .call_method(
            Some(SERVICE),
            STATUS_NOTIFIER_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.kde.StatusNotifierItem", "Title"),
        )
        .expect("Get Title");
    let (title,): (zbus::zvariant::OwnedValue,) =
        title_msg.body().deserialize().expect("Title body");
    assert_eq!(value_to_string(&title).as_deref(), Some("Q Control"));

    let menu_msg = conn
        .call_method(
            Some(SERVICE),
            STATUS_NOTIFIER_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.kde.StatusNotifierItem", "Menu"),
        )
        .expect("Get Menu");
    let (menu_path,): (zbus::zvariant::OwnedValue,) =
        menu_msg.body().deserialize().expect("Menu body");
    let menu_path_value: zbus::zvariant::Value<'_> = menu_path.clone().into();
    match menu_path_value {
        zbus::zvariant::Value::ObjectPath(p) => assert_eq!(p.as_str(), MENU_PATH),
        other => panic!("Menu should be an object path, got {other:?}"),
    }

    // --- DBusMenu layout --------------------------------------------------
    type Props = Vec<(String, zbus::zvariant::OwnedValue)>;
    let layout_msg = conn
        .call_method(
            Some(SERVICE),
            MENU_PATH,
            Some("com.canonical.dbusmenu"),
            "GetLayout",
            &(0i32, -1i32, Vec::<String>::new()),
        )
        .expect("GetLayout");
    let (_root_id, layout): (u32, Vec<(i32, Props)>) =
        layout_msg.body().deserialize().expect("layout body");
    let mut labels = HashSet::new();
    for (_id, props) in &layout {
        for (name, value) in props {
            if name == "label" {
                if let Some(label) = value_to_string(value) {
                    labels.insert(label);
                }
            }
        }
    }
    for expected in ["Open", "Update", "Restart", "Quit"] {
        assert!(labels.contains(expected), "menu missing {expected}: {labels:?}");
    }

    // --- Icon activation -> Open -------------------------------------------
    conn.call_method(
        Some(SERVICE),
        STATUS_NOTIFIER_PATH,
        Some("org.kde.StatusNotifierItem"),
        "Activate",
        &(0i32, 0i32),
    )
    .expect("Activate");
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).expect("Open action"),
        TrayAction::Open
    );

    // --- Menu clicks -> actions ---------------------------------------------
    let click = |id: u32| {
        conn.call_method(
            Some(SERVICE),
            MENU_PATH,
            Some("com.canonical.dbusmenu"),
            "Event",
            &(
                id,
                "clicked",
                zbus::zvariant::Value::new(0u32),
                0u32,
            ),
        )
        .expect("menu Event");
    };
    click(1);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).expect("Open from menu"),
        TrayAction::Open
    );
    click(2);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5))
            .expect("Update from menu"),
        TrayAction::Update
    );
    click(3);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5))
            .expect("Restart from menu"),
        TrayAction::Restart
    );
    click(5);
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).expect("Quit from menu"),
        TrayAction::Quit
    );

    let _ = Command::new("kill").arg(daemon_pid.to_string()).status();
}
