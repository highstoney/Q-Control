//! Native KDE system tray (`org.kde.StatusNotifierItem` +
//! `org.freedesktop.DBusMenu`, served with zbus on its own thread) and the
//! pure decisions the window lifecycle depends on.
//!
//! The D-Bus server runs off the UI thread and only forwards
//! [`TrayAction`]s over a channel. Registration state is shared through
//! [`TrayShared`] so the app can refuse to hide the window when the tray did
//! not register (no inaccessible hidden window) and can surface the window
//! again when a `--start-hidden` launch cannot register.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Actions the tray (or the single-instance IPC) can ask the app to perform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    /// Show and focus the main window (icon/title activation, second launch).
    Open,
    /// Ask before rebuilding from the trusted local source project.
    Update,
    /// Cleanly shut down, then re-exec the installed binary (handled in main).
    Restart,
    /// Cleanly shut down now (releases keys through the normal path).
    Quit,
}

/// Registration state of the tray item, shared with the D-Bus thread.
#[derive(Clone, Default)]
pub struct TrayShared {
    inner: Arc<Mutex<TraySharedInner>>,
}

#[derive(Clone, Default)]
struct TraySharedInner {
    /// The StatusNotifierWatcher accepted our registration.
    registered: bool,
    /// The D-Bus name is owned and the interfaces are being served.
    serving: bool,
    /// The registration attempt has concluded (success or failure).
    finished: bool,
    failure: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TraySnapshot {
    pub registered: bool,
    pub serving: bool,
    /// Attempt concluded with a failure; `failure` holds the reason.
    pub failed: bool,
    pub failure: Option<String>,
}

impl TrayShared {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> TraySnapshot {
        let inner = self.inner.lock().unwrap();
        TraySnapshot {
            registered: inner.registered,
            serving: inner.serving,
            failed: inner.finished && !inner.registered,
            failure: inner.failure.clone(),
        }
    }

    pub fn is_registered(&self) -> bool {
        self.inner.lock().unwrap().registered
    }

    fn set_serving(&self) {
        self.inner.lock().unwrap().serving = true;
    }

    fn set_registered(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.registered = true;
        inner.serving = true;
        inner.finished = true;
        inner.failure = None;
    }

    /// Test/debug entry point: pretend the watcher accepted us.
    pub fn force_registered(&self) {
        self.set_registered();
    }

    /// Test/debug entry point: pretend registration failed with `reason`.
    pub fn force_failed(&self, reason: impl Into<String>) {
        self.set_failure(reason);
    }

    fn set_failure(&self, reason: impl Into<String>) {
        let mut inner = self.inner.lock().unwrap();
        inner.registered = false;
        inner.finished = true;
        inner.failure = Some(reason.into());
    }
}

/// One-shot flag main() reads after the GUI exits to decide whether to
/// re-exec. The lock file is released by main before the re-exec happens.
#[derive(Clone, Default)]
pub struct RestartRequest {
    flag: Arc<AtomicBool>,
}

impl RestartRequest {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn request(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    pub fn requested(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

/// What closing the window should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseDecision {
    /// Hide to the tray and keep running.
    HideToTray,
    /// Actually quit (tray unavailable, or shutdown already in progress).
    Quit,
}

pub fn close_decision(tray_registered: bool, shutdown_in_progress: bool) -> CloseDecision {
    if shutdown_in_progress || !tray_registered {
        CloseDecision::Quit
    } else {
        CloseDecision::HideToTray
    }
}

/// One entry of the tray menu. IDs are stable because KDE remembers them
/// only for the lifetime of the menu object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuItemDef {
    pub id: u32,
    pub label: &'static str,
    pub action: Option<TrayAction>,
    pub separator: bool,
}

pub const MENU_OPEN_ID: u32 = 1;
pub const MENU_UPDATE_ID: u32 = 2;
pub const MENU_RESTART_ID: u32 = 3;
pub const MENU_SEPARATOR_ID: u32 = 4;
pub const MENU_QUIT_ID: u32 = 5;

pub fn menu_items() -> [MenuItemDef; 5] {
    [
        MenuItemDef {
            id: MENU_OPEN_ID,
            label: "Open",
            action: Some(TrayAction::Open),
            separator: false,
        },
        MenuItemDef {
            id: MENU_UPDATE_ID,
            label: "Update",
            action: Some(TrayAction::Update),
            separator: false,
        },
        MenuItemDef {
            id: MENU_RESTART_ID,
            label: "Restart",
            action: Some(TrayAction::Restart),
            separator: false,
        },
        MenuItemDef {
            id: MENU_SEPARATOR_ID,
            label: "",
            action: None,
            separator: true,
        },
        MenuItemDef {
            id: MENU_QUIT_ID,
            label: "Quit",
            action: Some(TrayAction::Quit),
            separator: false,
        },
    ]
}

pub fn action_for_menu_id(id: u32) -> Option<TrayAction> {
    menu_items()
        .iter()
        .find(|item| item.id == id)
        .and_then(|item| item.action)
}

/// Map a DBusMenu `Event` call to an action. Only `clicked` activates an
/// item; hover/focus events are display-only.
pub fn action_for_menu_event(id: u32, event: &str) -> Option<TrayAction> {
    if event == "clicked" {
        action_for_menu_id(id)
    } else {
        None
    }
}

/// Build the argv for a restart: the current executable plus the original
/// arguments (everything after argv[0]), so flags such as `--tray` and
/// `--start-hidden` are preserved.
pub fn restart_argv(executable: &Path, args: &[OsString]) -> (PathBuf, Vec<OsString>) {
    (executable.to_path_buf(), args.to_vec())
}

// ---------------------------------------------------------------------------
// D-Bus server (own thread, zbus default async-io executor)
// ---------------------------------------------------------------------------

pub const STATUS_NOTIFIER_PATH: &str = "/StatusNotifierItem";
pub const MENU_PATH: &str = "/MenuBar";
pub const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
pub const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const SNI_INTERFACE: &str = "org.kde.StatusNotifierItem";
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";

#[derive(Clone)]
pub struct TrayServerConfig {
    /// Well-known bus name, e.g. `org.kde.StatusNotifierItem-<pid>-1`.
    pub service_name: String,
    pub title: String,
    /// Theme icon name (the icon the installer puts in the icon theme).
    pub icon_name: String,
    /// Stable per-channel id shown to the host.
    pub id: String,
    /// Call the watcher (production). Tests against a private bus without a
    /// watcher set this to false and are treated as registered once serving.
    pub register_with_watcher: bool,
}

impl TrayServerConfig {
    pub fn production(title: &str, icon_name: &str, id: &str) -> Self {
        Self {
            service_name: format!(
                "org.kde.StatusNotifierItem-{}-1",
                std::process::id()
            ),
            title: title.to_string(),
            icon_name: icon_name.to_string(),
            id: id.to_string(),
            register_with_watcher: true,
        }
    }
}

struct ActionSender {
    // std mpsc::Sender is not Sync on all compilers; the Mutex also keeps
    // concurrent menu events from interleaving.
    inner: Mutex<std::sync::mpsc::Sender<TrayAction>>,
}

impl ActionSender {
    fn send(&self, action: TrayAction) {
        let _ = self.inner.lock().unwrap().send(action);
    }
}

struct StatusItem {
    sender: Arc<ActionSender>,
    title: String,
    icon_name: String,
    id: String,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem", spawn = false)]
impl StatusItem {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        &self.id
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        &self.title
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        &self.icon_name
    }

    #[zbus(property)]
    fn menu(&self) -> zbus::zvariant::ObjectPath<'_> {
        zbus::zvariant::ObjectPath::from_static_str(MENU_PATH).unwrap()
    }

    #[zbus(property)]
    fn item_is_enabled(&self) -> bool {
        true
    }

    fn activate(&self, _x: i32, _y: i32) {
        self.sender.send(TrayAction::Open);
    }

    fn secondary_activate(&self, _x: i32, _y: i32) {
        self.sender.send(TrayAction::Open);
    }

    fn context_menu(&self, _x: i32, _y: i32) {
        // The host shows our DBusMenu itself; nothing to do here.
    }

    fn scroll(&self, _delta: i32, _orientation: &str) {}
}

struct Menu {
    sender: Arc<ActionSender>,
}

type MenuProps = Vec<(String, zbus::zvariant::OwnedValue)>;

fn item_props(item: &MenuItemDef, only: &[String]) -> MenuProps {
    let mut props: MenuProps = Vec::new();
    let mut push = |name: &str, value: zbus::zvariant::OwnedValue| {
        if only.is_empty() || only.iter().any(|n| n == name) {
            props.push((name.to_string(), value));
        }
    };
    if item.separator {
        push(
            "type",
            zbus::zvariant::OwnedValue::try_from(zbus::zvariant::Value::new("separator"))
                .unwrap(),
        );
    } else {
        push(
            "label",
            zbus::zvariant::OwnedValue::try_from(zbus::zvariant::Value::new(item.label))
                .unwrap(),
        );
        push(
            "enabled",
            zbus::zvariant::OwnedValue::try_from(zbus::zvariant::Value::new(true)).unwrap(),
        );
        push(
            "visible",
            zbus::zvariant::OwnedValue::try_from(zbus::zvariant::Value::new(true)).unwrap(),
        );
    }
    props
}

fn root_props(only: &[String]) -> MenuProps {
    let mut props: MenuProps = Vec::new();
    if only.is_empty() || only.iter().any(|n| n == "children-display") {
        props.push((
            "children-display".to_string(),
            zbus::zvariant::OwnedValue::try_from(zbus::zvariant::Value::new(
                "submenu",
            ))
            .unwrap(),
        ));
    }
    props
}

#[zbus::interface(name = "com.canonical.dbusmenu", spawn = false)]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> i32 {
        2
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> (u32, Vec<(i32, MenuProps)>) {
        let mut layout = vec![(0, root_props(&property_names))];
        let want_children = parent_id == 0 && recursion_depth != 0;
        if want_children {
            for item in menu_items() {
                layout.push((item.id as i32, item_props(&item, &property_names)));
            }
        }
        (0, layout)
    }

    fn get_group_properties(
        &self,
        ids: Vec<u32>,
        property_names: Vec<String>,
    ) -> Vec<(u32, MenuProps)> {
        ids.iter()
            .filter_map(|id| {
                menu_items()
                    .iter()
                    .find(|item| item.id == *id)
                    .map(|item| (*id, item_props(item, &property_names)))
            })
            .collect()
    }

    fn event(
        &self,
        id: u32,
        event_id: String,
        _data: zbus::zvariant::Value<'_>,
        _timestamp: u32,
    ) {
        if let Some(action) = action_for_menu_event(id, &event_id) {
            self.sender.send(action);
        }
    }

    fn about_to_show(&self, _id: u32) -> bool {
        false
    }
}

/// Serve the tray item on the session bus, then register with the watcher.
/// Runs forever on success (the thread is detached when the process exits);
/// on failure records the reason in `shared` and returns.
pub async fn serve_tray(
    sender: std::sync::mpsc::Sender<TrayAction>,
    shared: TrayShared,
    config: TrayServerConfig,
) {
    match serve_inner(&sender, &shared, &config).await {
        Ok(()) => {}
        Err(reason) => shared.set_failure(reason),
    }
}

async fn serve_inner(
    sender: &std::sync::mpsc::Sender<TrayAction>,
    shared: &TrayShared,
    config: &TrayServerConfig,
) -> Result<(), String> {
    let conn = zbus::Connection::session()
        .await
        .map_err(|e| format!("no session bus for the system tray: {e}"))?;
    let actions = Arc::new(ActionSender {
        inner: Mutex::new(sender.clone()),
    });
    conn.object_server()
        .at(
        STATUS_NOTIFIER_PATH,
        StatusItem {
            sender: actions.clone(),
            title: config.title.clone(),
            icon_name: config.icon_name.clone(),
            id: config.id.clone(),
        },
    )
    .await
    .map_err(|e| format!("could not serve the tray item: {e}"))?;
    conn.object_server()
        .at(MENU_PATH, Menu { sender: actions })
        .await
        .map_err(|e| format!("could not serve the tray menu: {e}"))?;
    conn.request_name(config.service_name.as_str())
        .await
        .map_err(|e| format!("could not own {}: {e}", config.service_name))?;
    shared.set_serving();

    if config.register_with_watcher {
        // The watcher accepts an object path (using the D-Bus sender as
        // service), or a bus name alone. A combined name/path is not valid.
        let service = STATUS_NOTIFIER_PATH;
        conn.call_method(
            Some(WATCHER_NAME),
            WATCHER_PATH,
            Some(WATCHER_NAME),
            "RegisterStatusNotifierItem",
            &service,
        )
        .await
        .map_err(|e| format!("the desktop tray host did not accept registration: {e}"))?;
        shared.set_registered();
    } else {
        shared.set_registered();
    }
    // Keep the connection (and therefore the served interfaces) alive.
    std::future::pending::<()>().await;
    Ok(())
}

/// Start the tray on a detached thread using zbus's async-io executor.
pub fn spawn_tray(
    sender: std::sync::mpsc::Sender<TrayAction>,
    shared: TrayShared,
    config: TrayServerConfig,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        async_io::block_on(serve_tray(sender, shared, config));
    })
}

/// Watcher bus name the host registers; exposed for tests/diagnostics.
pub const fn watcher_name() -> &'static str {
    WATCHER_NAME
}

pub const fn sni_interface() -> &'static str {
    SNI_INTERFACE
}

pub const fn menu_interface() -> &'static str {
    MENU_INTERFACE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_actions() {
        assert_eq!(action_for_menu_id(MENU_OPEN_ID), Some(TrayAction::Open));
        assert_eq!(action_for_menu_id(MENU_UPDATE_ID), Some(TrayAction::Update));
        assert_eq!(
            action_for_menu_id(MENU_RESTART_ID),
            Some(TrayAction::Restart)
        );
        assert_eq!(action_for_menu_id(MENU_QUIT_ID), Some(TrayAction::Quit));
        assert_eq!(action_for_menu_id(MENU_SEPARATOR_ID), None);
        assert_eq!(action_for_menu_id(99), None);
        assert_eq!(
            action_for_menu_event(MENU_OPEN_ID, "clicked"),
            Some(TrayAction::Open)
        );
        assert_eq!(action_for_menu_event(MENU_OPEN_ID, "hovered"), None);
    }

    #[test]
    fn close_hides_only_with_tray() {
        assert_eq!(close_decision(true, false), CloseDecision::HideToTray);
        assert_eq!(close_decision(false, false), CloseDecision::Quit);
        assert_eq!(close_decision(true, true), CloseDecision::Quit);
        assert_eq!(close_decision(false, true), CloseDecision::Quit);
    }

    #[test]
    fn restart_argv_preserves_original_arguments() {
        let (exe, args) = restart_argv(
            Path::new("/home/u/.local/bin/q-control"),
            &[
                OsString::from("--tray"),
                OsString::from("--start-hidden"),
                OsString::from("--control-read=input"),
            ],
        );
        assert_eq!(exe, Path::new("/home/u/.local/bin/q-control"));
        assert_eq!(args.len(), 3);
        assert_eq!(args[0], "--tray");
    }

    #[test]
    fn shared_failure_is_reported() {
        let shared = TrayShared::new();
        assert!(!shared.snapshot().failed);
        shared.set_failure("no bus");
        let snap = shared.snapshot();
        assert!(snap.failed);
        assert_eq!(snap.failure.as_deref(), Some("no bus"));
        assert!(!snap.registered);
    }
}
