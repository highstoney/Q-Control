//! Compact iCUE-inspired egui front end.
//!
//! The UI only calls [`AppCore`] and never opens a device. Key output starts
//! disabled, a control session is always explicit, and lighting is written only
//! by an explicit Apply while a session is active. Logs and raw diagnostics are
//! collapsed under Advanced.

use crate::action::Action;
use crate::apps::{AppCatalog, AppCategory, AppEntry};
use crate::detect::path_status;
use crate::input::Transport;
use crate::keymap::Key;
use crate::lighting::{LightingRequest, Rgb};
use crate::profile::{ProfileStore, MAX_GROUPS, LAYER_COUNT, MAX_CLUSTERS};
use crate::runtime::{AppCore, EventKind};
use crate::tray::{CloseDecision, RestartRequest, TrayAction, TrayShared};
use crate::update::{self, CommandRunner, UpdatePlan};
use crate::usb::ReadStrategy;
use crate::{control_label, CONTROL_COUNT, DPI_CONTROL};
use std::sync::{mpsc, Arc};
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Frame, Layout, Margin, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, TextEdit, Vec2,
};
use std::time::{Duration, Instant};

/// How long a layer chip must be held before its mappings preview appears.
const PEEK_HOLD_SECONDS: f64 = 0.25;

// Warm, restrained palette. All values are ordinary RGB; no proprietary assets.
//
// Colours are semantic roles of the *active* theme, stored in a thread-local
// cell because the app is a single-window process. `set_theme` swaps them and
// the next frame repaints with the new palette.

/// Semantic colour roles of the active theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Palette {
    /// Window background behind everything.
    bg: Color32,
    /// Secondary surface (recessed areas, group bar).
    panel: Color32,
    /// Card and input surface.
    surface: Color32,
    /// Slightly tinted surface for hovered widgets and alternate rows.
    surface_alt: Color32,
    /// Dim text meant for dark roles (header bar, primary fills).
    text_dim: Color32,
    accent: Color32,
    accent_dark: Color32,
    primary: Color32,
    primary_dark: Color32,
    /// Dark text on `surface`.
    ink: Color32,
    /// Muted text on `surface`.
    muted: Color32,
    error: Color32,
    /// Text and glyphs drawn on a bright `accent` or `primary` fill.
    on_accent: Color32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThemeName {
    /// Follow the desktop: light or dark.
    System,
    /// The signature light theme: cream, sand and champagne gold.
    IvoryAtelier,
    /// The signature dark theme (near-black glass, violet selection, coral live).
    CalmGraphite,
    MidnightNavy,
    EmeraldHeritage,
    ObsidianCopper,
}

impl ThemeName {
    const ALL: [ThemeName; 6] = [
        ThemeName::System,
        ThemeName::IvoryAtelier,
        ThemeName::CalmGraphite,
        ThemeName::MidnightNavy,
        ThemeName::EmeraldHeritage,
        ThemeName::ObsidianCopper,
    ];

    fn label(self) -> &'static str {
        match self {
            ThemeName::System => "System",
            ThemeName::IvoryAtelier => "Ivory Atelier",
            ThemeName::CalmGraphite => "Dark",
            ThemeName::MidnightNavy => "Midnight",
            ThemeName::EmeraldHeritage => "Evergreen",
            ThemeName::ObsidianCopper => "Ember",
        }
    }

    fn slug(self) -> &'static str {
        match self {
            ThemeName::System => "system",
            ThemeName::IvoryAtelier => "ivory-atelier",
            ThemeName::MidnightNavy => "midnight-navy",
            ThemeName::EmeraldHeritage => "emerald-heritage",
            ThemeName::ObsidianCopper => "obsidian-copper",
            ThemeName::CalmGraphite => "calm-graphite",
        }
    }

    fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|theme| theme.slug() == slug)
    }

    fn palette(self) -> Palette {
        // `System` is the only variant that depends on the environment; it
        // resolves to one of the concrete themes.
        let this = if self == ThemeName::System {
            if system_prefers_dark() {
                ThemeName::CalmGraphite
            } else {
                ThemeName::IvoryAtelier
            }
        } else {
            self
        };
        match this {
            ThemeName::System => unreachable!("System resolves to a concrete theme"),
            ThemeName::IvoryAtelier => Palette {
                bg: Color32::from_rgb(0xF5, 0xF2, 0xEC),
                panel: Color32::from_rgb(0xF0, 0xEC, 0xE5),
                surface: Color32::from_rgb(0xFF, 0xFD, 0xFA),
                surface_alt: Color32::from_rgb(0xE4, 0xDD, 0xD1),
                text_dim: Color32::from_rgb(0x7C, 0x71, 0x5F),
                accent: Color32::from_rgb(0x8B, 0x56, 0x3A),
                accent_dark: Color32::from_rgb(0x70, 0x42, 0x2C),
                primary: Color32::from_rgb(0x8C, 0x6B, 0x2F),
                primary_dark: Color32::from_rgb(0x6B, 0x4F, 0x1E),
                ink: Color32::from_rgb(0x2A, 0x24, 0x1C),
                muted: Color32::from_rgb(0x6F, 0x65, 0x55),
                error: Color32::from_rgb(0xB3, 0x26, 0x1E),
                on_accent: Color32::from_rgb(0xFF, 0xF9, 0xEF),
            },
            ThemeName::MidnightNavy => Palette {
                bg: Color32::from_rgb(0x0A, 0x0E, 0x14),
                panel: Color32::from_rgb(0x0E, 0x13, 0x1B),
                surface: Color32::from_rgb(0x14, 0x1B, 0x25),
                surface_alt: Color32::from_rgb(0x1C, 0x25, 0x31),
                text_dim: Color32::from_rgb(0x8A, 0x96, 0xA8),
                accent: Color32::from_rgb(0x67, 0xE8, 0xF9),
                accent_dark: Color32::from_rgb(0x2A, 0x93, 0xA6),
                primary: Color32::from_rgb(0xA5, 0xB4, 0xFC),
                primary_dark: Color32::from_rgb(0x31, 0x2E, 0x81),
                ink: Color32::from_rgb(0xE8, 0xEE, 0xF6),
                muted: Color32::from_rgb(0x8A, 0x96, 0xA8),
                error: Color32::from_rgb(0xFB, 0x71, 0x85),
                on_accent: Color32::from_rgb(0x08, 0x0C, 0x12),
            },
            ThemeName::EmeraldHeritage => Palette {
                bg: Color32::from_rgb(0x08, 0x11, 0x0D),
                panel: Color32::from_rgb(0x0C, 0x17, 0x12),
                surface: Color32::from_rgb(0x12, 0x20, 0x19),
                surface_alt: Color32::from_rgb(0x1A, 0x2B, 0x22),
                text_dim: Color32::from_rgb(0x8F, 0xA7, 0x9A),
                accent: Color32::from_rgb(0x6E, 0xE7, 0xB7),
                accent_dark: Color32::from_rgb(0x2F, 0x9E, 0x77),
                primary: Color32::from_rgb(0xBE, 0xF2, 0x64),
                primary_dark: Color32::from_rgb(0x14, 0x53, 0x2D),
                ink: Color32::from_rgb(0xEA, 0xF5, 0xEF),
                muted: Color32::from_rgb(0x8F, 0xA7, 0x9A),
                error: Color32::from_rgb(0xFB, 0x71, 0x85),
                on_accent: Color32::from_rgb(0x06, 0x0F, 0x0B),
            },
            ThemeName::ObsidianCopper => Palette {
                bg: Color32::from_rgb(0x10, 0x0B, 0x09),
                panel: Color32::from_rgb(0x17, 0x10, 0x0D),
                surface: Color32::from_rgb(0x20, 0x17, 0x13),
                surface_alt: Color32::from_rgb(0x2B, 0x20, 0x1A),
                text_dim: Color32::from_rgb(0xA8, 0x92, 0x84),
                accent: Color32::from_rgb(0xFB, 0xBF, 0x24),
                accent_dark: Color32::from_rgb(0xB4, 0x53, 0x09),
                primary: Color32::from_rgb(0xFD, 0xBA, 0x74),
                primary_dark: Color32::from_rgb(0x7C, 0x2D, 0x12),
                ink: Color32::from_rgb(0xF6, 0xEE, 0xE7),
                muted: Color32::from_rgb(0xA8, 0x92, 0x84),
                error: Color32::from_rgb(0xF8, 0x71, 0x71),
                on_accent: Color32::from_rgb(0x14, 0x0C, 0x06),
            },
            // The default: near-black glass, violet selection and a warm
            // coral "live" accent. Deliberately not lime (too gamer) and not
            // iCUE yellow. Group colours stay user-owned.
            ThemeName::CalmGraphite => Palette {
                bg: Color32::from_rgb(0x0B, 0x0D, 0x10),
                panel: Color32::from_rgb(0x10, 0x13, 0x18),
                surface: Color32::from_rgb(0x16, 0x1A, 0x21),
                surface_alt: Color32::from_rgb(0x1D, 0x23, 0x2C),
                text_dim: Color32::from_rgb(0x98, 0xA2, 0xB3),
                accent: Color32::from_rgb(0xFF, 0x8A, 0x65),
                accent_dark: Color32::from_rgb(0xD9, 0x43, 0x15),
                primary: Color32::from_rgb(0xA7, 0x8B, 0xFA),
                primary_dark: Color32::from_rgb(0x4C, 0x1D, 0x95),
                ink: Color32::from_rgb(0xE9, 0xED, 0xF3),
                muted: Color32::from_rgb(0x8B, 0x93, 0xA1),
                error: Color32::from_rgb(0xFF, 0x4D, 0x6D),
                on_accent: Color32::from_rgb(0x1A, 0x0A, 0x06),
            },
        }
    }
}

thread_local! {
    static PALETTE: std::cell::Cell<Palette> =
        std::cell::Cell::new(ThemeName::MidnightNavy.palette());
}

/// How the main window is arranged. All three show the same features.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppLayout {
    /// Header bar, horizontal tabs, one scrolling column (the original).
    Classic,
    /// Left navigation rail, centre content, right inspector for the editor.
    Inspector,
    /// Minimal chrome: a slim bar and one centred, spacious column.
    Focus,
}

impl AppLayout {
    const ALL: [AppLayout; 3] = [AppLayout::Classic, AppLayout::Inspector, AppLayout::Focus];

    fn label(self) -> &'static str {
        match self {
            AppLayout::Classic => "Classic",
            AppLayout::Inspector => "Inspector",
            AppLayout::Focus => "Focus",
        }
    }

    fn slug(self) -> &'static str {
        match self {
            AppLayout::Classic => "classic",
            AppLayout::Inspector => "inspector",
            AppLayout::Focus => "focus",
        }
    }

    fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|layout| layout.slug() == slug)
    }
}

/// Composite `over` (with its alpha) onto `under`, returning an opaque colour.
fn blend(over: Color32, under: Color32) -> Color32 {
    let a = over.a() as f32 / 255.0;
    let mix = |o: u8, u: u8| (o as f32 * a + u as f32 * (1.0 - a)).round() as u8;
    Color32::from_rgb(
        mix(over.r(), under.r()),
        mix(over.g(), under.g()),
        mix(over.b(), under.b()),
    )
}

/// Relative luminance (WCAG) of an opaque colour.
fn relative_luminance(color: Color32) -> f32 {
    let channel = |c: u8| {
        let c = c as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
}

/// Pick whichever theme text colour has more contrast on `background`.
fn readable_on(background: Color32) -> Color32 {
    let bg = relative_luminance(background);
    let ratio = |fg: Color32| {
        let fg = relative_luminance(fg);
        (bg.max(fg) + 0.05) / (bg.min(fg) + 0.05)
    };
    if ratio(pal().on_accent) >= ratio(pal().ink) {
        pal().on_accent
    } else {
        pal().ink
    }
}

/// Colours of the active theme.
fn pal() -> Palette {
    PALETTE.with(|cell| cell.get())
}

/// Switch the active theme.
fn set_theme(theme: ThemeName) {
    PALETTE.with(|cell| cell.set(theme.palette()));
}

/// Best-effort desktop preference for `ThemeName::System`. `Q_CONTROL_THEME`
/// (light/dark) overrides; then GTK_THEME and the GTK settings files; dark if
/// nothing says otherwise.
fn system_prefers_dark() -> bool {
    if let Ok(value) = std::env::var("Q_CONTROL_THEME") {
        match value.to_ascii_lowercase().as_str() {
            "light" => return false,
            "dark" => return true,
            _ => {}
        }
    }
    if let Ok(theme) = std::env::var("GTK_THEME") {
        if theme.to_ascii_lowercase().contains("dark") {
            return true;
        }
    }
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| std::path::PathBuf::from(home).join(".config"))
        });
    if let Some(config) = config {
        for file in ["gtk-3.0/settings.ini", "gtk-4.0/settings.ini"] {
            if let Ok(text) = std::fs::read_to_string(config.join(file)) {
                for line in text.lines() {
                    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
                    if let Some(value) = compact
                        .strip_prefix("gtk-application-prefer-dark-theme=")
                    {
                        return value == "true" || value == "1";
                    }
                }
            }
        }
    }
    true
}

const TAP_FLASH: Duration = Duration::from_millis(320);
const TILE_HEIGHT: f32 = 46.0;
const SIDE_COLUMN: f32 = 344.0;

/// Discoverable presets for the editor's action picker. Selecting one fills
/// the text field; Apply commits it.
const ACTION_PRESETS: &[(&str, &[&str])] = &[
    (
        "Media",
        &[
            "MediaPlayPause",
            "MediaNext",
            "MediaPrevious",
            "MediaStop",
            "VolumeUp",
            "VolumeDown",
            "Mute",
            "MicMute",
            "ChatGPT Mic Toggle",
            "Discord ChatGPT Mic Switch",
            "BrightnessUp",
            "BrightnessDown",
        ],
    ),
    (
        "Browser",
        &[
            "BrowserBack",
            "BrowserForward",
            "BrowserRefresh",
            "BrowserHome",
            "BrowserSearch",
            "BrowserFavourites",
        ],
    ),
    (
        "Apps",
        &[
            "AppCalculator",
            "AppMail",
            "AppFiles",
            "AppComputer",
            "Help",
        ],
    ),
    (
        "Editing",
        &[
            "Ctrl+C",
            "Ctrl+V",
            "Ctrl+X",
            "Ctrl+Z",
            "Ctrl+Shift+Z",
            "Ctrl+A",
            "Ctrl+S",
            "Ctrl+F",
            "Ctrl+P",
            "Alt+Tab",
        ],
    ),
    (
        "Desktop",
        &[
            "Meta+D",
            "Meta+Left",
            "Meta+Right",
            "Meta+Up",
            "Meta+Down",
            "Meta+1",
            "Meta+2",
            "Meta+3",
            "Meta+4",
        ],
    ),
    (
        "Navigation",
        &[
            "Up", "Down", "Left", "Right", "Home", "End", "PageUp", "PageDown", "Space", "Tab",
            "Enter", "Escape", "Backspace", "Delete",
        ],
    ),
    (
        "Function keys",
        &[
            "F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
        ],
    ),
    ("Groups", &["Group:Next", "Group:Prev", "Group:1", "Group:2", "Group:3", "Group:4", "Group:5", "Group:6", "Group:7", "Group:8", "Group:9", "Group:10", "Group:11", "Group:12"]),
    (
        "Layers",
        &[
            "Layer:Hold 1",
            "Layer:Toggle 1",
            "Layer:Hold 2",
            "Layer:Toggle 2",
            "Layer:Hold 3",
            "Layer:Toggle 3",
        ],
    ),
    ("Profiles", &["Profile:Next", "Profile:Prev"]),
    ("Other", &["Disabled", "Passthrough"]),
];

/// One-click actions in the editor. The label is shown; the value is parsed
/// by [`Action::parse`] and applied to the selected control.
const QUICK_ACTIONS: [(&str, &str); 13] = [
    ("PLAY/PAUSE", "MediaPlayPause"),
    ("NEXT", "MediaNext"),
    ("PREV", "MediaPrevious"),
    ("VOL-", "VolumeDown"),
    ("VOL+", "VolumeUp"),
    ("MUTE", "Mute"),
    ("MIC", "MicMute"),
    ("CHATGPT MIC", "ChatGPT Mic Toggle"),
    ("GROUP +", "Group:Next"),
    ("HOLD L1", "Layer:Hold 1"),
    ("PROFILE +", "Profile:Next"),
    ("DISABLED", "Disabled"),
    ("DEFAULT", "Passthrough"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Assignments,
    Lighting,
    Profiles,
    Settings,
    Library,
}

impl Tab {
    const ALL: [(Tab, &'static str); 5] = [
        (Tab::Assignments, "Mouse"),
        (Tab::Lighting, "Lighting"),
        (Tab::Profiles, "Profiles"),
        (Tab::Settings, "Settings"),
        (Tab::Library, "Library"),
    ];
}

/// How the side panel shows the bindings: the physical grid or an audit list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MappingView {
    Grid,
    List,
}

/// Filter for the audit list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListFilter {
    All,
    Bound,
    Open,
    Conflicts,
}

impl ListFilter {
    const ALL: [ListFilter; 4] = [
        ListFilter::All,
        ListFilter::Bound,
        ListFilter::Open,
        ListFilter::Conflicts,
    ];

    fn label(self) -> &'static str {
        match self {
            ListFilter::All => "All",
            ListFilter::Bound => "Bound",
            ListFilter::Open => "Open",
            ListFilter::Conflicts => "Conflicts",
        }
    }

    fn matches(self, bound: bool, conflict: bool) -> bool {
        match self {
            ListFilter::All => true,
            ListFilter::Bound => bound,
            ListFilter::Open => !bound,
            ListFilter::Conflicts => conflict,
        }
    }
}

#[derive(Clone, Debug)]
pub struct UiLayout {
    pub screen: egui::Rect,
    /// The Mouse / Lighting / Profiles / Settings navigation, when shown.
    pub nav: Option<egui::Rect>,
    /// Individual navigation buttons, in [`Tab::ALL`] order.
    pub nav_buttons: [Option<egui::Rect>; 5],
    pub tiles: [Option<egui::Rect>; CONTROL_COUNT],
    /// Rows of the audit list, by control.
    pub list_rows: [Option<egui::Rect>; CONTROL_COUNT],
    /// Grid / List segmented control.
    pub view_buttons: [Option<egui::Rect>; 2],
    /// All / Bound / Open / Conflicts filter chips.
    pub filter_buttons: [Option<egui::Rect>; 4],
    pub group_buttons: [Option<egui::Rect>; MAX_GROUPS],
    pub group_labels:Vec<String>,
    pub cluster_menu:Option<egui::Rect>,
    pub cluster_rows:Vec<egui::Rect>,
    pub add_cluster_button:Option<egui::Rect>,
    pub advanced_layers_button:Option<egui::Rect>,
    pub add_group_button: Option<egui::Rect>,
    pub layer_buttons: [Option<egui::Rect>; LAYER_COUNT],
    /// Layer whose mappings are being previewed by holding its chip.
    pub peek_layer: Option<usize>,
    /// One rect per side control shown in the layer preview.
    pub peek_rows: Vec<egui::Rect>,
    pub quick_actions: [Option<egui::Rect>; QUICK_ACTIONS.len()],
    /// Live connection chips: index 0 wired, 1 wireless.
    pub connection_buttons: [Option<egui::Rect>; 2],
    pub connection_present: [bool; 2],
    pub connection_selected: [bool; 2],
    pub editor_text: Option<egui::Rect>,
    pub editor_apply: Option<egui::Rect>,
    /// Whether Apply accepted the current editor text this frame.
    pub editor_apply_enabled: bool,
    /// First other control sharing the selected binding, when there is one.
    pub editor_conflict: Option<usize>,
    pub editor_capture: Option<egui::Rect>,
    pub editor_browse: Option<egui::Rect>,
    pub picker_quick: [Option<egui::Rect>; QUICK_ACTIONS.len()],
    /// Chips in the library's Pinned and Recent rows.
    pub picker_pinned: Vec<egui::Rect>,
    pub picker_recent: Vec<egui::Rect>,
    /// Theme choice chips in Settings.
    pub theme_buttons: [Option<egui::Rect>; ThemeName::ALL.len()],
    /// "Browse apps…" entry and the app library's search field and rows.
    pub apps_button: Option<egui::Rect>,
    pub app_search: Option<egui::Rect>,
    pub app_rows: Vec<egui::Rect>,
    /// Lighting page layout anchors.
    pub lighting_tab_buttons: [Option<egui::Rect>; 3],
    pub lighting_preview: Option<egui::Rect>,
    pub lighting_preview_count: usize,
    pub lighting_mouse_buttons: [Option<egui::Rect>; 12],
    pub lighting_preview_colors: [[u8; 3]; 12],
    pub lighting_preview_pressed: [bool; 12],
    pub lighting_zone_rects: [Option<egui::Rect>; 2],
    pub lighting_color_picker: Option<egui::Rect>,
    pub lighting_group_swatches: Vec<egui::Rect>,
    pub lighting_override_rows: Vec<egui::Rect>,
    pub lighting_override_edit: Option<egui::Rect>,
    pub selected: Option<usize>,
    pub held: [bool; CONTROL_COUNT],
    pub tap: [bool; CONTROL_COUNT],
}

impl Default for UiLayout {
    fn default() -> Self {
        Self {
            screen: egui::Rect::NOTHING,
            nav: None,
            nav_buttons: [None; 5],
            tiles: [None; CONTROL_COUNT],
            list_rows: [None; CONTROL_COUNT],
            view_buttons: [None; 2],
            filter_buttons: [None; 4],
            group_buttons: [None; MAX_GROUPS],
            group_labels:Vec::new(),
            cluster_menu:None,cluster_rows:Vec::new(),add_cluster_button:None,advanced_layers_button:None,
            add_group_button: None,
            layer_buttons: [None; LAYER_COUNT],
            peek_layer: None,
            peek_rows: Vec::new(),
            quick_actions: [None; QUICK_ACTIONS.len()],
            connection_buttons: [None; 2],
            connection_present: [false; 2],
            connection_selected: [false; 2],
            editor_text: None,
            editor_apply: None,
            editor_apply_enabled: false,
            editor_conflict: None,
            editor_capture: None,
            editor_browse: None,
            picker_quick: [None; QUICK_ACTIONS.len()],
            picker_pinned: Vec::new(),
            picker_recent: Vec::new(),
            theme_buttons: [None; ThemeName::ALL.len()],
            apps_button: None,
            app_search: None,
            app_rows: Vec::new(),
            lighting_tab_buttons: [None; 3],
            lighting_preview: None,
            lighting_preview_count: 0,
            lighting_mouse_buttons: [None; 12],
            lighting_preview_colors: [[0;3];12],
            lighting_preview_pressed: [false;12],
            lighting_zone_rects: [None; 2],
            lighting_color_picker: None,
            lighting_group_swatches: Vec::new(),
            lighting_override_rows: Vec::new(),
            lighting_override_edit: None,
            selected: None,
            held: [false; CONTROL_COUNT],
            tap: [false; CONTROL_COUNT],
        }
    }
}

#[derive(Clone)]
struct Status {
    ok: bool,
    text: String,
}

pub struct QControlApp {
    core: AppCore,
    tab: Tab,
    mapping_view: MappingView,
    list_filter: ListFilter,
    selected_control: Option<usize>,
    /// The rich button-editor overlay is open.
    editor_open: bool,
    editor_input: String,
    /// The editor is showing the full action chooser instead of the binding.
    picker_open: bool,
    /// The action chooser is showing the installed-application library.
    apps_open: bool,
    /// Saved macro sequences (persisted in ui prefs / local state).
    saved_macros: Vec<crate::macro_seq::MacroSequence>,
    /// The macro builder draft.
    macro_draft: crate::macro_seq::MacroSequence,
    /// Whether the macro builder is open.
    macro_builder_open: bool,
    /// Index into `saved_macros` being edited (None = new).
    macro_edit_index: Option<usize>,
    /// Active lighting tab: 0 = Side buttons, 1 = Logo, 2 = Advanced.
    lighting_tab: usize,
    /// Category filter in the editor action picker.
    editor_category: Option<&'static str>,
    soundboard_choices: Option<Vec<crate::soundboard::PadChoice>>,
    soundboard_names: Vec<String>,
    soundboard_refresh_at: Duration,
    /// Selected (group, button) for the Advanced override editor.
    lighting_override_target: Option<(usize, usize)>,
    lighting_override_rgb: [u8; 3],
    /// Filter text in the action chooser.
    action_search: String,
    /// Filter text in the app library.
    app_search: String,
    /// Installed applications, scanned lazily the first time the library opens.
    app_catalog: Option<AppCatalog>,
    editor_error: Option<String>,
    /// `Some` while the grid/editor target a layer instead of the active group.
    edit_layer: Option<usize>,
    /// Layer chip currently held: (layer, press start in egui seconds).
    layer_press: Option<(usize, f64)>,
    /// Waiting for the next key combination to be pressed.
    capturing: bool,
    /// Mapping edits: (layer target, control, previous action).
    undo: Vec<(Option<usize>, usize, Option<Action>)>,
    redo: Vec<(Option<usize>, usize, Option<Action>)>,
    /// Last copied binding, for Ctrl+C / Ctrl+V and the tile menu.
    copied: Option<Action>,
    profile_name: String,
    profiles: Vec<String>,
    status: Option<Status>,
    /// When the current status line appeared, for the transient Undo affordance.
    status_at: Option<Duration>,
    /// Pinned and recent action expressions shown at the top of the library.
    pinned_actions: Vec<String>,
    recent_actions: Vec<String>,
    read_strategy: ReadStrategy,
    started: Instant,
    /// Active colour theme; persisted in `ui.json` next to the profiles.
    theme: ThemeName,
    /// Active window arrangement; persisted in the same `ui.json`.
    layout_mode: AppLayout,
    logo_rgb: [u8; 3],
    side_rgb: [u8; 3],
    group_rgb: Vec<[u8; 3]>,
    group_rename_target: Option<usize>,
    group_rename_draft: String,
    cluster_rename_draft:Option<String>,
    advanced_layers:bool,
    last_cluster:usize,
    layout: UiLayout,
    themed: bool,
    brand_logo: Option<egui::TextureHandle>,
    /// Held state from the previous frame, for press-to-select.
    last_held: [bool; CONTROL_COUNT],
    /// Tray/IPC actions waiting to be handled (drained every frame).
    tray_rx: Option<mpsc::Receiver<TrayAction>>,
    tray_shared: TrayShared,
    restart_request: RestartRequest,
    window_hidden: bool,
    start_hidden: bool,
    start_hidden_resolved: bool,
    pending_show: bool,
    tray_note_shown: bool,
    group_osd_seen:u64,
    group_osd_tx:Option<mpsc::SyncSender<String>>,
    update_dialog: Option<UpdateDialog>,
    update_rx: Option<mpsc::Receiver<Result<String, String>>>,
    update_running: bool,
    update_config_path: std::path::PathBuf,
    update_installed: std::path::PathBuf,
    update_runner: Arc<dyn CommandRunner>,
}

#[derive(Clone)]
struct UpdateDialog {
    source: Option<std::path::PathBuf>,
    source_error: Option<String>,
    plan: Option<UpdatePlan>,
}

impl QControlApp {
    pub fn new(core: AppCore, read_strategy: ReadStrategy) -> Self {
        let last_cluster=core.active_cluster();
        let lighting = core.requested_lighting();
        let profile_name = core.profile().name.clone();
        let profiles = core.list_profiles().unwrap_or_default();
        let group_rgb = (0..core.profile().groups.len()).map(|i|core.group_color(i).to_array()).collect();
        let prefs = load_ui_prefs(core.profile_store());
        let theme = prefs.theme.unwrap_or(ThemeName::System);
        let layout_mode = prefs.layout.unwrap_or(AppLayout::Classic);
        set_theme(theme);
        let app = Self {
            core,
            tab: Tab::Assignments,
            mapping_view: MappingView::Grid,
            list_filter: ListFilter::All,
            selected_control: None,
            editor_open: false,
            editor_input: String::new(),
            picker_open: false,
            apps_open: false,
            saved_macros: Vec::new(),
            macro_draft: crate::macro_seq::MacroSequence::new("Macro", vec![crate::macro_seq::MacroStep::Chord(crate::keymap::KeyChord::parse("Ctrl+A").unwrap())]),
            macro_builder_open: false,
            macro_edit_index: None,
            lighting_tab: 0,
            editor_category: Some("Media"),
            soundboard_choices: None,
            soundboard_names: crate::soundboard::read_names(),
            soundboard_refresh_at: Duration::ZERO,
            lighting_override_target: None,
            lighting_override_rgb: [0; 3],
            action_search: String::new(),
            app_search: String::new(),
            app_catalog: None,
            editor_error: None,
            edit_layer: None,
            layer_press: None,
            capturing: false,
            undo: Vec::new(),
            redo: Vec::new(),
            copied: None,
            profile_name,
            profiles,
            status: None,
            status_at: None,
            pinned_actions: prefs.pinned_actions,
            recent_actions: prefs.recent_actions,
            read_strategy,
            started: Instant::now(),
            theme,
            layout_mode,
            logo_rgb: lighting.logo.to_array(),
            side_rgb: lighting.side.to_array(),
            group_rgb,
            group_rename_target: None,
            group_rename_draft: String::new(),
            cluster_rename_draft:None,advanced_layers:false,last_cluster,
            layout: UiLayout::default(),
            themed: false,
            brand_logo: None,
            last_held: [false; CONTROL_COUNT],
            tray_rx: None,
            tray_shared: TrayShared::new(),
            restart_request: RestartRequest::new(),
            window_hidden: false,
            start_hidden: false,
            start_hidden_resolved: false,
            pending_show: false,
            tray_note_shown: false,
            group_osd_seen:0,
            group_osd_tx:None,
            update_dialog: None,
            update_rx: None,
            update_running: false,
            update_config_path: update::update_config_path(None, &std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))),
            update_installed: std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("q-control")),
            update_runner: Arc::new(update::ProcessRunner),
        };
        app
    }

    pub fn layout(&self) -> &UiLayout {
        &self.layout
    }

    pub fn selected_control(&self) -> Option<usize> {
        self.selected_control
    }
    pub fn attach_tray(&mut self, rx: mpsc::Receiver<TrayAction>, shared: TrayShared, restart: RestartRequest) {
        self.tray_rx = Some(rx);
        self.tray_shared = shared;
        self.restart_request = restart;
    }

    pub fn set_start_hidden(&mut self, hidden: bool) {
        self.start_hidden = hidden;
        if hidden {
            self.window_hidden = true;
        }
    }

    pub fn set_update_paths(&mut self, config_path: std::path::PathBuf, installed: std::path::PathBuf) {
        self.update_config_path = config_path;
        self.update_installed = installed;
    }

    pub fn set_update_runner(&mut self, runner: Arc<dyn CommandRunner>) {
        self.update_runner = runner;
    }

    pub fn restart_requested(&self) -> bool {
        self.restart_request.requested()
    }

    pub fn window_hidden(&self) -> bool {
        self.window_hidden
    }

    pub fn update_running(&self) -> bool {
        self.update_running
    }

    pub fn update_dialog_open(&self) -> bool {
        self.update_dialog.is_some()
    }

    pub fn update_dialog_source(&self) -> Option<std::path::PathBuf> {
        self.update_dialog.as_ref().and_then(|d| d.source.clone())
    }

    pub fn update_dialog_error(&self) -> Option<String> {
        self.update_dialog.as_ref().and_then(|d| d.source_error.clone())
    }

    pub fn on_close_requested(&mut self) -> CloseDecision {
        if self.tray_shared.is_registered() {
            self.window_hidden = true;
            CloseDecision::HideToTray
        } else {
            let _ = self.core.request_shutdown();
            CloseDecision::Quit
        }
    }

    pub fn handle_tray_action(&mut self, action: TrayAction) {
        match action {
            TrayAction::Open => { self.window_hidden = false; self.pending_show = true; }
            TrayAction::Quit => { let _ = self.core.request_shutdown(); }
            TrayAction::Restart => { self.restart_request.request(); let _ = self.core.request_shutdown(); }
            TrayAction::Update => { self.open_update_dialog(); }
        }
    }

    pub fn poll_background_tasks(&mut self) {
        // Drain tray actions.
        while let Some(rx) = self.tray_rx.as_ref() {
            match rx.try_recv() {
                Ok(action) => { self.handle_tray_action(action); }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => { self.tray_rx = None; break; }
            }
        }
        // Poll update result.
        if let Some(rx) = self.update_rx.as_ref() {
            match rx.try_recv() {
                Ok(Ok(msg)) => { self.update_running = false; self.update_rx = None; self.set_status(true, msg); self.update_dialog = None; }
                Ok(Err(e)) => { self.update_running = false; self.update_rx = None; if let Some(d) = self.update_dialog.as_mut() { d.source_error = Some(e.clone()); } self.set_status(false, e); }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => { self.update_running = false; self.update_rx = None; }
            }
        }
        // Resolve start-hidden.
        if self.start_hidden && !self.start_hidden_resolved {
            if self.tray_shared.is_registered() {
                self.window_hidden = true;
                self.start_hidden_resolved = true;
            } else {
                // wait a bit; if we never register, show with note (handled in update loop)
            }
        }
    }

    fn open_update_dialog(&mut self) {
        let source = update::load_source_dir(&self.update_config_path);
        let (plan, source_error) = match source.as_deref() {
            Some(dir) => match UpdatePlan::new(dir, &self.update_installed) {
                Ok(plan) => (Some(plan), None),
                Err(e) => (None, Some(e)),
            },
            None => (None, Some(update::missing_source_message(&self.update_config_path))),
        };
        self.update_dialog = Some(UpdateDialog { source, source_error, plan });
    }

    pub fn confirm_update(&mut self) {
        let Some(dialog) = self.update_dialog.as_ref() else { return; };
        let Some(plan) = dialog.plan.clone() else { return; };
        if self.update_running { return; }
        self.update_running = true;
        let runner = self.update_runner.clone();
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let result = update::run_update(&plan, runner.as_ref());
            let _ = tx.send(result);
        });
    }


    /// Which page the shell is showing, as a stable lowercase name.
    pub fn page(&self) -> &'static str {
        match self.tab {
            Tab::Assignments => "mouse",
            Tab::Lighting => "lighting",
            Tab::Profiles => "profiles",
            Tab::Settings => "settings",
            Tab::Library => "library",
        }
    }

    /// Read access to the core for headless tests and diagnostics.
    pub fn core(&self) -> &AppCore {
        &self.core
    }

    /// Mutable core access, used by headless tests to inject device reports.
    /// The UI code itself goes through its own helpers.
    pub fn core_mut(&mut self) -> &mut AppCore {
        &mut self.core
    }

    /// The UI theme currently selected (not necessarily the resolved palette).
    pub fn theme(&self) -> &'static str {
        self.theme.slug()
    }

    pub fn editor_open(&self) -> bool {
        self.editor_open
    }

    pub fn picker_open(&self) -> bool {
        self.picker_open
    }

    pub fn apps_open(&self) -> bool {
        self.apps_open
    }

    /// Inject the app catalog (tests use a fixture; production scans XDG).
    pub fn set_app_catalog(&mut self, catalog: AppCatalog) {
        self.app_catalog = Some(catalog);
    }

    pub fn editor_input(&self) -> &str {
        &self.editor_input
    }

    pub fn mapping(&self, index: usize) -> Option<Action> {
        match self.edit_layer {
            Some(layer) if index < crate::profile::GROUP_BINDING_COUNT => {
                self.core.layer_action(layer, index)
            }
            _ => self.core.action(index),
        }
    }

    pub fn active_group(&self) -> usize {
        self.core.active_group()
    }

    pub fn editing_layer(&self) -> Option<usize> {
        self.edit_layer
    }

    pub fn active_layer(&self) -> Option<usize> {
        self.core.active_layer()
    }

    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn zones(&self) -> [Rgb; 2] {
        [
            Rgb::from_array(self.logo_rgb),
            Rgb::from_array(self.side_rgb),
        ]
    }

    fn mapping_string(&self, index: usize) -> String {
        self.mapping(index).map(|a| a.to_string()).unwrap_or_default()
    }

    fn action_label(&self, action: &Action) -> String {
        if let Action::Launch(argv) = action {
            if let Some(name) = crate::soundboard::named_label(argv, &self.soundboard_names) {
                return name;
            }
        }
        action.short_label()
    }

    fn refresh_soundboard_names(&mut self, now: Duration, force: bool) {
        if force || now >= self.soundboard_refresh_at {
            self.soundboard_names = crate::soundboard::read_names();
            if force || self.soundboard_choices.is_some() || self.editor_category == Some("Soundboard") {
                self.soundboard_choices = crate::soundboard::library(&self.soundboard_names);
            }
            self.soundboard_refresh_at = now.saturating_add(Duration::from_secs(2));
        }
    }

    /// Display the action the button actually performs for a global cycle override.
    pub fn tile_label(&self, index: usize) -> String {
        if index == DPI_CONTROL { return "Group selector".into(); }
        if self.core.profile().cycle_control == Some(index) { return "Switch groups".into(); }
        self.mapping(index)
            .map(|a| self.action_label(&a))
            .unwrap_or_else(|| "UNASSIGNED".into())
    }

    /// Other controls in the same context with exactly the same action.
    fn conflicting_controls(&self, index: usize) -> Vec<usize> {
        let mine = self.mapping_string(index);
        if mine.is_empty() {
            return Vec::new();
        }
        (0..CONTROL_COUNT)
            .filter(|other| *other != index && self.mapping_string(*other) == mine)
            .collect()
    }

    /// True when another control in the same context has the same action.
    fn has_conflict(&self, index: usize) -> bool {
        !self.conflicting_controls(index).is_empty()
    }

    fn set_status(&mut self, ok: bool, text: impl Into<String>) {
        self.status = Some(Status {
            ok,
            text: text.into(),
        });
        self.status_at = Some(self.now());
    }

    fn current_prefs(&self) -> UiPrefs {
        UiPrefs {
            theme: Some(self.theme),
            layout: Some(self.layout_mode),
            pinned_actions: self.pinned_actions.clone(),
            recent_actions: self.recent_actions.clone(),
        }
    }

    fn persist_prefs(&self) {
        save_ui_prefs(self.core.profile_store(), &self.current_prefs());
    }

    /// Record an action as recently used (newest first, bounded).
    fn remember_action(&mut self, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.recent_actions.retain(|item| item != text);
        self.recent_actions.insert(0, text.to_string());
        self.recent_actions.truncate(8);
        self.persist_prefs();
    }

    /// Pin or unpin an action in the library.
    fn toggle_pin(&mut self, text: &str) {
        if let Some(position) = self.pinned_actions.iter().position(|item| item == text) {
            self.pinned_actions.remove(position);
        } else {
            self.pinned_actions.push(text.to_string());
            self.pinned_actions.truncate(12);
        }
        self.persist_prefs();
    }

    fn select_control(&mut self, index: usize) {
        if self.selected_control != Some(index) {
            self.selected_control = Some(index);
            self.editor_input = self.mapping_string(index);
            self.editor_error = None;
        }
        self.editor_open = true;
    }

    fn sync_cluster_context(&mut self) {
        let cluster=self.core.active_cluster();
        if self.last_cluster==cluster{return;}
        self.last_cluster=cluster;
        self.editor_open=false;self.picker_open=false;self.apps_open=false;self.capturing=false;
        self.edit_layer=None;self.layer_press=None;self.selected_control=None;self.editor_input.clear();
        // Undo/draft state is local to the old cluster; never edit a new cluster accidentally.
        self.undo.clear();self.redo.clear();self.group_rename_target=None;self.cluster_rename_draft=None;
        self.lighting_override_target=None;
        self.sync_from_profile();
    }

    fn sync_from_profile(&mut self) {
        if let Some(index) = self.selected_control {
            self.editor_input = self.mapping_string(index);
            self.editor_error = None;
        }
        let lighting = self.core.requested_lighting();
        self.logo_rgb = lighting.logo.to_array();
        self.side_rgb = lighting.side.to_array();
        self.group_rgb = (0..self.core.profile().groups.len()).map(|i|self.core.group_color(i).to_array()).collect();
        if self.lighting_override_target.is_some_and(|(g,_)| g>=self.core.profile().groups.len()) { self.lighting_override_target=None; }
        if self.group_rename_target.is_some_and(|g| g>=self.core.profile().groups.len()) { self.group_rename_target=None; }
        self.profile_name = self.core.profile().name.clone();
    }

    fn refresh_profiles(&mut self) {
        match self.core.list_profiles() {
            Ok(list) => self.profiles = list,
            Err(e) => self.set_status(false, e.to_string()),
        }
    }

    fn sync_requested_lighting(&mut self) {
        self.core
            .set_requested_lighting(LightingRequest::from_zones(self.zones()));
    }

    // ------------------------------------------------------------------
    // Layout
    // ------------------------------------------------------------------

    /// Draw the whole application into an existing egui root. Public so the
    /// headless UI tests can render without constructing an eframe window.
    pub fn draw_ui(&mut self, ui: &mut egui::Ui) {
        self.sync_cluster_context();
        if !self.themed {
            apply_theme(ui.ctx());
            self.themed = true;
        }
        let now = self.now();
        self.refresh_soundboard_names(now, false);
        self.layout = UiLayout {
            screen: ui.max_rect(),
            ..UiLayout::default()
        };
        self.handle_escape(ui.ctx());
        self.handle_shortcuts(ui.ctx());

        // A physical press selects its tile. If the editor is already open it
        // retargets in place; it never steals focus from a text field.
        for index in 0..CONTROL_COUNT {
            let held = self.core.held()[index];
            if held && !self.last_held[index] && self.selected_control != Some(index) {
                self.selected_control = Some(index);
                if self.editor_open {
                    self.editor_input = self.mapping_string(index);
                    self.editor_error = None;
                }
            }
            self.last_held[index] = held;
        }

        match self.layout_mode {
            AppLayout::Classic => self.draw_classic(ui, now),
            AppLayout::Inspector => self.draw_inspector(ui, now),
            AppLayout::Focus => self.draw_focus(ui, now),
        }

        self.editor_overlay(ui);

        self.layout.selected = self.selected_control;
        for index in 0..CONTROL_COUNT {
            self.layout.held[index] = self.core.held()[index];
            self.layout.tap[index] = recent(&self.core, index, now);
        }
    }

    /// One Escape goes back one level: cancel capture, leave the library,
    /// close the editor. Open egui popups consume Escape themselves.
    fn handle_escape(&mut self, ctx: &egui::Context) {
        if egui::Popup::is_any_open(ctx)
            || !ctx.input(|input| input.key_pressed(egui::Key::Escape))
        {
            return;
        }
        if self.capturing {
            self.capturing = false;
            self.editor_error = None;
        } else if self.apps_open {
            self.apps_open = false;
        } else if self.picker_open {
            self.picker_open = false;
        } else if self.editor_open {
            self.editor_open = false;
        }
    }

    /// Global shortcuts, skipped while a text field has focus.
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let (undo, redo, copy, paste) = ctx.input(|input| {
            let cmd = input.modifiers.command;
            (
                cmd && !input.modifiers.shift && input.key_pressed(egui::Key::Z),
                cmd && (input.modifiers.shift && input.key_pressed(egui::Key::Z)
                    || input.key_pressed(egui::Key::Y)),
                cmd && input.key_pressed(egui::Key::C),
                cmd && input.key_pressed(egui::Key::V),
            )
        });
        if undo {
            self.undo_edit();
        }
        if redo {
            self.redo_edit();
        }
        let Some(index) = self.selected_control else {
            return;
        };
        if copy {
            self.copied = self.mapping(index);
            self.set_status(true, format!("copied {}", control_label(index)));
        }
        if paste {
            if let Some(action) = self.copied.clone() {
                self.apply_action(index, Some(action));
                self.set_status(true, format!("pasted into {}", control_label(index)));
            }
        }
    }

    /// The original arrangement: header bar, horizontal tabs, one column.
    fn draw_classic(&mut self, ui: &mut egui::Ui, now: Duration) {
        egui::Panel::top("header")
            .frame(
                Frame::NONE
                    .fill(pal().bg)
                    .inner_margin(Margin::symmetric(16, 10)),
            )
            .show(ui, |ui| self.header(ui));

        egui::Panel::bottom("footer")
            .frame(
                Frame::NONE
                    .fill(pal().bg)
                    .inner_margin(Margin::symmetric(16, 6)),
            )
            .show(ui, |ui| self.footer(ui));

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(pal().bg).inner_margin(Margin::same(12)))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.nav(ui);
                        ui.add_space(7.0);
                        self.draw_page(ui, now);
                    });
            });
    }

    /// Desktop-app arrangement: navigation rail, content, editor inspector.
    fn draw_inspector(&mut self, ui: &mut egui::Ui, now: Duration) {
        egui::Panel::top("header")
            .frame(
                Frame::NONE
                    .fill(pal().bg)
                    .inner_margin(Margin::symmetric(16, 10)),
            )
            .show(ui, |ui| self.header(ui));

        egui::Panel::bottom("footer")
            .frame(
                Frame::NONE
                    .fill(pal().bg)
                    .inner_margin(Margin::symmetric(16, 6)),
            )
            .show(ui, |ui| self.footer(ui));

        egui::Panel::left("nav_rail")
            .resizable(false)
            .exact_size(236.0)
            .frame(Frame::NONE.fill(pal().panel).inner_margin(Margin::same(10)))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.nav_vertical(ui);
                    });
            });

        if self.tab == Tab::Assignments {
        egui::Panel::right("inspector")
            .resizable(false)
            .exact_size(SIDE_COLUMN)
            .frame(Frame::NONE.fill(pal().panel).inner_margin(Margin::same(10)))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                        Tab::Assignments => self.selection_summary(ui),
                        _ => {}
                    });
            });
        }

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(pal().bg).inner_margin(Margin::same(12)))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.draw_page(ui, now));
            });
    }

    /// Distraction-free arrangement: slim bar and one centred column.
    fn draw_focus(&mut self, ui: &mut egui::Ui, now: Duration) {
        egui::Panel::top("header")
            .frame(
                Frame::NONE
                    .fill(pal().bg)
                    .inner_margin(Margin::symmetric(16, 8)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    self.brand_mark(ui,30.0);
                    ui.label(
                        RichText::new("Q-Control")
                            .size(16.0)
                            .strong()
                            .color(pal().ink),
                    );
                    ui.add_space(14.0);
                    nav_tab(ui, &mut self.tab, Tab::Assignments, "Key Assignments");
                    nav_tab(ui, &mut self.tab, Tab::Lighting, "Lighting");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (label, connected) = self.connection_summary();
                        ui.label(
                            RichText::new(label)
                                .size(11.5)
                                .color(if connected { pal().accent } else { pal().text_dim }),
                        );
                    });
                });
            });

        egui::Panel::bottom("footer")
            .frame(
                Frame::NONE
                    .fill(pal().bg)
                    .inner_margin(Margin::symmetric(16, 5)),
            )
            .show(ui, |ui| self.footer(ui));

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(pal().bg).inner_margin(Margin::same(16)))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let padded = ((ui.available_width() - 720.0) * 0.5).max(0.0);
                        ui.horizontal(|ui| {
                            ui.add_space(padded);
                            ui.vertical(|ui| {
                                ui.set_max_width(720.0);
                                self.draw_page(ui, now);
                            });
                        });
                    });
            });
    }

    /// One-line connection state for the minimal layouts.
    fn connection_summary(&self) -> (String, bool) {
        if self.core.legacy_mode(){return (if self.core.legacy_ready(){"Legacy · ckb-next (experimental)".into()}else{"Legacy · disconnected".into()},self.core.legacy_ready());}
        let wired = self.core.detection().wired.is_some();
        let wireless = self.core.detection().wireless.is_some();
        match self.core.selected().map(|device| device.transport) {
            Some(Transport::Wired) => ("Connected · Wired".to_string(), true),
            Some(Transport::Wireless) => ("Connected · Wireless".to_string(), true),
            None if wired || wireless => ("Connecting…".to_string(), false),
            None => ("Disconnected".to_string(), false),
        }
    }

    /// Vertical navigation used by the inspector layout.
    fn nav_vertical(&mut self, ui: &mut egui::Ui) {
        let width = ui.available_width();
        for (slot, (tab, label)) in Tab::ALL.into_iter().enumerate() {
            let selected = self.tab == tab;
            let text = RichText::new(label).size(12.0).strong().color(if selected {
                pal().on_accent
            } else {
                pal().ink
            });
            let button = egui::Button::new(text)
                .fill(if selected {
                    pal().primary
                } else {
                    pal().surface
                })
                .stroke(if selected {
                    Stroke::NONE
                } else {
                    Stroke::new(1.0, pal().surface_alt)
                })
                .corner_radius(10.0);
            let response = ui.add_sized([width, 34.0], button);
            self.layout.nav_buttons[slot] = Some(response.rect);
            if response.clicked() {
                self.tab = tab;
            }
        }
    }

    fn brand_mark(&mut self, ui: &mut egui::Ui, size: f32) {
        if self.brand_logo.is_none() {
            if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/q-control.png")) {
                let image=egui::ColorImage::from_rgba_unmultiplied([icon.width as usize,icon.height as usize],&icon.rgba);
                self.brand_logo=Some(ui.ctx().load_texture("q-control-brand",image,egui::TextureOptions::LINEAR));
            }
        }
        let (rect, response)=ui.allocate_exact_size(Vec2::splat(size),Sense::hover());
        if let Some(texture)=&self.brand_logo {
            ui.painter().image(texture.id(),rect,egui::Rect::from_min_max(egui::Pos2::ZERO,egui::pos2(1.,1.)),Color32::WHITE);
        }
        response.on_hover_text("Q-Control · Linux mouse configurator");
    }

    fn header(&mut self, ui: &mut egui::Ui) {
        let wired = self.core.detection().wired.is_some();
        let wireless = self.core.detection().wireless.is_some();
        let selected = self.core.selected().map(|device| device.transport);
        ui.horizontal(|ui| {
            self.brand_mark(ui,40.0);
            ui.add_space(2.0);
            ui.vertical(|ui| {
                ui.label(RichText::new("Q-Control").size(21.0).strong().color(pal().ink));
                ui.label(RichText::new("MOUSE WORKSTATION  /  LINUX").size(10.0).color(pal().muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (label, fg, bg) = if self.core.output_error().is_some() {
                    ("Needs setup".to_string(), pal().on_accent, pal().error)
                } else if self.core.legacy_mode() {
                    (if self.core.legacy_ready(){"Legacy · ckb-next (experimental)".into()}else{"Legacy · disconnected".into()},pal().on_accent,pal().primary)
                } else {
                    match selected {
                        Some(Transport::Wired) => {
                            ("Connected · Wired".to_string(), pal().on_accent, pal().accent)
                        }
                        Some(Transport::Wireless) => (
                            "Connected · Wireless".to_string(),
                            pal().on_accent,
                            pal().primary,
                        ),
                        None if wired || wireless => {
                            ("Connecting…".to_string(), pal().ink, pal().primary_dark)
                        }
                        None => {
                            ("Disconnected".to_string(), pal().text_dim, pal().surface_alt)
                        }
                    }
                };
                let chip = status_chip(ui, &label, fg, bg);
                let index = usize::from(selected == Some(Transport::Wireless));
                self.layout.connection_buttons[index] = Some(chip.rect);
                egui::Popup::menu(&chip).show(|ui| {
                    ui.label(
                        RichText::new("Device")
                            .strong()
                            .size(11.0)
                            .color(pal().ink),
                    );
                    let mut detection = self.core.detection_enabled();
                    if ui.checkbox(&mut detection, "Detection").changed() {
                        self.core.set_detection_enabled(detection);
                    }
                    if ui.button("Rescan now").clicked() {
                        self.core.force_scan();
                        ui.close();
                    }
                    if ui.button("Device settings…").clicked() {
                        self.tab = Tab::Settings;
                        ui.close();
                    }
                });
            });
        });
        self.layout.connection_present = [wired, wireless];
        self.layout.connection_selected = [
            selected == Some(Transport::Wired),
            selected == Some(Transport::Wireless),
        ];
    }

    fn footer(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let status = self.status.clone();
            match status {
                Some(status) => {
                    ui.label(
                        RichText::new(&status.text)
                            .color(if status.ok { pal().accent } else { pal().error })
                            .size(11.5)
                            .strong(),
                    );
                    // A short-lived Undo next to the message that caused it.
                    let recent = self
                        .status_at
                        .map(|at| self.now().saturating_sub(at) < Duration::from_secs(8))
                        .unwrap_or(false);
                    if recent
                        && !self.undo.is_empty()
                        && ui
                            .add(
                                egui::Button::new(RichText::new("Undo").size(11.0))
                                    .fill(pal().surface_alt)
                                    .corner_radius(7.0),
                            )
                            .clicked()
                    {
                        self.undo_edit();
                        self.set_status(true, "last edit undone");
                    }
                }
                None => {
                    ui.label(
                        RichText::new(format!(
                            "Autosaved · '{}' · save a profile for a named copy",
                            self.profile_name
                        ))
                        .color(pal().text_dim)
                        .size(11.0),
                    );
                }
            }
        });
    }

    fn nav(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let response = Frame::NONE
                .fill(pal().panel)
                .stroke(Stroke::new(1.0, pal().surface_alt))
                .corner_radius(7.0)
                .inner_margin(Margin::same(4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (slot, (tab, label)) in Tab::ALL.into_iter().enumerate() {
                            let response = nav_tab(ui, &mut self.tab, tab, label);
                            self.layout.nav_buttons[slot] = Some(response.rect);
                        }
                    });
                });
            self.layout.nav = Some(response.response.rect);
        });
        ui.add_space(6.0);
    }

    fn assignments_tab(&mut self, ui: &mut egui::Ui, now: Duration) {
        self.group_bar(ui);
        ui.add_space(8.0);
        let width = ui.available_width();
        if width >= 900.0 {
            let right_width=(width*0.26).clamp(250.,SIDE_COLUMN);
            let left_width=width-right_width-ui.spacing().item_spacing.x;
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    Vec2::new(left_width,0.0),Layout::top_down(Align::Min),|ui| {
                        ui.set_width(left_width);
                        self.mouse_panel(ui,now);
                    }
                );
                ui.allocate_ui_with_layout(
                    Vec2::new(right_width,0.0),Layout::top_down(Align::Min),|ui| {
                        ui.set_width(right_width);
                        self.selection_summary(ui);
                    }
                );
            });
        } else {
            self.mouse_panel(ui, now);
            ui.add_space(8.0);
            self.selection_summary(ui);
        }
    }

    fn lighting_tab(&mut self, ui: &mut egui::Ui) {
        self.lighting_panel(ui);
    }

    /// One page dispatcher shared by every layout.
    fn draw_page(&mut self, ui: &mut egui::Ui, now: Duration) {
        match self.tab {
            Tab::Assignments => self.assignments_tab(ui, now),
            Tab::Lighting => self.lighting_tab(ui),
            Tab::Profiles => self.profiles_page(ui),
            Tab::Settings => self.settings_page(ui),
            Tab::Library => self.library_page(ui),
        }
    }

    // ------------------------------------------------------------------
    // Key assignments
    // ------------------------------------------------------------------

    fn cluster_picker(&mut self,ui:&mut egui::Ui)->Option<usize> {
        let active=self.core.active_cluster();
        let names=self.core.profile().cluster_names.clone();
        let mut target=None;
        let menu=ui.add_sized(Vec2::new(142.,32.),egui::Button::new(RichText::new("Cluster Library").strong().size(13.0).color(pal().on_accent)).fill(pal().primary).stroke(Stroke::NONE).corner_radius(8.0));
        egui::Popup::menu(&menu).show(|ui| {
            ui.set_min_width(220.0);
            section_label(ui,"Choose cluster");
            for (index,name) in names.iter().enumerate() {
                let row=ui.selectable_label(index==active,format!("{:02} · {}{}",index+1,name,if index==active{" · current"}else{""}));
                self.layout.cluster_rows.push(row.rect);
                if row.clicked(){target=Some(index);ui.close();}
            }
            ui.separator();
            let add=ui.add_enabled(names.len()<MAX_CLUSTERS,egui::Button::new(RichText::new("+ Add Cluster · 12 blank groups").strong().color(pal().on_accent)).fill(pal().primary).corner_radius(7.0));
            self.layout.add_cluster_button=Some(add.rect);
            if add.clicked(){match self.core.add_cluster(){Ok(index)=>{target=Some(index);ui.close();},Err(e)=>self.set_status(false,e)}}
            if ui.button("Rename current cluster…").clicked(){self.cluster_rename_draft=Some(names[active].clone());}
            if let Some(mut draft)=self.cluster_rename_draft.take() {
                ui.text_edit_singleline(&mut draft);
                if ui.button("Save name").clicked(){match self.core.rename_cluster(active,&draft){Ok(())=>{self.set_status(true,"Cluster renamed");ui.close();},Err(e)=>{self.set_status(false,e);self.cluster_rename_draft=Some(draft);}}}
                else if !ui.small_button("Cancel rename").clicked(){self.cluster_rename_draft=Some(draft);}
            }
        });
        self.layout.cluster_menu=Some(menu.rect);
        target
    }

    fn group_bar(&mut self, ui: &mut egui::Ui) {
        if ui.input(|i|i.key_pressed(egui::Key::Escape)){self.core.cancel_group_selection();}
        let active = self.core.active_group();
        let groups: Vec<(String, Rgb)> = (0..self.core.profile().groups.len())
            .map(|index| {
                let group = self.core.profile().group(index);
                (group.name.clone(), group.color)
            })
            .collect();
        let main_slot=groups.iter().position(|(name,_)|name.eq_ignore_ascii_case("main"));
        let mut clicked = None;
        let mut cluster_clicked=None;
        let mut layer_clicked = None;
        let mut layer_peek: Option<(usize, egui::Rect)> = None;
        let editing_layer = self.edit_layer;
        let live_layer = self.core.active_layer();
        let now = ui.input(|i| i.time);
        card(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y=4.0;
            ui.horizontal_wrapped(|ui| {
                cluster_clicked=self.cluster_picker(ui);
                ui.label(RichText::new(self.core.profile().cluster_name(self.core.active_cluster())).strong().size(14.0).color(pal().ink));
                ui.label(RichText::new(format!("{} / {} · {} active",self.core.active_cluster()+1,self.core.profile().cluster_count(),groups[active].0)).size(11.0).color(pal().muted));
                ui.separator();
                let advanced=ui.small_button(if self.advanced_layers{"Hide advanced layers"}else{"Advanced layers"});
                self.layout.advanced_layers_button=Some(advanced.rect);
                if advanced.clicked(){self.advanced_layers=!self.advanced_layers;}
                if self.advanced_layers || editing_layer.is_some() || live_layer.is_some(){
                section_label(ui, "Layers");
                for index in 0..LAYER_COUNT {
                    let editing = editing_layer == Some(index);
                    let button = egui::Button::new(
                        RichText::new(format!("L{}", index + 1))
                            .strong()
                            .size(11.5)
                            .color(if editing {
                                pal().on_accent
                            } else {
                                pal().muted
                            }),
                    )
                    .fill(if editing {
                        pal().primary
                    } else {
                        pal().surface_alt
                    })
                    .stroke(Stroke::NONE)
                    .corner_radius(10.0)
                    .min_size(Vec2::new(34.0, 26.0));
                    let response = ui.add(button);
                    self.layout.layer_buttons[index] = Some(response.rect);
                    if response.is_pointer_button_down_on() {
                        if self.layer_press.is_none() {
                            self.layer_press = Some((index, now));
                        }
                        if self
                            .layer_press
                            .is_some_and(|(layer, since)| layer == index && now - since >= PEEK_HOLD_SECONDS)
                        {
                            layer_peek = Some((index, response.rect));
                        }
                    }
                    if response.clicked() {
                        let long_hold = self.layer_press.is_some_and(|(layer, since)| {
                            layer == index && now - since >= PEEK_HOLD_SECONDS
                        });
                        if !long_hold {
                            layer_clicked = Some(index);
                        }
                    }
                }
                if let Some(layer) = live_layer {
                    ui.label(
                        RichText::new(format!("LAYER {} HELD", layer + 1))
                            .strong()
                            .size(10.5)
                            .color(pal().accent),
                    );
                }
                }

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.small_button("Manage groups").clicked(){self.tab=Tab::Profiles;}
                });
            });
            ui.separator();
            let columns=if ui.available_width()>=600.0 {6usize} else {4usize};
            let chip_width=((ui.available_width()-(columns as f32-1.0)*ui.spacing().item_spacing.x)/columns as f32).max(40.0);
            for row in 0..groups.len().div_ceil(columns) {
                ui.horizontal(|ui| {
                    for index in row*columns..((row+1)*columns).min(groups.len()) {
                        let (name,color)=&groups[index];
                        let is_active=index==active;
                        let rgb=Color32::from_rgb(color.r,color.g,color.b);
                        self.layout.group_labels.push(name.clone());
                        let response=group_key(ui,index,name,rgb,group_accent_for_slot(index,main_slot),is_active,chip_width);
                        self.layout.group_buttons[index]=Some(response.rect);
                        if response.clicked(){clicked=Some(index);}
                    }
                });
            }
            if let Some(layer)=editing_layer {
                ui.label(RichText::new(format!("Editing L{} · click again to return to group",layer+1)).size(10.5).color(pal().primary));
            }

        });
        if let Some((layer, anchor)) = layer_peek {
            self.layout.peek_layer = Some(layer);
            self.layer_peek_panel(ui, layer, anchor);
        }
        if let Some(index)=cluster_clicked {
            self.core.switch_cluster(index);self.sync_cluster_context();
        } else if let Some(index) = clicked {
            self.edit_layer = None;
            self.core.switch_group(index);
            self.sync_from_profile();
        }
        if let Some(layer) = layer_clicked {
            self.edit_layer = if self.edit_layer == Some(layer) {
                None
            } else {
                Some(layer)
            };
            self.sync_from_profile();
        }
        // The press is over (released anywhere): forget it.
        if !ui.input(|i| i.pointer.primary_down()) {
            self.layer_press = None;
        }
    }

    /// Floating preview of a layer's twelve side-button mappings while its
    /// chip is held. It never changes the edit target or fires anything.
    fn layer_peek_panel(&mut self, ui: &mut egui::Ui, layer: usize, anchor: egui::Rect) {
        let screen = ui.ctx().input(|i| i.raw.screen_rect.unwrap_or(i.content_rect()));
        let width = 380.0_f32.min(screen.width() - 24.0);
        let mut pos = anchor.left_bottom() + Vec2::new(0.0, 7.0);
        pos.x = pos
            .x
            .min(screen.right() - width - 12.0)
            .max(screen.left() + 12.0);
        let group = self
            .core
            .profile()
            .group(self.core.active_group())
            .name
            .clone();
        egui::Area::new(egui::Id::unique("layer_peek"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .interactable(false)
            .show(ui.ctx(), |ui| {
                Frame::NONE
                    .fill(pal().surface)
                    .stroke(Stroke::new(1.0, pal().accent))
                    .corner_radius(12.0)
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(width);
                        ui.horizontal(|ui| {
                            section_label(ui, &format!("Layer {} preview · {group}", layer + 1));
                            ui.label(
                                RichText::new("hold to peek · release to dismiss")
                                    .size(10.5)
                                    .color(pal().muted),
                            );
                        });
                        ui.add_space(2.0);
                        ui.horizontal_wrapped(|ui| {
                            for index in 0..crate::profile::GROUP_BINDING_COUNT {
                                let (text, fg) = match self.core.layer_action(layer, index) {
                                    Some(action) => (
                                        format!("B{}  {}", index + 1, self.action_label(&action)),
                                        pal().ink,
                                    ),
                                    None => (format!("B{}  open", index + 1), pal().muted),
                                };
                                let response = Frame::NONE
                                    .fill(pal().surface_alt)
                                    .corner_radius(6.0)
                                    .inner_margin(Margin::symmetric(7, 3))
                                    .show(ui, |ui| {
                                        ui.label(RichText::new(text).size(10.5).color(fg));
                                    })
                                    .response;
                                self.layout.peek_rows.push(response.rect);
                            }
                        });
                    });
            });
    }

    fn groups_panel(&mut self, ui: &mut egui::Ui) {
        let active = self.core.active_group();
        let names: Vec<String> = (0..self.core.profile().groups.len())
            .map(|index| self.core.profile().group(index).name.clone())
            .collect();
        let mut clicked = None;
        let mut color_changed = None;
        let mut cluster_clicked=None;
        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_label(ui, "Manage groups");
                cluster_clicked=self.cluster_picker(ui);
                if ui.add_enabled(names.len()<MAX_GROUPS,egui::Button::new("+ Add group")).clicked(){ match self.core.add_group(){ Ok(index)=>{ self.core.switch_group(index);self.sync_from_profile(); },Err(e)=>self.set_status(false,e) } }
                ui.label(
                    RichText::new("side zone only · logo preserved")
                        .size(10.5)
                        .color(pal().muted),
                );
            });
            for index in 0..names.len() {
                ui.horizontal(|ui| {
                    let is_active = index == active;
                    if ui
                        .selectable_label(
                            is_active,
                            RichText::new(format!("{}  {}", index + 1, names[index]))
                                .strong()
                                .color(if is_active { pal().primary } else { pal().ink }),
                        )
                        .clicked()
                    {
                        clicked = Some(index);
                    }
                    if ui.color_edit_button_srgb(&mut self.group_rgb[index]).changed() {
                        color_changed = Some(index);
                    }
                    ui.monospace(Rgb::from_array(self.group_rgb[index]).hex());
                    if ui.small_button("Rename").clicked(){ self.group_rename_target=Some(index); self.group_rename_draft=names[index].clone(); }
                    if is_active {
                        ui.label(
                            RichText::new("ACTIVE")
                                .strong()
                                .size(10.5)
                                .color(pal().accent_dark),
                        );
                    }
                });
            }
            if let Some(index)=self.group_rename_target {
                ui.horizontal(|ui| { ui.label("Group name"); ui.text_edit_singleline(&mut self.group_rename_draft); if ui.button("Save name").clicked(){ match self.core.rename_group(index,&self.group_rename_draft){ Ok(())=>{self.group_rename_target=None;self.set_status(true,"Group renamed");},Err(e)=>self.set_status(false,e) } } if ui.small_button("Cancel").clicked(){self.group_rename_target=None;} });
            }
        });
        if let Some(index)=cluster_clicked {self.core.switch_cluster(index);self.sync_cluster_context();return;}
        if let Some(index) = clicked {
            self.core.switch_group(index);
            self.sync_from_profile();
        }
        if let Some(index) = color_changed {
            let color = Rgb::from_array(self.group_rgb[index]);
            self.core.set_group_color(index, color);
            if index == self.core.active_group() {
                self.side_rgb = color.to_array();
                self.sync_requested_lighting();
            }
        }
    }

    fn mouse_panel(&mut self, ui: &mut egui::Ui, now: Duration) {
        card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                mouse_glyph(ui,pal().surface_alt,pal().accent,pal().muted);
                ui.vertical(|ui| {
                    ui.label(RichText::new("Button mapping").strong().size(16.0).color(pal().ink));
                    ui.label(RichText::new("Select a button to edit.").size(11.5).color(pal().muted));
                });
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    self.dpi_tile(ui,now);
                    ui.label(RichText::new("Tap/hold + B1–B12 · triple tap: cluster").size(10.5).color(pal().muted));
                });
            });
            ui.add_space(2.0);
            ui.horizontal_wrapped(|ui| {
                section_label(ui, "View");
                for (slot, (view, label)) in
                    [(MappingView::Grid, "Grid"), (MappingView::List, "List")]
                        .into_iter()
                        .enumerate()
                {
                    let response = ui.selectable_label(self.mapping_view == view, label);
                    self.layout.view_buttons[slot] = Some(response.rect);
                    if response.clicked() {
                        self.mapping_view = view;
                    }
                }
            });
            ui.add_space(6.0);
            match self.mapping_view {
                MappingView::Grid => {
                    let spacing = ui.spacing().item_spacing.x;
                    let tile_width = ((ui.available_width() - spacing * 2.0) / 3.0).floor();
                    for row in 0..4 {
                        ui.horizontal(|ui| {
                            for col in 0..3 {
                                self.side_tile(ui, row * 3 + col, tile_width, now);
                            }
                        });
                    }
                }
                MappingView::List => self.binding_list(ui, now),
            }
            self.activity_strip(ui);
        });
    }

    /// Audit view: every control in this context as one row, with filters.
    fn binding_list(&mut self, ui: &mut egui::Ui, now: Duration) {
        ui.horizontal_wrapped(|ui| {
            section_label(ui, "Filter");
            for (slot, filter) in ListFilter::ALL.into_iter().enumerate() {
                let count = (0..CONTROL_COUNT)
                    .filter(|index| {
                        filter.matches(self.mapping(*index).is_some(), self.has_conflict(*index))
                    })
                    .count();
                let response = ui.selectable_label(
                    self.list_filter == filter,
                    format!("{} {count}", filter.label()),
                );
                self.layout.filter_buttons[slot] = Some(response.rect);
                if response.clicked() {
                    self.list_filter = filter;
                }
            }
        });
        ui.add_space(4.0);
        let width = ui.available_width();
        let mut open = None;
        for index in 0..CONTROL_COUNT {
            let action = if self.core.profile().cycle_control == Some(index) { self.core.resolution(index).result } else { self.mapping(index) };
            let bound = action.is_some();
            let conflict = self.has_conflict(index);
            if !self.list_filter.matches(bound, conflict) {
                continue;
            }
            let held = self.core.held()[index];
            let tap = recent(&self.core, index, now);
            let selected = self.selected_control == Some(index);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 26.0), Sense::hover());
            let response = ui.interact(
                rect,
                egui::Id::unique(("binding_row", index)),
                Sense::click(),
            );
            let hovered = response.hovered();
            let fill = if held {
                pal().accent
            } else if selected || hovered {
                pal().surface_alt
            } else {
                pal().panel
            };
            let painter = ui.painter();
            painter.rect_filled(rect, 6.0, fill);
            painter.rect_stroke(
                rect,
                6.0,
                if selected {
                    Stroke::new(1.5, pal().primary)
                } else {
                    Stroke::new(1.0, pal().surface_alt)
                },
                StrokeKind::Inside,
            );
            let ink = if held { pal().on_accent } else { pal().ink };
            painter.text(
                rect.left_center() + Vec2::new(8.0, 0.0),
                Align2::LEFT_CENTER,
                control_label(index),
                FontId::proportional(11.5),
                ink,
            );
            let text = if self.core.profile().cycle_control == Some(index) { "Switch groups".into() } else { action
                .as_ref()
                .map(|action| match action { Action::Launch(argv) => crate::soundboard::named_label(argv,&self.soundboard_names).unwrap_or_else(|| action.to_string()), _ => action.to_string() })
                .unwrap_or_else(|| "unassigned".to_string()) };
            let mut job = egui::text::LayoutJob::simple_singleline(
                text,
                FontId::monospace(10.0),
                if held {
                    pal().on_accent.gamma_multiply(0.8)
                } else if bound {
                    pal().muted
                } else {
                    pal().text_dim
                },
            );
            job.wrap = egui::text::TextWrapping {
                max_width: (rect.width() - 170.0).max(40.0),
                max_rows: 1,
                break_anywhere: true,
                overflow_character: Some('…'),
            };
            let galley = painter.layout_job(job);
            painter.galley(
                rect.left_center() + Vec2::new(46.0, -galley.size().y * 0.5),
                galley,
                ink,
            );
            let mut badges = Vec::new();
            if held {
                badges.push("HELD");
            } else if tap {
                badges.push("TAP");
            }
            if conflict {
                badges.push("DUP");
            }
            let mut right = rect.right_center() - Vec2::new(8.0, 0.0);
            for badge in badges.into_iter().rev() {
                let color = match badge {
                    "DUP" => pal().error,
                    "HELD" => pal().on_accent,
                    _ => pal().primary,
                };
                let galley = painter.layout_no_wrap(
                    badge.to_string(),
                    FontId::monospace(9.0),
                    color,
                );
                right.x -= galley.size().x;
                painter.galley(right - Vec2::new(0.0, galley.size().y * 0.5), galley, color);
                right.x -= 6.0;
            }
            self.layout.list_rows[index] = Some(rect);
            if response.clicked() {
                open = Some(index);
            }
        }
        if let Some(index) = open {
            self.select_control(index);
        }
    }

    /// A compact summary of the current context and the last few events, so
    /// the wide mapping column has something useful under the grid.
    fn activity_strip(&mut self, ui: &mut egui::Ui) {
        let bound = (0..CONTROL_COUNT)
            .filter(|index| self.mapping(*index).is_some())
            .count();
        let conflicts = (0..CONTROL_COUNT)
            .filter(|index| self.has_conflict(*index))
            .count();
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            section_label(ui, "This context");
            tag(ui, &format!("{bound} bound"), pal().accent);
            tag(ui, &format!("{} open", CONTROL_COUNT - bound), pal().muted);
            if conflicts > 0 {
                tag(ui, &format!("{conflicts} conflicts"), pal().error);
            }
        });
        ui.add_space(4.0);
        egui::CollapsingHeader::new("Recent activity").default_open(false).show(ui,|ui| {
        let mut all: Vec<crate::runtime::UiEvent> =
            self.core.events().cloned().collect();
        all.reverse();
        let events: Vec<(String, crate::runtime::EventKind, String)> = all
            .into_iter()
            .take(4)
            .map(|event| {
                (
                    format!("{:>6.1}s", event.at.as_secs_f32()),
                    event.kind,
                    event.text,
                )
            })
            .collect();
        if events.is_empty() {
            ui.label(RichText::new("Nothing yet.").size(11.0).color(pal().muted));
        }
        for (at, kind, text) in events {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(at)
                        .monospace()
                        .size(10.0)
                        .color(pal().muted),
                );
                ui.label(
                    RichText::new(format!("{kind:?}"))
                        .strong()
                        .size(10.0)
                        .color(kind_color(kind)),
                );
                ui.add(egui::Label::new(RichText::new(text).size(10.5).color(pal().text_dim)).wrap());
            });
        }
        });
    }

    fn side_tile(&mut self, ui: &mut egui::Ui, index: usize, width: f32, now: Duration) {
        let held = self.core.held()[index];
        let tap = recent(&self.core, index, now);
        let selected = self.selected_control == Some(index);
        let conflict = self.has_conflict(index);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, TILE_HEIGHT), Sense::hover());
        // A stable id per tile makes arrow-key focus navigation possible.
        // While the modal editor is open the grid is inert, so a click that
        // visually lands on the popup can never be claimed by a tile behind it.
        let sense = if self.editor_open {
            Sense::hover()
        } else {
            Sense::click()
        };
        let response = ui.interact(rect, egui::Id::unique(("side_tile", index)), sense);
        let context = match self.edit_layer {
            Some(layer) => format!("Layer {}", layer + 1),
            None => format!("Group {}", self.core.active_group() + 1),
        };
        let mapping = if self.core.profile().cycle_control == Some(index) { "Switch groups (global override)".into() } else { self.mapping_string(index) };
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::Button,
                true,
                selected,
                format!(
                    "{} · {} · {}",
                    control_label(index),
                    self.tile_label(index),
                    context
                ),
            )
        });
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let hovered = response.hovered();
        let fill = if held {
            pal().accent
        } else if selected || hovered {
            pal().surface_alt
        } else {
            pal().panel
        };
        let text_color = if held { pal().on_accent } else { pal().ink };
        let chord_color = if held {
            pal().on_accent.gamma_multiply(0.78)
        } else {
            pal().muted
        };
        let border = if selected {
            Stroke::new(2.0, pal().primary)
        } else if held {
            Stroke::new(1.0, pal().accent)
        } else if hovered {
            Stroke::new(1.0, pal().muted)
        } else {
            Stroke::new(1.0, pal().surface_alt)
        };
        let painter = ui.painter();
        painter.rect_filled(rect, 7.0, fill);
        painter.rect_stroke(rect, 7.0, border, StrokeKind::Inside);
        if response.has_focus() {
            painter.rect_stroke(
                rect.shrink(2.0),
                9.0,
                Stroke::new(2.0, pal().accent),
                StrokeKind::Inside,
            );
        }
        painter.text(
            rect.left_top() + Vec2::new(10.0, 8.0),
            Align2::LEFT_TOP,
            format!("B{}", index + 1),
            FontId::proportional(13.0),
            text_color,
        );
        let badge = if held {
            Some("HELD")
        } else if tap {
            Some("TAP")
        } else {
            None
        };
        if let Some(badge) = badge {
            painter.text(
                rect.right_top() + Vec2::new(-10.0, 8.0),
                Align2::RIGHT_TOP,
                badge,
                FontId::monospace(9.5),
                if held { pal().on_accent } else { pal().primary },
            );
        }
        if conflict {
            painter.circle_filled(rect.right_bottom() + Vec2::new(-9.0, -9.0), 3.0, pal().error);
        }
        let chord = self.tile_label(index);
        let mut job = egui::text::LayoutJob::simple_singleline(
            chord.clone(),
            FontId::proportional(11.5),
            chord_color,
        );
        job.wrap = egui::text::TextWrapping {
            max_width: rect.width() - 20.0,
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        };
        let galley = painter.layout_job(job);
        painter.galley(rect.left_top() + Vec2::new(10.0, 26.0), galley, chord_color);
        if response.clicked() {
            self.select_control(index);
        }
        // Keyboard path: Enter/Space select, arrows walk the 3x4 grid.
        if response.has_focus() {
            let (enter, space, left, right, up, down) = ui.input(|input| {
                (
                    input.key_pressed(egui::Key::Enter),
                    input.key_pressed(egui::Key::Space),
                    input.key_pressed(egui::Key::ArrowLeft),
                    input.key_pressed(egui::Key::ArrowRight),
                    input.key_pressed(egui::Key::ArrowUp),
                    input.key_pressed(egui::Key::ArrowDown),
                )
            });
            if enter || space {
                self.select_control(index);
            }
            let target = if left && index % 3 > 0 {
                Some(index - 1)
            } else if right && index % 3 < 2 {
                Some(index + 1)
            } else if up && index >= 3 {
                Some(index - 3)
            } else if down && index + 3 < crate::SIDE_BUTTON_COUNT {
                Some(index + 3)
            } else {
                None
            };
            if let Some(target) = target {
                ui.memory_mut(|memory| {
                    memory.request_focus(egui::Id::unique(("side_tile", target)));
                });
            }
        }
        response
            .clone()
            .on_hover_text(format!(
                "B{} · {}\n{}\n{}{}",
                index + 1,
                context,
                chord,
                if mapping.is_empty() {
                    "Unassigned"
                } else {
                    &mapping
                },
                if conflict { "\n⚠ duplicate binding in this context" } else { "" }
            ))
            .context_menu(|ui| {
                if ui.button("Edit this button").clicked() {
                    self.select_control(index);
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(!mapping.is_empty(), egui::Button::new("Copy"))
                    .clicked()
                {
                    self.copied = self.mapping(index);
                    ui.close();
                }
                if ui
                    .add_enabled(self.copied.is_some(), egui::Button::new("Paste"))
                    .clicked()
                {
                    if let Some(action) = self.copied.clone() {
                        self.apply_action(index, Some(action));
                    }
                    ui.close();
                }
                ui.separator();
                if ui.button("Disable").clicked() {
                    self.apply_action(index, Some(Action::Disabled));
                    ui.close();
                }
                if ui.button("Pass through").clicked() {
                    self.apply_action(index, Some(Action::Passthrough));
                    ui.close();
                }
                if ui.button("Clear").clicked() {
                    self.apply_action(index, None);
                    ui.close();
                }
                ui.separator();
                if ui
                    .add_enabled(!self.undo.is_empty(), egui::Button::new("Undo"))
                    .clicked()
                {
                    self.undo_edit();
                    ui.close();
                }
            });
        self.layout.tiles[index] = Some(rect);
    }

    fn dpi_tile(&mut self, ui: &mut egui::Ui, now: Duration) {
        let index = DPI_CONTROL;
        let held = self.core.held()[index];
        let tap = recent(&self.core, index, now);
        let selected = self.selected_control == Some(index);
        let width = ui.available_width().min(230.0).max(150.0);
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 36.0), Sense::hover());
        let sense = if self.editor_open {
            Sense::hover()
        } else {
            Sense::click()
        };
        let response = ui.interact(rect, egui::Id::unique("dpi_tile"), sense);
        response.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::Button,
                true,
                selected,
                format!("DPI · {}", self.tile_label(index)),
            )
        });
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let hovered = response.hovered();
        let fill = if held {
            pal().accent
        } else if selected || hovered {
            pal().surface_alt
        } else {
            pal().panel
        };
        let painter = ui.painter();
        painter.rect_filled(rect, 10.0, fill);
        painter.rect_stroke(
            rect,
            10.0,
            if selected {
                Stroke::new(2.0, pal().primary)
            } else {
                Stroke::new(1.0, pal().surface_alt)
            },
            StrokeKind::Inside,
        );
        let text_color = if held { pal().on_accent } else { pal().ink };
        painter.text(
            rect.left_center() + Vec2::new(10.0, 0.0),
            Align2::LEFT_CENTER,
            "DPI",
            FontId::proportional(12.0),
            text_color,
        );
        let mapping = if self.core.profile().cycle_control == Some(index) {
            "Switch groups".to_string()
        } else {
            self.tile_label(index)
        };
        let mapping_color = if held {
            pal().on_accent.gamma_multiply(0.75)
        } else {
            pal().muted
        };
        let mut job = egui::text::LayoutJob::simple_singleline(
            if mapping.is_empty() {
                "Optional".to_string()
            } else {
                mapping
            },
            FontId::monospace(10.0),
            mapping_color,
        );
        job.wrap = egui::text::TextWrapping {
            max_width: (rect.width() - 55.0).max(20.0),
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        };
        let galley = painter.layout_job(job);
        painter.galley(
            rect.right_center() - Vec2::new(10.0 + galley.size().x, galley.size().y * 0.5),
            galley,
            mapping_color,
        );
        if let Some(fraction) = self.core.dpi_hold_fraction(now) {
            {
                let track = egui::Rect::from_min_max(
                    rect.left_bottom() + Vec2::new(8.0, -6.0),
                    rect.right_bottom() + Vec2::new(-8.0, -3.0),
                );
                painter.rect_filled(track, 1.5, pal().surface_alt);
                let filled = egui::Rect::from_min_size(
                    track.min,
                    Vec2::new(track.width() * fraction, track.height()),
                );
                painter.rect_filled(filled, 1.5, pal().primary);
            }
        }
        if tap {
            painter.circle_filled(rect.left_bottom() + Vec2::new(10.0, -10.0), 2.5, pal().primary);
        }
        if response.has_focus() {
            let activate = ui.input(|input| {
                input.key_pressed(egui::Key::Enter) || input.key_pressed(egui::Key::Space)
            });
            if activate {
                self.select_control(index);
            }
            let painter = ui.painter();
            painter.rect_stroke(
                rect.shrink(2.0),
                8.0,
                Stroke::new(2.0, pal().accent),
                StrokeKind::Inside,
            );
        }
        if response.clicked() {
            self.select_control(index);
        }
        response.clone().on_hover_text(
            "DPI · tap to arm for 3 seconds, or hold and press B1–B12. Hold DPI alone 3 seconds to show group. Tap again to cancel; three rapid taps cycle clusters.",
        );
        self.layout.tiles[index] = Some(rect);
    }

    fn write_mapping(&mut self, layer: Option<usize>, index: usize, action: Option<Action>) {
        match layer {
            Some(layer) if index < crate::profile::GROUP_BINDING_COUNT => {
                self.core.set_layer_action(layer, index, action);
            }
            _ => self.core.set_action(index, action),
        }
    }

    fn action_in(&self, layer: Option<usize>, index: usize) -> Option<Action> {
        match layer {
            Some(layer) if index < crate::profile::GROUP_BINDING_COUNT => {
                self.core.layer_action(layer, index)
            }
            _ => self.core.action(index),
        }
    }

    /// Commit an action for one control in an explicit context. Every caller
    /// goes through here, so undo, redo and the editor draft stay consistent.
    fn apply_action_in(&mut self, layer: Option<usize>, index: usize, action: Option<Action>) {
        let previous = self.action_in(layer, index);
        self.undo.push((layer, index, previous));
        if self.undo.len() > 50 {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.write_mapping(layer, index, action);
        if self.selected_control == Some(index) && self.edit_layer == layer {
            self.editor_input = self.mapping_string(index);
        }
    }

    fn apply_action(&mut self, index: usize, action: Option<Action>) {
        let layer = self.edit_layer;
        self.apply_action_in(layer, index, action);
    }

    /// Parse the editor text and commit it, reporting the result the same way
    /// for the Apply button, the Enter key and the quick actions.
    fn commit_editor(&mut self, index: usize) {
        if self.editor_input.trim().is_empty() {
            // One commit path: an empty draft means "clear this slot".
            self.apply_action(index, None);
            self.editor_error = None;
            self.set_status(true, format!("{} cleared", control_label(index)));
            return;
        }
        match Action::parse(&self.editor_input) {
            Ok(action) => {
                self.apply_action(index, Some(action.clone()));
                self.editor_input = action.to_string();
                self.editor_error = None;
                self.remember_action(&action.to_string());
                let bound = self.mapping_string(index);
                if self.core.output_enabled() {
                    self.set_status(
                        true,
                        format!("{bound} bound to {}", control_label(index)),
                    );
                } else {
                    self.set_status(
                        false,
                        format!(
                            "{bound} bound to {} - key output is OFF",
                            control_label(index)
                        ),
                    );
                }
            }
            Err(e) => self.editor_error = Some(e.to_string()),
        }
    }

    fn undo_edit(&mut self) {
        let Some((layer, index, previous)) = self.undo.pop() else {
            return;
        };
        let current = self.action_in(layer, index);
        self.redo.push((layer, index, current));
        self.write_mapping(layer, index, previous);
        self.edit_layer = layer;
        self.selected_control = Some(index);
        self.editor_input = self.mapping_string(index);
    }

    fn redo_edit(&mut self) {
        let Some((layer, index, next)) = self.redo.pop() else {
            return;
        };
        let current = self.action_in(layer, index);
        self.undo.push((layer, index, current));
        self.write_mapping(layer, index, next);
        self.edit_layer = layer;
        self.selected_control = Some(index);
        self.editor_input = self.mapping_string(index);
    }

    /// The full action chooser shown inside the editor popup: a search field,
    /// Quick actions, then every other action grouped by what it does.
    fn action_picker_view(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new("← Button editor").size(11.5).color(pal().ink),
                    )
                    .fill(pal().surface_alt)
                    .corner_radius(8.0),
                )
                .clicked()
            {
                self.picker_open = false;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("×").size(18.0).color(pal().muted))
                            .fill(Color32::TRANSPARENT)
                            .corner_radius(8.0),
                    )
                    .clicked()
                {
                    self.picker_open = false;
                }
            });
        });
        ui.add_space(8.0);
        ui.label(
            RichText::new("Action library")
                .strong()
                .size(10.5)
                .color(pal().accent),
        );
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Choose an action")
                    .strong()
                    .size(20.0)
                    .color(pal().ink),
            );
            if let Some(index) = self.selected_control {
                tag(ui, &format!("for {}", control_label(index)), pal().primary);
            }
        });
        ui.label(
            RichText::new("Quick picks first, then everything grouped by what it does.")
                .size(11.0)
                .color(pal().muted),
        );
        ui.add_space(6.0);
        Frame::NONE
            .fill(pal().panel)
            .stroke(Stroke::new(1.0, pal().surface_alt))
            .corner_radius(10.0)
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Find").size(11.0).color(pal().muted));
                    ui.add(
                        TextEdit::singleline(&mut self.action_search)
                            .hint_text("media, layer, ctrl+f13…")
                            .desired_width((ui.available_width() - 8.0).max(120.0)),
                    );
                    if !self.action_search.is_empty() && ui.button("×").clicked() {
                        self.action_search.clear();
                    }
                });
            });
        ui.add_space(4.0);

        let needle = self.action_search.trim().to_ascii_lowercase();
        let matches = |text: &str| {
            needle.is_empty() || text.to_ascii_lowercase().contains(&needle)
        };
        let pinned = self.pinned_actions.clone();
        let recents = self.recent_actions.clone();
        let mut chosen = None;
        Frame::NONE
            .fill(pal().panel)
            .stroke(Stroke::new(1.0, pal().surface_alt))
            .corner_radius(12.0)
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("action_picker_scroll")
                    .auto_shrink([false, false])
                    .min_scrolled_height(440.0)
                    .max_height(440.0)
                    .show(ui, |ui| {
                if needle.is_empty() {
                    section_label(ui, "Quick actions");
                    ui.horizontal_wrapped(|ui| {
                        for (slot, (label, value)) in QUICK_ACTIONS.iter().enumerate() {
                            let response = ui.add(
                                egui::Button::new(RichText::new(*label).size(11.0))
                                    .fill(pal().surface_alt)
                                    .corner_radius(7.0),
                            );
                            self.layout.picker_quick[slot] = Some(response.rect);
                            if response.clicked() {
                                chosen = Some(value.to_string());
                            }
                        }
                        let browse = ui.add(
                            egui::Button::new(
                                RichText::new("Browse apps…")
                                    .strong()
                                    .size(11.0)
                                    .color(pal().on_accent),
                            )
                            .fill(pal().primary)
                            .corner_radius(7.0),
                        );
                        self.layout.apps_button = Some(browse.rect);
                        if browse.clicked() {
                            self.open_app_library();
                        }
                    });
                    ui.add_space(6.0);
                }
                if needle.is_empty() && !pinned.is_empty() {
                    section_label(ui, "Pinned");
                    ui.horizontal_wrapped(|ui| {
                        for item in &pinned {
                            let button = egui::Button::new(
                                RichText::new(format!("★ {item}"))
                                    .size(11.0)
                                    .color(pal().ink),
                            )
                            .fill(pal().primary_dark)
                            .corner_radius(7.0);
                            let response = ui.add(button);
                            self.layout.picker_pinned.push(response.rect);
                            if response.clicked() {
                                chosen = Some(item.clone());
                            }
                            response.context_menu(|ui| {
                                if ui.button("Unpin").clicked() {
                                    self.toggle_pin(item);
                                    ui.close();
                                }
                            });
                        }
                    });
                    ui.add_space(6.0);
                }
                if needle.is_empty() && !recents.is_empty() {
                    section_label(ui, "Recent");
                    ui.horizontal_wrapped(|ui| {
                        for item in &recents {
                            let button = egui::Button::new(
                                RichText::new(item).size(11.0).color(pal().ink),
                            )
                            .fill(pal().surface_alt)
                            .corner_radius(7.0);
                            let response = ui.add(button);
                            self.layout.picker_recent.push(response.rect);
                            if response.clicked() {
                                chosen = Some(item.clone());
                            }
                        }
                    });
                    ui.add_space(6.0);
                }
                for (category, items) in ACTION_PRESETS {
                    let filtered: Vec<&str> = items
                        .iter()
                        .copied()
                        .filter(|item| matches(item) || matches(category))
                        .collect();
                    if filtered.is_empty() {
                        continue;
                    }
                    ui.add_space(4.0);
                    section_label(ui, category);
                    ui.horizontal_wrapped(|ui| {
                        for item in filtered {
                            let current = self.editor_input == item;
                            let button = egui::Button::new(
                                RichText::new(item)
                                    .size(11.0)
                                    .color(if current {
                                        pal().on_accent
                                    } else {
                                        pal().ink
                                    }),
                            )
                            .fill(if current {
                                pal().accent
                            } else {
                                pal().surface_alt
                            })
                            .corner_radius(7.0);
                            let is_pinned = self.pinned_actions.iter().any(|pin| pin == item);
                            let response = ui
                                .add(button)
                                .on_hover_text("Click to choose · right-click to pin");
                            if response.clicked() {
                                chosen = Some(item.to_string());
                            }
                            response.context_menu(|ui| {
                                let label = if is_pinned {
                                    "Unpin from library"
                                } else {
                                    "Pin to library"
                                };
                                if ui.button(label).clicked() {
                                    self.toggle_pin(item);
                                    ui.close();
                                }
                            });
                        }
                    });
                }
            });
            });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let count: usize = ACTION_PRESETS.iter().map(|(_, items)| items.len()).sum();
            ui.label(
                RichText::new(format!(
                    "{count} actions · {} groups",
                    ACTION_PRESETS.len()
                ))
                .size(10.0)
                .color(pal().muted),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Back to button editor").size(11.0),
                        )
                        .fill(pal().surface_alt)
                        .corner_radius(8.0),
                    )
                    .clicked()
                {
                    self.picker_open = false;
                }
            });
        });
        if let Some(text) = chosen {
            self.remember_action(&text);
            self.editor_input = text;
            self.picker_open = false;
        }
    }

    fn open_app_library(&mut self) {
        if self.app_catalog.is_none() {
            self.app_catalog = Some(AppCatalog::scan());
        }
        self.apps_open = true;
        self.app_search.clear();
    }

    /// Installed applications grouped by category, in the same visual
    /// language as the action library. Choosing one fills the editor with
    /// `Launch:` plus the exact argv; Apply still commits it.
    fn app_library_view(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui
                .add(
                    egui::Button::new(
                        RichText::new("← Action library").size(11.5).color(pal().ink),
                    )
                    .fill(pal().surface_alt)
                    .corner_radius(8.0),
                )
                .clicked()
            {
                self.apps_open = false;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("×").size(18.0).color(pal().muted))
                            .fill(Color32::TRANSPARENT)
                            .corner_radius(8.0),
                    )
                    .clicked()
                {
                    self.apps_open = false;
                    self.picker_open = false;
                    self.editor_open = false;
                }
            });
        });
        ui.add_space(8.0);
        section_label(ui, "App library");
        ui.horizontal(|ui| {
            ui.label(
                RichText::new("Choose an application")
                    .strong()
                    .size(20.0)
                    .color(pal().ink),
            );
            if let Some(index) = self.selected_control {
                tag(ui, &format!("for {}", control_label(index)), pal().primary);
            }
        });
        ui.label(
            RichText::new(
                "Launches the exact command shown, with no shell. Choose an app, then Apply.",
            )
            .size(11.0)
            .color(pal().muted),
        );
        ui.add_space(6.0);
        Frame::NONE
            .fill(pal().panel)
            .stroke(Stroke::new(1.0, pal().surface_alt))
            .corner_radius(10.0)
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Find").size(11.0).color(pal().muted));
                    let search = ui.add(
                        TextEdit::singleline(&mut self.app_search)
                            .hint_text("browser, editor, steam…")
                            .desired_width(ui.available_width().min(420.0)),
                    );
                    self.layout.app_search = Some(search.rect);
                    if !self.app_search.is_empty() && ui.button("×").clicked() {
                        self.app_search.clear();
                    }
                });
            });
        ui.add_space(4.0);

        let catalog = self.app_catalog.clone().unwrap_or_default();
        let matches = catalog.search(&self.app_search);
        let mut chosen: Option<AppEntry> = None;
        Frame::NONE
            .fill(pal().panel)
            .stroke(Stroke::new(1.0, pal().surface_alt))
            .corner_radius(12.0)
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                ScrollArea::vertical()
                    .id_salt("app_library_scroll")
                    .auto_shrink([false, false])
                    .min_scrolled_height(440.0)
                    .max_height(440.0)
                    .show(ui, |ui| {
                        if matches.is_empty() {
                            ui.label(
                                RichText::new("No installed applications matched.")
                                    .size(11.0)
                                    .color(pal().muted),
                            );
                        }
                        for category in AppCategory::ALL {
                            let items: Vec<&AppEntry> = matches
                                .iter()
                                .copied()
                                .filter(|entry| entry.category == category)
                                .collect();
                            if items.is_empty() {
                                continue;
                            }
                            ui.add_space(4.0);
                            section_label(ui, category.label());
                            for entry in items {
                                if let Some(entry) = self.app_row(ui, entry) {
                                    chosen = Some(entry);
                                }
                            }
                        }
                    });
            });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "{} installed · exact argv, no shell",
                    matches.len()
                ))
                .size(10.0)
                .color(pal().muted),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(RichText::new("Back to action library").size(11.0))
                            .fill(pal().surface_alt)
                            .corner_radius(8.0),
                    )
                    .clicked()
                {
                    self.apps_open = false;
                }
            });
        });
        if let Some(entry) = chosen {
            self.editor_input = entry.launch_text();
            self.apps_open = false;
            self.picker_open = false;
            self.editor_error = None;
        }
    }

    /// One row of the app library. Returns the entry when clicked.
    fn app_row(&mut self, ui: &mut egui::Ui, entry: &AppEntry) -> Option<AppEntry> {
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::hover());
        let response = ui.interact(
            rect,
            egui::Id::unique(("app_row", &entry.desktop_id)),
            Sense::click(),
        );
        let hovered = response.hovered();
        let painter = ui.painter();
        painter.rect_filled(
            rect,
            6.0,
            if hovered {
                pal().surface_alt
            } else {
                pal().panel
            },
        );
        let monogram = egui::Rect::from_min_size(
            rect.left_center() + Vec2::new(8.0, -9.0),
            Vec2::splat(18.0),
        );
        painter.rect_filled(monogram, 5.0, app_category_color(entry.category));
        painter.text(
            monogram.center(),
            Align2::CENTER_CENTER,
            entry.monogram().to_string(),
            FontId::proportional(10.0),
            pal().on_accent,
        );
        painter.text(
            rect.left_center() + Vec2::new(34.0, -6.0),
            Align2::LEFT_CENTER,
            &entry.name,
            FontId::proportional(12.0),
            pal().ink,
        );
        let subtitle = if entry.generic_name.is_empty() {
            entry.comment.clone()
        } else {
            entry.generic_name.clone()
        };
        if !subtitle.is_empty() {
            painter.text(
                rect.left_center() + Vec2::new(34.0, 7.0),
                Align2::LEFT_CENTER,
                subtitle,
                FontId::proportional(9.5),
                pal().muted,
            );
        }
        let mut job = egui::text::LayoutJob::simple_singleline(
            entry.argv.join(" "),
            FontId::monospace(9.0),
            pal().text_dim,
        );
        job.wrap = egui::text::TextWrapping {
            max_width: (width * 0.38).max(60.0),
            max_rows: 1,
            break_anywhere: true,
            overflow_character: Some('…'),
        };
        let galley = painter.layout_job(job);
        painter.galley(
            rect.right_center() - Vec2::new(8.0 + galley.size().x, galley.size().y * 0.5),
            galley,
            pal().text_dim,
        );
        self.layout.app_rows.push(rect);
        response
            .on_hover_text(format!("{}\n{}", entry.name, entry.argv.join(" ")))
            .clicked()
            .then(|| entry.clone())
    }

    fn editor_panel(&mut self, ui: &mut egui::Ui) {
        if self.apps_open {
            self.app_library_view(ui);
            return;
        }
        ui.horizontal(|ui| {
            section_label(ui, "Button editor");
            if let Some(index) = self.selected_control {
                ui.label(RichText::new(control_label(index)).strong().size(17.0).color(pal().ink));
                let context = match self.edit_layer { Some(layer) => format!("Layer {}", layer + 1), None => format!("Group {}", self.core.active_group() + 1) };
                tag(ui, &context, pal().primary);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(egui::Button::new(RichText::new("×").size(18.0).color(pal().muted)).fill(Color32::TRANSPARENT).corner_radius(8.0)).clicked() {
                    self.editor_open = false; self.picker_open = false; self.apps_open = false;
                }
            });
        });
        ui.add_space(4.0);
        let Some(index) = self.selected_control else {
            ui.label(RichText::new("Select a button in the grid to edit it.").color(pal().muted));
            return;
        };
        if index == DPI_CONTROL {
            ui.label(RichText::new("DPI · dedicated group selector").strong().size(18.0).color(pal().ink));
            ui.add_space(8.0);
            ui.label("Tap DPI once, then press B1–B12 within three seconds. Or hold DPI and press a side button. Triple-tap to cycle clusters.");
            ui.label("Hold DPI alone for three seconds to show the current group. A second tap cancels selection; three rapid taps cycle clusters.");
            ui.label(RichText::new("DPI is reserved for these gestures. Side-button bindings remain editable.").color(pal().muted));
            return;
        }
        if self.capturing {
            if let Some(captured) = capture_chord(ui) {
                self.capturing = false;
                if !captured.is_empty() { self.editor_input = captured; self.editor_error = None; }
            }
        }

        let total_w = ui.available_width();
        let left_w = 250.0f32.min((total_w * 0.38).max(220.0));
        let gap = 10.0;
        let right_w = (total_w - left_w - gap).max(260.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(Vec2::new(left_w, ui.available_height().max(300.0)), Layout::top_down(Align::Min), |ui| { self.editor_left_column(ui, index); });
            ui.add_space(gap);
            ui.allocate_ui_with_layout(Vec2::new(right_w, ui.available_height().max(300.0)), Layout::top_down(Align::Min), |ui| { self.editor_right_column(ui, index); });
        });

        ui.add_space(6.0);
        ui.separator();
        ui.add_space(4.0);
        let parsed = Action::parse(&self.editor_input);
        ui.horizontal(|ui| {
            if ui.add(egui::Button::new(RichText::new("Clear").size(11.5)).fill(pal().surface_alt).corner_radius(8.0)).clicked() { self.editor_input.clear(); self.editor_error = None; }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let apply = ui.add_enabled(parsed.is_ok() || self.editor_input.trim().is_empty(), egui::Button::new(RichText::new("Apply").strong().color(pal().on_accent)).fill(pal().accent).corner_radius(8.0));
                self.layout.editor_apply = Some(apply.rect);
                self.layout.editor_apply_enabled = apply.enabled();
                if apply.clicked() { self.commit_editor(index); }
                if ui.add(egui::Button::new(RichText::new("Cancel").size(11.5)).fill(pal().surface_alt).corner_radius(8.0)).clicked() {
                    self.editor_input = self.mapping_string(index); self.editor_error = None; self.capturing = false; self.editor_open = false; self.picker_open = false;
                }
            });
        });
        if let Some(error) = &self.editor_error { ui.add_space(4.0); ui.label(RichText::new(error).color(pal().error).size(11.0)); }
    }

    fn editor_left_column(&mut self, ui: &mut egui::Ui, index: usize) {
        section_label(ui, "Context");
        let current_label = match self.edit_layer { Some(layer) => format!("Layer {} (L{})", layer + 1, layer + 1), None => format!("Group {} (G{})", self.core.active_group() + 1, self.core.active_group() + 1) };
        egui::ComboBox::from_id_salt("editor_context_combo").selected_text(RichText::new(current_label).size(11.5)).width(ui.available_width().min(180.0)).show_ui(ui, |ui| {
            for g in 0..self.core.profile().groups.len() { let selected = self.edit_layer.is_none() && self.core.active_group() == g; if ui.selectable_label(selected, format!("Group {} (G{})", g + 1, g + 1)).clicked() { self.edit_layer = None; self.core.switch_group(g); self.sync_from_profile(); } }
            ui.separator();
            for l in 0..LAYER_COUNT { let selected = self.edit_layer == Some(l); if ui.selectable_label(selected, format!("Layer {} (L{})", l + 1, l + 1)).clicked() { self.edit_layer = if self.edit_layer == Some(l) { None } else { Some(l) }; self.sync_from_profile(); } }
        });
        if let Some(layer) = self.core.active_layer() { ui.label(RichText::new(format!("L{} held now", layer + 1)).size(10.0).color(pal().accent)); }
        ui.horizontal_wrapped(|ui| {
            for g in 0..self.core.profile().groups.len() {
                let selected = self.edit_layer.is_none() && self.core.active_group() == g;
                let resp = ui.add(egui::Button::new(RichText::new(format!("G{}", g + 1)).size(10.0).color(if selected { pal().on_accent } else { pal().muted })).fill(if selected { pal().primary } else { pal().surface_alt }).corner_radius(6.0).min_size(Vec2::new(30.0, 20.0)));
                self.layout.group_buttons[g] = Some(resp.rect);
                if resp.clicked() { self.edit_layer = None; self.core.switch_group(g); self.sync_from_profile(); }
            }
            ui.separator();
            for l in 0..LAYER_COUNT {
                let selected = self.edit_layer == Some(l);
                let resp = ui.add(egui::Button::new(RichText::new(format!("L{}", l + 1)).size(10.0).color(if selected { pal().on_accent } else { pal().muted })).fill(if selected { pal().primary } else { pal().surface_alt }).corner_radius(6.0).min_size(Vec2::new(30.0, 20.0)));
                self.layout.layer_buttons[l] = Some(resp.rect);
                if resp.clicked() { self.edit_layer = if self.edit_layer == Some(l) { None } else { Some(l) }; self.sync_from_profile(); }
            }
        });
        ui.add_space(8.0);
        section_label(ui, "Button");
        egui::Grid::new("editor_button_grid").spacing(Vec2::new(4.0, 4.0)).show(ui, |ui| {
            for row in 0..3 {
                for col in 0..4 {
                    let b = row * 4 + col;
                    let selected = index == b;
                    let has = self.action_in(self.edit_layer, b).is_some();
                    let resp = ui.add(egui::Button::new(RichText::new(format!("B{}", b + 1)).size(11.0).strong().color(if selected { pal().on_accent } else { pal().ink })).fill(if selected { pal().primary } else if has { pal().surface_alt } else { pal().surface }).min_size(Vec2::new(48.0, 30.0)).corner_radius(7.0));
                    if resp.clicked() { self.select_control(b); }
                }
                ui.end_row();
            }
        });
        ui.add_space(4.0);
        let dpi_selected = index == DPI_CONTROL;
        let dpi_has = self.action_in(self.edit_layer, DPI_CONTROL).is_some();
        if ui.add(egui::Button::new(RichText::new("DPI").size(11.0).strong().color(if dpi_selected { pal().on_accent } else { pal().ink })).fill(if dpi_selected { pal().primary } else if dpi_has { pal().surface_alt } else { pal().surface }).min_size(Vec2::new(48.0, 28.0)).corner_radius(7.0)).clicked() { self.select_control(DPI_CONTROL); }
        ui.add_space(10.0);
        section_label(ui, "Current binding");
        let assigned = self.mapping_string(index);
        let assigned_label = self.tile_label(index);
        let cycle_override = self.core.profile().cycle_control == Some(index);
        Frame::NONE.fill(pal().surface_alt).corner_radius(8.0).inner_margin(Margin::same(8)).show(ui, |ui| {
            ui.label(RichText::new(control_label(index)).strong().size(12.0).color(pal().ink));
            if cycle_override { ui.label(RichText::new("Switch groups · global override").strong().color(pal().primary)); ui.label("Saved binding below is inactive until group cycling is changed in Settings."); }
            ui.label(RichText::new(if assigned.is_empty() { "Unassigned".to_string() } else { assigned_label.clone() }).size(12.0).color(if assigned.is_empty() { pal().muted } else { pal().primary })).on_hover_text(assigned.clone());
            let status = if !self.core.output_enabled() { "Key output is OFF (preview only)" } else { "Output enabled" };
            ui.label(RichText::new(status).size(9.5).color(if self.core.output_enabled() { pal().muted } else { pal().error }));
        });
    }

    fn editor_right_column(&mut self, ui: &mut egui::Ui, index: usize) {
        Frame::NONE.fill(pal().panel).stroke(Stroke::new(1.0, pal().surface_alt)).corner_radius(10.0).inner_margin(Margin::symmetric(10, 6)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Search").size(11.0).color(pal().muted));
                ui.add(TextEdit::singleline(&mut self.action_search).hint_text("media, ctrl+f13, macro…").desired_width(ui.available_width().min(420.0)));
                let browse = ui.add(egui::Button::new(RichText::new("Browse actions…").size(10.5)).fill(pal().surface_alt).corner_radius(7.0));
                self.layout.editor_browse = Some(browse.rect);
                if browse.clicked() { self.picker_open = true; self.editor_category = Some("Media"); }
                if !self.action_search.is_empty() && ui.small_button("×").clicked() { self.action_search.clear(); }
            });
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            section_label(ui, "Shortcuts");
            let cap = ui.add(egui::Button::new(RichText::new(if self.capturing { "Press keys…" } else { "Capture shortcut" }).size(10.5).color(if self.capturing { pal().primary } else { pal().ink })).fill(if self.capturing { pal().surface_alt } else { pal().surface }).stroke(if self.capturing { Stroke::new(1.0, pal().primary) } else { Stroke::NONE }).corner_radius(7.0));
            self.layout.editor_capture = Some(cap.rect);
            if cap.clicked() { self.capturing = !self.capturing; self.editor_error = None; }
            let apps = ui.add(egui::Button::new(RichText::new("Browse apps…").size(10.5)).fill(pal().surface_alt).corner_radius(7.0));
            self.layout.apps_button = Some(apps.rect);
            if apps.clicked() { self.open_app_library(); }
            if ui.small_button("Preview").clicked() {
                if self.editor_input.trim().is_empty() { self.editor_error = Some("nothing to preview; button is unassigned".into()); }
                else { match Action::parse(&self.editor_input) { Ok(a) => { self.core.preview_action(index, &a); self.editor_error = None; } Err(e) => self.editor_error = Some(e.to_string()) } }
            }
        });

        let needle = self.action_search.trim().to_ascii_lowercase();
        if needle.is_empty() {
            let pinned = self.pinned_actions.clone();
            let recents = self.recent_actions.clone();
            if !pinned.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Favorites:").size(10.0).color(pal().muted));
                    self.layout.picker_pinned.clear();
                    for item in &pinned {
                        let resp = ui.add(egui::Button::new(RichText::new(format!("★ {}", Action::parse(item).map(|a| self.action_label(&a)).unwrap_or_else(|_| item.clone()))).size(10.0)).fill(pal().primary_dark).corner_radius(7.0));
                        self.layout.picker_pinned.push(resp.rect);
                        if resp.clicked() { self.editor_input = item.clone(); self.editor_error = None; self.remember_action(item); }
                        resp.context_menu(|ui| { if ui.button("Unpin").clicked() { self.toggle_pin(item); ui.close(); } });
                    }
                });
            }
            if !recents.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Recent:").size(10.0).color(pal().muted));
                    self.layout.picker_recent.clear();
                    for item in &recents {
                        let label = Action::parse(item).map(|a| self.action_label(&a)).unwrap_or_else(|_| item.clone());
                        let resp = ui.add(egui::Button::new(RichText::new(label).size(10.0)).fill(pal().surface_alt).corner_radius(7.0));
                        self.layout.picker_recent.push(resp.rect);
                        if resp.clicked() { self.editor_input = item.clone(); self.editor_error = None; }
                    }
                });
            }
        }

        ui.add_space(4.0);
        let categories = ["Media", "Keyboard", "System", "Apps", "Soundboard", "Macros", "Clusters", "Advanced"];
        ui.horizontal_wrapped(|ui| {
            for cat in categories {
                let selected = self.editor_category == Some(cat) || (self.editor_category.is_none() && cat == "Media");
                let resp = ui.add(egui::Button::new(RichText::new(cat).size(10.5).color(if selected { pal().on_accent } else { pal().ink })).fill(if selected { pal().primary } else { pal().surface_alt }).corner_radius(7.0));
                if resp.clicked() { self.editor_category = Some(cat); if cat == "Soundboard" { self.refresh_soundboard_names(self.now(), true); } }
            }
        });
        if self.editor_category.is_none() { self.editor_category = Some("Media"); }
        let active_cat = self.editor_category.unwrap_or("Media");
        ui.add_space(4.0);
        Frame::NONE.fill(pal().panel).stroke(Stroke::new(1.0, pal().surface_alt)).corner_radius(10.0).inner_margin(Margin::same(8)).show(ui, |ui| {
            ScrollArea::vertical().id_salt("editor_picker_scroll").auto_shrink([false, false]).max_height(200.0).show(ui, |ui| {
                match active_cat {
                    "Apps" => { self.editor_apps_category(ui); }
                    "Soundboard" => { self.editor_soundboard_category(ui); }
                    "Macros" => { self.editor_macros_category(ui); }
                    "Clusters" => { self.editor_clusters_category(ui); }
                    "Advanced" => { self.editor_advanced_category(ui, index); }
                    _ => { self.editor_action_category(ui, active_cat); }
                }
            });
        });

        ui.add_space(6.0);
        let parsed = Action::parse(&self.editor_input);
        section_label(ui, "Selected action");
        match &parsed {
            Ok(action) => { ui.label(RichText::new(self.action_label(&action)).strong().size(13.0).color(pal().ink)); ui.label(RichText::new(action.to_string()).monospace().size(10.5).color(pal().muted)); }
            Err(err) if !self.editor_input.trim().is_empty() => { ui.label(RichText::new(format!("Invalid: {err}")).size(10.5).color(pal().error)); }
            Err(_) => { ui.label(RichText::new("None (empty = unassigned). Pick an action or type in Advanced.").size(10.5).color(pal().muted)); }
        }

        ui.add_space(4.0);
        ui.label(RichText::new("Raw expression (Advanced)").size(10.0).color(pal().muted));
        let response = ui.add(TextEdit::singleline(&mut self.editor_input).hint_text("Ctrl+Shift+F13 or Macro:Name; Ctrl+A; Delay:200").desired_width(ui.available_width().min(420.0)));
        self.layout.editor_text = Some(response.rect);
        let parsed2 = Action::parse(&self.editor_input);
        let (preview, preview_color) = match &parsed2 {
            Ok(action) => (format!("→ {}   {}", self.action_label(&action), action), pal().accent),
            Err(error) if !self.editor_input.trim().is_empty() => (format!("✗ {error}"), pal().error),
            Err(_) => ("Empty - Apply clears this button.".to_string(), pal().muted),
        };
        ui.label(RichText::new(preview).size(10.5).color(preview_color));
        ui.horizontal_wrapped(|ui| {
            let undo_hint = self.undo.last().map(|(layer, control, previous)| format!("Undo {} in {} → {}", control_label(*control), match layer { Some(l) => format!("Layer {}", l+1), None => format!("Group {}", self.core.active_group()+1) }, previous.as_ref().map(|a| a.to_string()).unwrap_or_else(|| "unassigned".into())));
            if let Some(hint) = undo_hint { if ui.button("Undo").on_hover_text(hint).clicked() { self.undo_edit(); } }
            let redo_hint = self.redo.last().map(|(layer, control, next)| format!("Redo {} in {} → {}", control_label(*control), match layer { Some(l) => format!("Layer {}", l+1), None => format!("Group {}", self.core.active_group()+1) }, next.as_ref().map(|a| a.to_string()).unwrap_or_else(|| "unassigned".into())));
            if let Some(hint) = redo_hint { if ui.button("Redo").on_hover_text(hint).clicked() { self.redo_edit(); } }
            let pin_label = if self.editor_input.trim().is_empty() { None } else { Some(self.editor_input.trim().to_string()) };
            if let Some(item) = pin_label { let is_pinned = self.pinned_actions.iter().any(|p| p == &item); if ui.button(if is_pinned { "Unpin" } else { "Pin" }).clicked() { self.toggle_pin(&item); } }
        });
        egui::CollapsingHeader::new(RichText::new("Conflicts / precedence").size(10.5).color(pal().muted)).default_open(false).show(ui, |ui| {
            let conflicts = self.conflicting_controls(index);
            self.layout.editor_conflict = conflicts.first().copied();
            if !conflicts.is_empty() {
                let layer = self.edit_layer;
                Frame::NONE.fill(pal().surface_alt).stroke(Stroke::new(1.0, pal().error)).corner_radius(8.0).inner_margin(Margin::same(8)).show(ui, |ui| {
                    ui.label(RichText::new(format!("⚠ Same binding also on {}", conflicts.iter().map(|c| control_label(*c)).collect::<Vec<_>>().join(", "))).strong().size(10.5).color(pal().error));
                    ui.horizontal_wrapped(|ui| {
                        for other in conflicts.iter().copied() {
                            if ui.small_button(format!("Select {}", control_label(other))).clicked() { self.selected_control = Some(other); self.editor_input = self.mapping_string(other); }
                            if ui.small_button(format!("Clear {}", control_label(other))).clicked() { self.apply_action_in(layer, other, None); self.set_status(true, format!("{} cleared", control_label(other))); }
                        }
                    });
                });
            } else {
                self.layout.editor_conflict = None;
                ui.label(RichText::new("No conflicts for this button.").size(10.0).color(pal().muted));
            }
            ui.add_space(4.0);
            self.resolution_block(ui, index);
        });
        if self.layout.editor_conflict.is_none() { let conflicts = self.conflicting_controls(index); self.layout.editor_conflict = conflicts.first().copied(); }
    }

    fn editor_action_category(&mut self, ui: &mut egui::Ui, category: &str) {
        let needle = self.action_search.trim().to_ascii_lowercase();
        let matches = |text: &str| needle.is_empty() || text.to_ascii_lowercase().contains(&needle);
        if needle.is_empty() && (category == "Media" || category == "Keyboard") {
            ui.label(RichText::new("Quick picks").size(10.0).color(pal().muted));
            ui.horizontal_wrapped(|ui| {
                for (slot, (label, value)) in QUICK_ACTIONS.iter().enumerate() {
                    let show = match category { "Media" => slot < 8, "Keyboard" => slot >= 8, _ => false };
                    if !show { continue; }
                    let response = ui.add(egui::Button::new(RichText::new(*label).size(10.5)).fill(pal().surface_alt).corner_radius(7.0));
                    self.layout.quick_actions[slot] = Some(response.rect);
                    self.layout.picker_quick[slot] = Some(response.rect);
                    if response.clicked() { self.editor_input = (*value).to_string(); self.remember_action(value); self.editor_error = None; }
                }
            });
            ui.add_space(4.0);
        }
        let preset_map: &[(&str, &[&str])] = match category {
            "Media" => &[("Media", &["MediaPlayPause","MediaNext","MediaPrevious","MediaStop","VolumeUp","VolumeDown","Mute","MicMute","ChatGPT Mic Toggle","Discord ChatGPT Mic Switch","BrightnessUp","BrightnessDown"])],
            "Keyboard" => &[("Editing", &["Ctrl+C","Ctrl+V","Ctrl+X","Ctrl+Z","Ctrl+Shift+Z","Ctrl+A","Ctrl+S","Ctrl+F","Ctrl+P","Alt+Tab"]), ("Typing", &["Enter","Escape","Tab","Space","Backspace","Delete","Home","End","PageUp","PageDown","Up","Down","Left","Right"]), ("Desktop", &["Meta+D","Meta+Left","Meta+Right","Meta+Up","Meta+Down","Meta+1","Meta+2","Meta+3","Meta+4"])],
            "System" => &[("System", &["AppCalculator","AppMail","AppFiles","AppComputer","Help","BrowserBack","BrowserForward","BrowserRefresh","BrowserHome","BrowserSearch","BrowserFavourites"]), ("Session", &["PowerSleep","PowerOff","Reboot","Lock"])],
            _ => &[],
        };
        let mut chosen: Option<String> = None;
        for (group_name, items) in preset_map {
            let filtered: Vec<&str> = items.iter().copied().filter(|item| matches(item) || matches(group_name) || matches(category)).collect();
            if filtered.is_empty() { continue; }
            ui.label(RichText::new(*group_name).size(10.0).color(pal().muted));
            if *group_name == "Session" { ui.label(RichText::new("Hold the physical button for 3 seconds · release early to cancel").size(10.0).color(pal().muted)); }
            ui.horizontal_wrapped(|ui| { for item in filtered { let caption = if *group_name == "Session" { format!("{} · 3s hold", item) } else { item.to_string() }; if ui.add(egui::Button::new(RichText::new(caption).size(10.5)).fill(pal().surface).corner_radius(7.0)).clicked() { chosen = Some(item.to_string()); } } });
            ui.add_space(2.0);
        }
        if let Some(item) = chosen { self.editor_input = item; self.remember_action(&self.editor_input.clone()); self.editor_error = None; }
    }

    fn editor_soundboard_category(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            section_label(ui, "Soundboard pads");
            if ui.small_button("Refresh names").clicked() { self.refresh_soundboard_names(self.now(), true); }
        });
        let Some(choices) = self.soundboard_choices.clone() else {
            ui.label(RichText::new("Soundboard is not installed. Open it or refresh after installing.").size(11.0).color(pal().muted));
            return;
        };
        ui.label(RichText::new("Choose a pad, then Apply. The assigned button plays through Soundboard’s selected output.").size(10.0).color(pal().muted));
        let query = self.action_search.trim().to_ascii_lowercase();
        ui.horizontal_wrapped(|ui| {
            for choice in choices {
                if !query.is_empty() && !choice.label.to_ascii_lowercase().contains(&query) && !"soundboard".contains(&query) { continue; }
                let selected = self.editor_input == choice.expression;
                if ui.add(egui::Button::new(RichText::new(&choice.label).size(11.0)
                    .color(if selected { pal().on_accent } else { pal().ink }))
                    .fill(if selected { pal().primary } else { pal().surface_alt })
                    .corner_radius(7.0).min_size(Vec2::new(105.0,28.0))).clicked() {
                    self.editor_input = choice.expression.clone();
                    self.remember_action(&choice.expression);
                    self.editor_error = None;
                }
            }
        });
    }

    fn editor_apps_category(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Launch an installed application (exact argv, no shell).").size(10.0).color(pal().muted));
        ui.horizontal(|ui| {
            if ui.add(egui::Button::new(RichText::new("Browse installed apps…").strong().size(11.0).color(pal().on_accent)).fill(pal().primary).corner_radius(8.0)).clicked() { self.open_app_library(); }
        });
        ui.add_space(4.0);
        let needle = self.action_search.trim().to_ascii_lowercase();
        let matches = |text: &str| needle.is_empty() || text.to_ascii_lowercase().contains(&needle);
        for item in ["AppCalculator","AppMail","AppFiles","AppComputer","Help"] {
            if !matches(item) { continue; }
            if ui.add(egui::Button::new(RichText::new(item).size(10.5)).fill(pal().surface).corner_radius(7.0)).clicked() { self.editor_input = item.to_string(); self.remember_action(item); self.editor_error = None; }
        }
    }

    fn editor_macros_category(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Build a bounded macro sequence (key chords + delays). No shell.").size(10.0).color(pal().muted));
        ui.add_space(4.0);
        let saved = self.saved_macros.clone();
        if !saved.is_empty() {
            ui.label(RichText::new("Saved macros").size(10.0).color(pal().muted));
            for (i, m) in saved.iter().enumerate() {
                ui.horizontal(|ui| {
                    if ui.small_button("Use").clicked() { self.editor_input = m.to_string(); self.editor_error = None; }
                    if ui.small_button("Edit").clicked() { self.macro_draft = m.clone(); self.macro_edit_index = Some(i); self.macro_builder_open = true; }
                    if ui.small_button("Del").clicked() { if i < self.saved_macros.len() { self.saved_macros.remove(i); } if self.macro_edit_index == Some(i) { self.macro_edit_index = None; self.macro_builder_open = false; } }
                    ui.label(RichText::new(m.name.clone()).size(10.5).color(pal().ink));
                });
            }
            ui.add_space(4.0);
        }
        if ui.add(egui::Button::new(RichText::new("New macro…").size(11.0)).fill(pal().surface_alt).corner_radius(7.0)).clicked() {
            self.macro_draft = crate::macro_seq::MacroSequence::new("Macro", vec![crate::macro_seq::MacroStep::Chord(crate::keymap::KeyChord::parse("Ctrl+A").unwrap())]);
            self.macro_edit_index = None; self.macro_builder_open = true;
        }
        if self.macro_builder_open {
            ui.add_space(6.0);
            Frame::NONE.fill(pal().surface).stroke(Stroke::new(1.0, pal().surface_alt)).corner_radius(8.0).inner_margin(Margin::same(8)).show(ui, |ui| {
                ui.label(RichText::new("Macro builder").strong().size(11.5).color(pal().ink));
                ui.horizontal(|ui| { ui.label(RichText::new("Name").size(10.0).color(pal().muted)); ui.add(TextEdit::singleline(&mut self.macro_draft.name).desired_width(140.0)); ui.label(RichText::new("Repeat").size(10.0).color(pal().muted)); let mut rep = self.macro_draft.repeat as i32; if ui.add(egui::DragValue::new(&mut rep).range(1..=5)).changed() { self.macro_draft.repeat = rep as u32; } });
                ui.add_space(4.0);
                let mut remove: Option<usize> = None; let mut move_up: Option<usize> = None; let mut move_down: Option<usize> = None;
                let len = self.macro_draft.steps.len();
                for i in 0..len {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{}", i + 1)).size(9.5).color(pal().muted));
                        match &mut self.macro_draft.steps[i] {
                            crate::macro_seq::MacroStep::Chord(ch) => { let mut text = ch.to_string(); if ui.add(TextEdit::singleline(&mut text).desired_width(140.0)).changed() { if let Ok(parsed) = crate::keymap::KeyChord::parse(&text) { *ch = parsed; } } ui.label(RichText::new("key").size(9.5).color(pal().muted)); }
                            crate::macro_seq::MacroStep::Delay(ms) => { let mut v = *ms as i32; if ui.add(egui::DragValue::new(&mut v).range(1..=2000).suffix(" ms")).changed() { *ms = v as u64; } ui.label(RichText::new("delay").size(9.5).color(pal().muted)); }
                        }
                        if ui.small_button("↑").clicked() && i > 0 { move_up = Some(i); }
                        if ui.small_button("↓").clicked() && i + 1 < len { move_down = Some(i); }
                        if ui.small_button("✕").clicked() { remove = Some(i); }
                    });
                }
                if let Some(i) = remove { if i < self.macro_draft.steps.len() { self.macro_draft.steps.remove(i); } }
                if let Some(i) = move_up { self.macro_draft.steps.swap(i, i - 1); }
                if let Some(i) = move_down { self.macro_draft.steps.swap(i, i + 1); }
                ui.horizontal_wrapped(|ui| { if ui.small_button("+ Key step").clicked() { self.macro_draft.steps.push(crate::macro_seq::MacroStep::Chord(crate::keymap::KeyChord::parse("Ctrl+A").unwrap())); } if ui.small_button("+ Delay").clicked() { self.macro_draft.steps.push(crate::macro_seq::MacroStep::Delay(100)); } });
                ui.add_space(4.0);
                match self.macro_draft.validate() { Ok(()) => { ui.label(RichText::new(format!("OK · {}", self.macro_draft)).size(10.0).color(pal().accent)); } Err(e) => { ui.label(RichText::new(format!("Invalid: {e}")).size(10.0).color(pal().error)); } }
                ui.horizontal_wrapped(|ui| {
                    let can_save = self.macro_draft.validate().is_ok();
                    if ui.add_enabled(can_save, egui::Button::new("Save macro").fill(pal().surface_alt).corner_radius(7.0)).clicked() {
                        if let Some(i) = self.macro_edit_index { if i < self.saved_macros.len() { self.saved_macros[i] = self.macro_draft.clone(); } else { self.saved_macros.push(self.macro_draft.clone()); } } else { self.saved_macros.push(self.macro_draft.clone()); }
                        self.macro_builder_open = false;
                    }
                    if ui.add_enabled(can_save, egui::Button::new("Use in editor").fill(pal().primary).corner_radius(7.0)).clicked() { self.editor_input = self.macro_draft.to_string(); self.editor_error = None; self.remember_action(&self.editor_input.clone()); }
                    if ui.button("Preview").clicked() { let action = Action::Macro(self.macro_draft.clone()); match action.validate() { Ok(()) => { self.core.preview_action(usize::MAX.saturating_sub(1), &action); self.editor_error = None; } Err(e) => self.editor_error = Some(e.to_string()) } }
                    if ui.button("Close").clicked() { self.macro_builder_open = false; }
                });
            });
        }
        ui.add_space(4.0);
        ui.label(RichText::new("Macro runs through the normal key-output engine. Cancelled on group/layer switch, stop, output off, or disconnect.").size(9.5).color(pal().muted));
    }

    fn editor_clusters_category(&mut self,ui:&mut egui::Ui) {
        ui.label(RichText::new("Switch to a different cluster using this button.").size(11.).color(pal().muted));
        ui.horizontal(|ui|{
            if ui.button("Next cluster").clicked(){self.editor_input="Cluster:Next".into();self.editor_error=None;}
            if ui.button("Previous cluster").clicked(){self.editor_input="Cluster:Prev".into();self.editor_error=None;}
        });
        let names=self.core.profile().cluster_names.clone();
        egui::ComboBox::from_id_salt("cluster_action_target").selected_text("Choose target cluster…").show_ui(ui,|ui|{
            for (index,name) in names.iter().enumerate(){
                if ui.selectable_label(self.editor_input==format!("Cluster:{}",index+1),format!("{:02} · {}",index+1,name)).clicked(){
                    self.editor_input=format!("Cluster:{}",index+1);self.editor_error=None;ui.close();
                }
            }
        });
    }

    fn editor_advanced_category(&mut self, ui: &mut egui::Ui, _index: usize) {
        ui.label(RichText::new("Raw expression and special actions.").size(10.0).color(pal().muted));
        ui.add_space(4.0);
        let response = ui.add(TextEdit::singleline(&mut self.editor_input).hint_text("Ctrl+Shift+F13, Group:Next, Layer:1, Macro:...").desired_width(ui.available_width().min(420.0)));
        self.layout.editor_text = Some(response.rect);
        let parsed = Action::parse(&self.editor_input);
        let (preview, preview_color) = match &parsed { Ok(action) => (format!("→ {}   {}", self.action_label(&action), action), pal().accent), Err(error) if !self.editor_input.trim().is_empty() => (format!("✗ {error}"), pal().error), Err(_) => ("Empty - Apply clears this button.".to_string(), pal().muted) };
        ui.label(RichText::new(preview).size(10.5).color(preview_color));
        ui.add_space(6.0);
        ui.label(RichText::new("Special actions").size(10.0).color(pal().muted));
        ui.horizontal_wrapped(|ui| {
            for (label, value) in [("Disabled","Disabled"),("Group Next","Group:Next"),("Group Prev","Group:Prev"),("Layer 1","Layer:1"),("Layer 2","Layer:2"),("Layer 3","Layer:3"),("DPI Cycle","DpiCycle")] {
                if ui.small_button(label).clicked() { self.editor_input = value.to_string(); self.editor_error = None; }
            }
            for i in 0..self.core.profile().groups.len(){ if ui.small_button(format!("Switch to {}",self.core.profile().group(i).name)).clicked(){ self.editor_input=format!("Group:{}",i+1);self.editor_error=None; } }
        });
    }

    /// Read-only explanation of what a press would do right now.
    fn resolution_block(&mut self, ui: &mut egui::Ui, index: usize) {
        let resolution = self.core.resolution(index);
        Frame::NONE
            .fill(pal().surface)
            .stroke(Stroke::new(1.0, pal().surface_alt))
            .corner_radius(8.0)
            .inner_margin(Margin::same(8))
            .show(ui, |ui| {
                section_label(ui, "If pressed now");
                for step in &resolution.steps {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(&step.source).strong().size(10.5).color(if step.winner { pal().accent } else { pal().muted }));
                        ui.label(RichText::new(step.action.as_ref().map(|a| a.to_string()).unwrap_or_else(|| "unassigned".into())).monospace().size(10.0).color(if step.winner { pal().ink } else { pal().text_dim }));
                        if step.winner { tag(ui, "WINNER", pal().accent); }
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Result").strong().size(10.5).color(pal().ink));
                    ui.label(RichText::new(match &resolution.result { Some(a) => a.to_string(), None => "nothing (default mouse behaviour)".to_string() }).monospace().size(10.0).color(pal().primary));
                });
            });
    }

    /// Button and context switchers inside the editor overlay, so a mapping
    /// can be changed without closing it.
    fn editor_context_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            section_label(ui, "Button");
            for index in 0..CONTROL_COUNT {
                let selected = self.selected_control == Some(index);
                let label = if index == DPI_CONTROL {
                    "DPI".to_string()
                } else {
                    format!("B{}", index + 1)
                };
                if ui
                    .selectable_label(selected, RichText::new(label).size(11.0))
                    .clicked()
                {
                    self.select_control(index);
                }
            }
        });
        ui.add_space(2.0);
        let active = self.core.active_group();
        let groups: Vec<(String, Rgb)> = (0..self.core.profile().groups.len())
            .map(|index| {
                let group = self.core.profile().group(index);
                (group.name.clone(), group.color)
            })
            .collect();
        let mut group_click = None;
        let mut layer_click = None;
        ui.horizontal_wrapped(|ui| {
            section_label(ui, "Context");
            for (index, (name, color)) in groups.iter().enumerate() {
                let is_active = index == active;
                let rgb = Color32::from_rgb(color.r, color.g, color.b);
                let response = ui.add(
                    egui::Button::new(
                        RichText::new(name)
                            .strong()
                            .size(11.0)
                            .color(if is_active { pal().ink } else { pal().muted }),
                    )
                    .fill(if is_active {
                        blend(rgb.gamma_multiply(0.45), pal().surface)
                    } else {
                        pal().surface_alt
                    })
                    .stroke(if is_active {
                        Stroke::new(1.5, rgb)
                    } else {
                        Stroke::NONE
                    })
                    .corner_radius(14.0),
                );
                self.layout.group_buttons[index] = Some(response.rect);
                if response.clicked() {
                    group_click = Some(index);
                }
            }
            ui.separator();
            for index in 0..LAYER_COUNT {
                let editing = self.edit_layer == Some(index);
                let response = ui.add(
                    egui::Button::new(
                        RichText::new(format!("L{}", index + 1))
                            .strong()
                            .size(11.0)
                            .color(if editing {
                                pal().on_accent
                            } else {
                                pal().muted
                            }),
                    )
                    .fill(if editing {
                        pal().primary
                    } else {
                        pal().surface_alt
                    })
                    .stroke(Stroke::NONE)
                    .corner_radius(9.0)
                    .min_size(Vec2::new(32.0, 24.0)),
                );
                self.layout.layer_buttons[index] = Some(response.rect);
                if response.clicked() {
                    layer_click = Some(index);
                }
            }
            if let Some(layer) = self.core.active_layer() {
                tag(ui, &format!("L{} held", layer + 1), pal().accent);
            }
        });
        if let Some(index) = group_click {
            self.edit_layer = None;
            self.core.switch_group(index);
            self.sync_from_profile();
        }
        if let Some(layer) = layer_click {
            self.edit_layer = if self.edit_layer == Some(layer) {
                None
            } else {
                Some(layer)
            };
            self.sync_from_profile();
        }
        ui.add_space(2.0);
        self.editor_button_map(ui);
    }

    /// Every context the selected button has, so overlaps are visible without
    /// clicking through groups and layers.
    fn editor_button_map(&mut self, ui: &mut egui::Ui) {
        let Some(index) = self.selected_control else {
            return;
        };
        let mut target_group = None;
        let mut target_layer = None;
        ui.horizontal_wrapped(|ui| {
            section_label(ui, "Button map");
            if index >= crate::profile::GROUP_BINDING_COUNT {
                let mapping = self.mapping_string(index);
                tag(
                    ui,
                    &format!(
                        "DPI · {}",
                        if mapping.is_empty() {
                            "unassigned"
                        } else {
                            &mapping
                        }
                    ),
                    pal().accent,
                );
                return;
            }
            for group in 0..self.core.profile().groups.len() {
                let action = self.core.profile().group(group).bindings[index].clone();
                let selected = self.edit_layer.is_none() && self.core.active_group() == group;
                let label = format!(
                    "G{} · {}",
                    group + 1,
                    action
                        .map(|a| self.action_label(&a))
                        .unwrap_or_else(|| "open".into())
                );
                if ui
                    .selectable_label(selected, RichText::new(label).size(10.0))
                    .clicked()
                {
                    target_group = Some(group);
                }
            }
            for layer in 0..LAYER_COUNT {
                let action = self.core.profile().layer_binding(layer, index);
                let selected = self.edit_layer == Some(layer);
                let label = format!(
                    "L{} · {}",
                    layer + 1,
                    action
                        .map(|a| self.action_label(&a))
                        .unwrap_or_else(|| "open".into())
                );
                if ui
                    .selectable_label(selected, RichText::new(label).size(10.0))
                    .clicked()
                {
                    target_layer = Some(layer);
                }
            }
        });
        if let Some(group) = target_group {
            self.edit_layer = None;
            self.core.switch_group(group);
            self.sync_from_profile();
        }
        if let Some(layer) = target_layer {
            self.edit_layer = if self.edit_layer == Some(layer) {
                None
            } else {
                Some(layer)
            };
            self.sync_from_profile();
        }
    }

    /// The rich, floating button editor. It lives in a foreground layer, so
    /// nothing in the page behind it can steal a click from a popup widget.
    fn editor_overlay(&mut self, ui: &mut egui::Ui) {
        if !self.editor_open || self.selected_control.is_none() {
            return;
        }
        let screen = ui.max_rect();
        let width = (screen.width() - 32.0).clamp(640.0, 940.0).min(screen.width() - 16.0);
        let top = screen.top() + 12.0;
        let max_h = (screen.bottom() - top - 12.0).max(200.0);
        let panel_rect = egui::Rect::from_min_size(
            egui::pos2(screen.center().x - width * 0.5, top),
            egui::vec2(width, max_h),
        );
        let (dim_rect, dim_response) = ui.allocate_exact_size(screen.size(), Sense::click());
        ui.painter()
            .rect_filled(dim_rect, 0.0, Color32::from_black_alpha(165));
        if dim_response.clicked() {
            // Outside click backs out one level, matching Escape.
            if self.apps_open {
                self.apps_open = false;
            } else if self.picker_open {
                self.picker_open = false;
            } else {
                self.editor_open = false;
            }
        }
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(panel_rect)
                .layout(Layout::top_down(Align::Min)),
        );
        // Consume clicks on the popup's empty space so they cannot fall
        // through to the grid behind it.
        child.interact(
            panel_rect,
            egui::Id::unique("editor_panel_blocker"),
            Sense::click(),
        );
        Frame::NONE
            .shadow(egui::epaint::Shadow {
                offset: [0, 18],
                blur: 44,
                spread: 0,
                color: Color32::from_black_alpha(180),
            })
            .show(&mut child, |ui| {
                ui.set_width(width);
                self.editor_panel(ui);
            });
    }

    /// Compact stand-in for the editor when the overlay is closed.
    fn selection_summary(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.label(RichText::new("Button details").strong().size(14.0).color(pal().ink));
            match self.selected_control {
                Some(index) => {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(control_label(index))
                                .strong()
                                .size(15.0)
                                .color(pal().ink),
                        );
                        let context = match self.edit_layer {
                            Some(layer) => format!("Layer {}", layer + 1),
                            None => self.core.profile().group(self.core.active_group()).name.clone(),
                        };
                        tag(ui, &context, pal().primary);
                    });
                    let mapping = if index == DPI_CONTROL { "Dedicated group selector".into() } else if self.core.profile().cycle_control == Some(index) { "Switch groups (global override)".into() } else { self.mapping_string(index) };
                    ui.label(
                        RichText::new(if mapping.is_empty() {
                            "Unassigned".to_string()
                        } else {
                            mapping
                        })
                        .size(11.5)
                        .color(pal().muted),
                    );
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Open editor")
                                    .strong()
                                    .color(pal().on_accent),
                            )
                            .fill(pal().accent)
                            .corner_radius(8.0),
                        )
                        .clicked()
                    {
                        self.editor_open = true;
                    }
                }
                None => {
                    ui.label(
                        RichText::new("Choose a side button to inspect or edit its action.")
                            .size(11.5)
                            .color(pal().muted),
                    );
                }
            }
            ui.add_space(8.0);ui.separator();
            section_label(ui,"Current workspace");
            ui.label(RichText::new(&self.core.profile().group(self.core.active_group()).name).strong().size(15.0).color(pal().ink));
            ui.label(RichText::new(format!("Group {} of 12",self.core.active_group()+1)).size(11.0).color(pal().muted));
            ui.label(RichText::new(if self.core.output_enabled(){"Key output ready"}else{"Key output inactive"}).size(11.0).color(pal().muted));
        });
    }

    // ------------------------------------------------------------------
    // Device / profile sidebar
    // ------------------------------------------------------------------

    fn device_panel(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            section_label(ui, "Device");
            match self.core.selected() {
                Some(device) => {
                    ui.label(
                        RichText::new(format!(
                            "{}  ·  {}",
                            device.transport.label(),
                            device.vid_pid()
                        ))
                        .strong()
                        .size(13.0)
                        .color(pal().ink),
                    );
                    ui.label(
                        RichText::new(device.display_name())
                            .size(11.0)
                            .color(pal().muted),
                    );
                }
                None => {
                    ui.label(
                        RichText::new("No Scimitar detected")
                            .strong()
                            .size(13.0)
                            .color(pal().primary),
                    );
                    ui.label(
                        RichText::new("wired 1b1c:1bdb or receiver 1b1c:1bdc")
                            .size(11.0)
                            .color(pal().muted),
                    );
                }
            }
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                let mut detection = self.core.detection_enabled();
                if ui.checkbox(&mut detection, "Detection").changed() {
                    self.core.set_detection_enabled(detection);
                }
                if ui.button("Refresh").clicked() {
                    self.core.force_scan();
                }
            });
        });
    }

    fn library_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Q-Control Library");
        ui.label(RichText::new("Everything you need to get started and customize your mouse.").color(pal().muted));
        ui.add_space(8.0);
        egui::ScrollArea::vertical().id_salt("q-control-manual").show(ui, |ui| {
            for (title, body) in [
                ("01  Connect your mouse", "Plug in the supported Scimitar Elite Wireless receiver or USB cable. Q-Control detects and verifies the device automatically. If access is denied, follow the installer permission instructions; never run the app as root."),
                ("Groups and layers", "Groups are full button-mapping sets with separate side colors. Add a blank group using + Group; Manage groups opens renaming and color controls. B12 group cycling follows every group. Layers are temporary mappings that override the active group when held or toggled; they are optional."),
                ("02  Assign buttons", "Open Mouse, select B1–B12, choose a group or layer, select an action and Apply. Use the Media, Keyboard, System, Apps, Macros or Advanced action categories. Preview logs the action without sending key output."),
                ("Voice switching · Discord and ChatGPT", "Choose Discord ChatGPT Mic Switch in Media. One press mutes Discord and enables ChatGPT's active microphone stream; the next reverses it. Both applications must have active capture streams. It does not change your global microphone or speaker volume."),
                ("03  System session actions · Hold 3 seconds", "Sleep, Power Off, Reboot and Lock require a continuous physical hold of 3 seconds with verified mouse connection and key output enabled. Release early to cancel. A disconnect, mapping/group/layer change or missed input cancels the hold. Preview never locks, sleeps, reboots or powers off your computer. System authorization still applies; no force or administrator escalation."),
                ("04  Macros", "Create a named sequence of key chords, delays and bounded repeats. Apply it to a button; saved button mappings persist in your profile. Macro preview is non-executing. A new macro, disconnect, output stop or group change cancels key output."),
                ("05  Lighting and groups", "Side buttons and Logo are shared lighting zones. Set a side color for each group. In Advanced, choose a per-button feedback color and Save override; pressing that button briefly changes the shared side zone. Individual LEDs are not independently controlled."),
                ("06  Profiles and tray", "Save profiles for different workflows and switch groups as needed. Closing the window keeps Q-Control running in the tray. Open shows the window, Update builds the local trusted source, Restart reconnects safely, and Quit stops Q-Control. Settings are local to your Linux user."),
            ] {
                card(ui, |ui| { ui.label(RichText::new(title).strong().color(pal().ink)); ui.add_space(4.0); ui.label(body); });
                ui.add_space(8.0);
            }
        });
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        self.appearance_contents(ui);
        ui.add_space(8.0);
        self.device_panel(ui);
        ui.add_space(8.0);
        self.input_settings(ui);
        ui.add_space(8.0);
        self.troubleshooting_panel(ui);
        ui.add_space(8.0);
        self.advanced_section(ui);
    }

    /// Theme and layout. Changing the theme is UI-only: it never touches the
    /// group colours or the requested lighting.
    fn appearance_contents(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            section_label(ui, "Appearance");
            ui.label(RichText::new("Theme").size(11.5).color(pal().ink));
            ui.horizontal_wrapped(|ui| {
                for (slot, candidate) in ThemeName::ALL.into_iter().enumerate() {
                    let selected = self.theme == candidate;
                    let response = ui.add(
                        egui::Button::new(
                            RichText::new(candidate.label())
                                .size(11.0)
                                .color(if selected {
                                    pal().on_accent
                                } else {
                                    pal().ink
                                }),
                        )
                        .fill(if selected {
                            pal().primary
                        } else {
                            pal().surface_alt
                        })
                        .corner_radius(7.0),
                    );
                    self.layout.theme_buttons[slot] = Some(response.rect);
                    if response.clicked() && !selected {
                        self.theme = candidate;
                        set_theme(candidate);
                        self.themed = false;
                        self.persist_prefs();
                        self.set_status(true, format!("theme: {}", candidate.label()));
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Layout").size(11.5).color(pal().ink));
                let mut layout = self.layout_mode;
                egui::ComboBox::from_id_salt("layout_picker")
                    .selected_text(layout.label())
                    .show_ui(ui, |ui| {
                        for candidate in AppLayout::ALL {
                            ui.selectable_value(&mut layout, candidate, candidate.label());
                        }
                    });
                if layout != self.layout_mode {
                    self.layout_mode = layout;
                    self.persist_prefs();
                    self.set_status(true, format!("layout: {}", layout.label()));
                }
            });
            ui.label(
                RichText::new(
                    "Themes change the interface only. Group colours and the mouse's RGB are separate device settings.",
                )
                .size(10.0)
                .color(pal().muted),
            );
        });
    }

    fn input_settings(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            section_label(ui, "Input");
            let mut cycle = self.core.profile().cycle_control;
            let current = cycle;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Cycle shortcut").size(11.5).color(pal().ink));
                egui::ComboBox::from_id_salt("cycle_control")
                    .selected_text(
                        cycle
                            .map(control_label)
                            .unwrap_or_else(|| "None".to_string()),
                    )
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut cycle, None, "None");
                        for index in 0..crate::SIDE_BUTTON_COUNT {
                            ui.selectable_value(&mut cycle, Some(index), control_label(index));
                        }
                    });
            });
            if cycle != current {
                self.core.set_cycle_control(cycle);
            }
            ui.label(
                RichText::new(
                    "Press this control to switch to the next group. Tap DPI, then press a side button to select its group; or hold DPI while pressing it.",
                )
                .size(10.0)
                .color(pal().muted),
            );
        });
    }

    fn profiles_page(&mut self, ui: &mut egui::Ui) {
        self.groups_panel(ui);
        ui.add_space(8.0);
        self.profile_panel(ui);
        ui.add_space(8.0);
        self.saved_profiles_panel(ui);
    }

    fn profile_panel(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            section_label(ui, "Current profile");
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!("Editing '{}'", self.profile_name))
                        .strong()
                        .size(12.0)
                        .color(pal().ink),
                );
                tag(ui, "autosaved", pal().accent);
            });
            ui.label(
                RichText::new("Every edit is kept in the 'autosave' slot. Save a named profile for a copy you can switch back to.")
                    .size(10.5)
                    .color(pal().muted),
            );
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.add(
                    TextEdit::singleline(&mut self.profile_name)
                        .hint_text("profile name")
                        .desired_width(ui.available_width().min(420.0)),
                );
                if ui
                    .add(
                        egui::Button::new(
                            RichText::new("Save copy").strong().color(pal().on_accent),
                        )
                        .fill(pal().primary)
                        .corner_radius(8.0),
                    )
                    .clicked()
                {
                    self.sync_requested_lighting();
                    match self.core.save_profile(&self.profile_name) {
                        Ok(_) => {
                            self.set_status(true, "profile saved");
                            self.refresh_profiles();
                        }
                        Err(e) => self.set_status(false, e),
                    }
                }
            });
            ui.label(
                RichText::new(format!(
                    "Profiles live in {}",
                    self.core.profile_store().root().display()
                ))
                .size(10.0)
                .color(pal().muted),
            );
        });
    }

    fn saved_profiles_panel(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                section_label(ui, "Saved profiles");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .button(RichText::new("⟳").size(13.0))
                        .on_hover_text("Refresh the list")
                        .clicked()
                    {
                        self.refresh_profiles();
                    }
                });
            });
            let profiles: Vec<String> = self
                .profiles
                .iter()
                .filter(|name| name.as_str() != crate::runtime::AUTOSAVE_PROFILE)
                .cloned()
                .collect();
            if profiles.is_empty() {
                ui.label(
                    RichText::new("No saved profiles yet. Save a copy above.")
                        .size(11.0)
                        .color(pal().muted),
                );
            }
            for name in profiles {
                Frame::NONE
                    .fill(pal().surface)
                    .stroke(Stroke::new(1.0, pal().surface_alt))
                    .corner_radius(8.0)
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(&name).strong().size(12.0));
                            if name == self.profile_name {
                                tag(ui, "editing", pal().primary);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("Delete").clicked() {
                                    match self.core.profile_store().delete(&name) {
                                        Ok(()) => {
                                            self.set_status(
                                                true,
                                                format!("deleted '{name}'"),
                                            );
                                            self.refresh_profiles();
                                        }
                                        Err(e) => self.set_status(false, e.to_string()),
                                    }
                                }
                                if ui.small_button("Load").clicked() {
                                    match self.core.load_profile(&name) {
                                        Ok(()) => {
                                            self.sync_from_profile();
                                            self.set_status(
                                                true,
                                                format!("loaded '{name}'"),
                                            );
                                        }
                                        Err(e) => self.set_status(false, e),
                                    }
                                }
                            });
                        });
                    });
            }
            ui.label(
                RichText::new(
                    "Loading a profile never writes to the mouse. The autosave slot is managed automatically and is not listed here.",
                )
                .size(10.0)
                .color(pal().muted),
            );
        });
    }

    // ------------------------------------------------------------------
    // Lighting
    // ------------------------------------------------------------------

    fn select_lighting_override(&mut self, group: usize, button: usize) {
        self.lighting_tab = 2;
        self.lighting_override_target = Some((group, button));
        self.lighting_override_rgb = self.core.button_color_override(group, button)
            .unwrap_or_else(|| self.core.group_color(group)).to_array();
    }

    fn lighting_panel(&mut self, ui: &mut egui::Ui) {
        ui.heading("Lighting");
        ui.label(RichText::new("Choose a zone, adjust its color and apply once.").color(pal().muted));
        ui.add_space(8.0);
        card(ui, |ui| {
            if ui.available_width() >= 680.0 {
                ui.columns(2, |cols| {
                    self.lighting_mouse_preview(&mut cols[0]);
                    self.lighting_controls(&mut cols[1]);
                });
            } else {
                self.lighting_mouse_preview(ui);
                ui.separator();
                self.lighting_controls(ui);
            }
        });
    }

    /// Original illustrative mouse silhouette with a dozen individually interactive
    /// virtual buttons. Hardware feedback remains one shared physical side zone.
    fn lighting_mouse_preview(&mut self, ui: &mut egui::Ui) {
        section_label(ui, "Mouse preview");
        ui.label(RichText::new("Click a button to edit its press feedback.").size(11.0).color(pal().muted));
        let width = ui.available_width().max(190.0);
        let scale = (width / 330.0).clamp(0.65, 1.3);
        let height = 306.0 * scale;
        let (preview_rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
        self.layout.lighting_preview = Some(preview_rect);
        self.layout.lighting_preview_count += 1;
        let center = preview_rect.center();
        let pos = |x: f32, y: f32| center + Vec2::new(x * scale, y * scale);
        let p = ui.painter_at(preview_rect);
        let ellipse = |cx: f32, cy: f32, rx: f32, ry: f32| -> Vec<egui::Pos2> {
            (0..96).map(|i| { let t = i as f32 * std::f32::consts::TAU / 96.0; pos(cx + rx*t.cos(), cy+ry*t.sin()) }).collect()
        };
        p.add(egui::Shape::convex_polygon(ellipse(2.0,12.0,85.0,134.0), Color32::from_black_alpha(65), Stroke::NONE));
        p.add(egui::Shape::convex_polygon(ellipse(0.0,0.0,83.0,128.0), Color32::from_rgb(35,42,51), Stroke::new(1.6*scale, Color32::from_rgb(88,100,113))));
        p.add(egui::Shape::convex_polygon(ellipse(-5.0,-16.0,64.0,104.0), Color32::from_rgb(39,47,58), Stroke::NONE));
        let seam = Color32::from_rgb(86,99,112);
        p.line_segment([pos(0.0,-126.0),pos(0.0,-96.0)],Stroke::new(scale,seam));
        p.add(egui::epaint::CubicBezierShape::from_points_stroke([pos(-77.0,-32.0),pos(-42.0,-32.0),pos(-22.0,-42.0),pos(-3.0,-69.0)],false,Color32::TRANSPARENT,Stroke::new(scale,seam)));
        p.add(egui::epaint::CubicBezierShape::from_points_stroke([pos(77.0,-32.0),pos(42.0,-32.0),pos(22.0,-42.0),pos(3.0,-69.0)],false,Color32::TRANSPARENT,Stroke::new(scale,seam)));
        let wheel = egui::Rect::from_center_size(pos(0.0,-83.0),Vec2::new(16.0,33.0)*scale);
        p.rect_filled(wheel,7.0*scale,Color32::from_rgb(105,117,129));
        for i in 0..5 { let y = wheel.top()+6.0*scale+i as f32*4.5*scale; p.line_segment([egui::pos2(wheel.left()+3.0*scale,y),egui::pos2(wheel.right()-3.0*scale,y)],Stroke::new(0.6*scale,Color32::from_rgb(57,66,74))); }
        let dpi = egui::Rect::from_center_size(pos(0.0,-49.0),Vec2::new(12.0,9.0)*scale);
        p.rect_filled(dpi,3.0*scale,Color32::from_rgb(74,85,96));
        let side_color = Color32::from_rgb(self.side_rgb[0],self.side_rgb[1],self.side_rgb[2]);
        let side_shell = egui::Rect::from_min_max(pos(-99.0,-24.0),pos(-40.0,67.0));
        p.rect_filled(side_shell,9.0*scale,Color32::from_rgb(29,35,43));
        p.rect_stroke(side_shell,9.0*scale,Stroke::new(scale,side_color),egui::StrokeKind::Inside);
        let group = if self.lighting_tab==2 { self.lighting_override_target.map(|(g,_)|g).unwrap_or(self.core.active_group()) } else { self.core.active_group() };
        let now=self.now();
        for b in 0..12 {
            let row=b/3;let col=b%3;
            let rect=egui::Rect::from_min_size(pos(-96.0+col as f32*18.0,-20.0+row as f32*21.0),Vec2::new(15.5,18.0)*scale);
            let selected=self.lighting_tab==2 && self.lighting_override_target==Some((group,b));
            let rgb = if selected { self.lighting_override_rgb } else { self.core.button_color_override(group,b).unwrap_or_else(||self.core.group_color(group)).to_array() };
            let color=Color32::from_rgb(rgb[0],rgb[1],rgb[2]);
            let active=self.core.held()[b]||recent(&self.core,b,now);
            let response=ui.interact(rect,ui.id().with(("preview_button",b)),Sense::click());
            let glow=active||selected||response.hovered();
            if glow { p.rect_filled(rect.expand(2.4*scale),4.0*scale,color.gamma_multiply(0.32)); }
            p.rect_filled(rect,3.0*scale,if active {color} else {color.gamma_multiply(0.75)});
            p.rect_stroke(rect,3.0*scale,Stroke::new(if glow {1.8*scale}else{0.6*scale},if active||selected{Color32::WHITE}else{color}),egui::StrokeKind::Inside);
            let ink=if rgb.iter().map(|n|*n as u16).sum::<u16>()>400 {Color32::BLACK}else{Color32::WHITE};
            p.text(rect.center(),Align2::CENTER_CENTER,format!("{}",b+1),FontId::proportional(8.5*scale),ink);
            self.layout.lighting_mouse_buttons[b]=Some(rect);
            self.layout.lighting_preview_colors[b]=rgb;
            self.layout.lighting_preview_pressed[b]=active;
            if response.clicked(){self.select_lighting_override(group,b);}
            response.on_hover_text(format!("B{} · {}",b+1,Rgb::from_array(rgb).hex()));
        }
        let side_label=egui::Rect::from_center_size(pos(-84.0,-46.0),Vec2::new(75.0,19.0)*scale);
        p.rect_filled(side_label,6.0*scale,Color32::from_rgb(28,35,43));
        p.text(side_label.center(),Align2::CENTER_CENTER,"Side buttons",FontId::proportional(10.0*scale),side_color);
        self.layout.lighting_zone_rects[1]=Some(side_label);
        if ui.interact(side_label,ui.id().with("lighting_side_zone"),Sense::click()).clicked(){ self.lighting_tab=0; }
        let logo_color=Color32::from_rgb(self.logo_rgb[0],self.logo_rgb[1],self.logo_rgb[2]);
        let logo_center=pos(6.0,77.0);
        p.circle_filled(logo_center,22.0*scale,logo_color.gamma_multiply(0.16));
        p.circle_stroke(logo_center,12.0*scale,Stroke::new(3.0*scale,logo_color));
        p.line_segment([logo_center+Vec2::new(7.0,7.0)*scale,logo_center+Vec2::new(18.0,18.0)*scale],Stroke::new(3.0*scale,logo_color));
        let logo_rect=egui::Rect::from_center_size(logo_center,Vec2::splat(46.0*scale));
        self.layout.lighting_zone_rects[0]=Some(logo_rect);
        if ui.interact(logo_rect,ui.id().with("lighting_logo_zone"),Sense::click()).clicked(){self.lighting_tab=1;}
        p.text(pos(51.0,77.0),Align2::LEFT_CENTER,"Logo",FontId::proportional(10.0*scale),logo_color);
        ui.label(RichText::new("Illustrative button colors · two shared physical RGB zones").size(10.0).color(pal().muted));
    }

    fn lighting_controls(&mut self, ui: &mut egui::Ui) {
        section_label(ui, "Color controls");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                for (i, (label, tab)) in [("Side buttons", 0usize), ("Logo", 1usize), ("Advanced", 2usize)].iter().enumerate() {
                    let selected = self.lighting_tab == *tab;
                    let resp = ui.add(egui::Button::new(RichText::new(*label).size(11.5).color(if selected { pal().on_accent } else { pal().ink })).fill(if selected { pal().primary } else { pal().surface_alt }).corner_radius(8.0));
                    self.layout.lighting_tab_buttons[i] = Some(resp.rect);
                    if resp.clicked() { self.lighting_tab = *tab; if *tab == 2 && self.lighting_override_target.is_none() { self.select_lighting_override(self.core.active_group(), 0); } }
                }
            });
            ui.add_space(6.0);

            match self.lighting_tab {
                1 => {
                    section_label(ui, "Logo colour");
                    ui.horizontal(|ui| {
                        let changed = ui.color_edit_button_srgb(&mut self.logo_rgb).changed();
                        self.layout.lighting_color_picker = Some(ui.min_rect());
                        ui.monospace(Rgb::from_array(self.logo_rgb).hex());
                        if changed { self.sync_requested_lighting(); }
                    });
                    ui.add_space(4.0);
                    self.lighting_apply_row(ui);
                }
                2 => {
                    section_label(ui, "Button press feedback (Advanced)");
                    ui.label(RichText::new("Individual LEDs cannot be controlled independently. Press feedback changes the whole side zone for about a second.").size(10.5).color(pal().muted));
                    ui.add_space(4.0);
                    let active = self.core.active_group();
                    let edit_group = self.lighting_override_target.map(|(g, _)| g).unwrap_or(active).min(self.core.profile().groups.len().saturating_sub(1));
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("Group:").size(11.0).color(pal().muted));
                        self.layout.lighting_group_swatches.clear();
                        for g in 0..self.core.profile().groups.len() {
                            let color = self.core.group_color(g);
                            let rgb = Color32::from_rgb(color.r, color.g, color.b);
                            let selected = edit_group == g;
                            let resp = ui.add(egui::Button::new(RichText::new(format!("G{}", g + 1)).size(11.0).color(if selected { pal().ink } else { pal().muted })).fill(blend(rgb.gamma_multiply(0.5), pal().surface)).stroke(if selected { Stroke::new(1.5, rgb) } else { Stroke::NONE }).corner_radius(10.0));
                            self.layout.lighting_group_swatches.push(resp.rect);
                            if resp.clicked() { let btn = self.lighting_override_target.map(|(_, b)| b).unwrap_or(0); self.select_lighting_override(g, btn); }
                        }
                        if ui.small_button("Activate group").clicked() { self.core.switch_group(edit_group); self.sync_from_profile(); }
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new("Select a button override:").size(11.0).color(pal().muted));
                    self.layout.lighting_override_rows.clear();
                    egui::Grid::new("lighting_override_grid").spacing(Vec2::new(6.0, 6.0)).show(ui, |ui| {
                        for row in 0..3 {
                            for col in 0..4 {
                                let b = row * 4 + col;
                                let selected = self.lighting_override_target == Some((edit_group, b));
                                let has = self.core.button_color_override(edit_group, b).is_some();
                                let label = if has { format!("B{}\n●", b + 1) } else { format!("B{}", b + 1) };
                                let resp = ui.add(egui::Button::new(RichText::new(label).size(10.5).color(if selected { pal().on_accent } else { pal().ink })).fill(if selected { pal().primary } else if has { pal().surface_alt } else { pal().surface }).min_size(Vec2::new(44.0, 34.0)).corner_radius(8.0));
                                self.layout.lighting_override_rows.push(resp.rect);
                                if resp.clicked() {
                                    self.select_lighting_override(edit_group, b);
                                }
                            }
                            ui.end_row();
                        }
                    });
                    ui.add_space(6.0);
                    let (eg, eb) = self.lighting_override_target.unwrap_or((edit_group, 0));
                    let current = self.core.button_color_override(eg, eb);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("Override for G{} B{}:", eg + 1, eb + 1)).size(11.0).color(pal().ink));
                        if let Some(c) = current { ui.monospace(c.hex()); } else { ui.label(RichText::new("none (uses group colour)").size(10.5).color(pal().muted)); }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Colour:").size(11.0).color(pal().muted));
                        let _changed = ui.color_edit_button_srgb(&mut self.lighting_override_rgb).changed();
                        self.layout.lighting_color_picker = Some(ui.min_rect());
                        ui.monospace(Rgb::from_array(self.lighting_override_rgb).hex());
                    });
                    ui.horizontal_wrapped(|ui| {
                        let save = ui.add(egui::Button::new(RichText::new("Save override").strong().color(pal().on_accent)).fill(pal().accent).corner_radius(8.0));
                        self.layout.lighting_override_edit = Some(save.rect);
                        if save.clicked() {
                            let color = Rgb::from_array(self.lighting_override_rgb);
                            self.core.set_button_color_override(eg, eb, Some(color));
                            let previewed = self.core.preview_button_feedback(eg, eb, color);
                            self.set_status(true, format!("G{} B{} saved ({}){}", eg + 1, eb + 1, color.hex(), if previewed { " · previewing side lighting" } else { "" }));
                        }
                        if ui.button("Preview color").clicked() {
                            if !self.core.preview_button_feedback(eg, eb, Rgb::from_array(self.lighting_override_rgb)) {
                                self.set_status(false, "Activate this group and connect the mouse to preview");
                            }
                        }
                        if ui.button("Clear override").clicked() {
                            self.core.set_button_color_override(eg, eb, None);
                            self.lighting_override_rgb = self.core.group_color(eg).to_array();
                            self.set_status(true, format!("G{} B{} press feedback override cleared", eg + 1, eb + 1));
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(RichText::new("Overrides are stored in the profile. On press, the shared side zone briefly shows the override, then restores the active group colour. No write without a verified session.").size(10.0).color(pal().muted));
                }
                _ => {
                    section_label(ui, "Group side colours");
                    ui.label(RichText::new("Each group has its own side-zone colour. The logo is shared.").size(10.5).color(pal().muted));
                    ui.add_space(4.0);
                    let active = self.core.active_group();
                    self.layout.lighting_group_swatches.clear();
                    let mut clicked_group = None;
                    for g in 0..self.core.profile().groups.len() {
                        ui.horizontal(|ui| {
                            let is_active = g == active;
                            let color = self.core.group_color(g);
                            let rgb = Color32::from_rgb(color.r, color.g, color.b);
                            let (swatch_rect, swatch_resp) = ui.allocate_exact_size(Vec2::new(22.0, 22.0), Sense::click());
                            ui.painter().rect_filled(swatch_rect, 5.0, rgb);
                            ui.painter().rect_stroke(swatch_rect, 5.0, Stroke::new(if is_active { 2.0 } else { 1.0 }, if is_active { pal().primary } else { pal().surface_alt }), egui::StrokeKind::Middle);
                            self.layout.lighting_group_swatches.push(swatch_rect);
                            if swatch_resp.clicked() { clicked_group = Some(g); }
                            if ui.selectable_label(is_active, RichText::new(format!("Group {}  {}", g + 1, self.core.profile().group(g).name)).size(11.0).color(if is_active { pal().primary } else { pal().ink })).clicked() {
                                clicked_group = Some(g);
                            }
                            ui.monospace(color.hex());
                            if is_active { tag(ui, "ACTIVE", pal().accent_dark); }
                        });
                    }
                    if let Some(g) = clicked_group { self.core.switch_group(g); self.sync_from_profile(); }
                    ui.add_space(6.0);
                    section_label(ui, "Selected group side colour");
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("Group {}", active + 1)).size(11.0).color(pal().muted));
                        let changed = ui.color_edit_button_srgb(&mut self.side_rgb).changed();
                        self.layout.lighting_color_picker = Some(ui.min_rect());
                        ui.monospace(Rgb::from_array(self.side_rgb).hex());
                        if changed {
                            let color = Rgb::from_array(self.side_rgb);
                            self.core.set_group_color(active, color);
                            self.group_rgb[active] = self.side_rgb;
                            self.sync_requested_lighting();
                        }
                    });
                    ui.add_space(4.0);
                    self.lighting_apply_row(ui);
                }
            }

            ui.add_space(4.0);
            ui.label(RichText::new("Applies write only the volatile lighting resource; the handle stays open so the colour stays visible. No onboard profile or assignment write.").size(10.5).color(pal().muted));
    }

    fn lighting_apply_row(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if ui.button("Preview").clicked() { self.core.preview_lighting(self.zones()); }
            if ui.add_enabled(self.core.can_start_session() || self.core.session_active(), egui::Button::new("Apply to device")).clicked() {
                match self.core.apply_lighting(self.zones()) { Ok(summary) => self.set_status(true, format!("RGB applied: {summary}")), Err(e) => self.set_status(false, e) }
            }
            if ui.button("Baby blue").clicked() {
                self.logo_rgb = Rgb::BABY_BLUE.to_array();
                self.side_rgb = Rgb::BABY_BLUE.to_array();
                let active = self.core.active_group();
                self.group_rgb[active] = self.side_rgb;
                self.core.set_group_color(active, Rgb::from_array(self.side_rgb));
                self.sync_requested_lighting();
            }
        });
        ui.label(RichText::new(if self.core.legacy_mode() { "Legacy adapter: lighting preview only. Use ckb-next for RGB and DPI settings." } else if self.core.session_active() { "Apply uses the active session." } else { "Apply connects automatically when the Scimitar is available." }).size(10.5).color(pal().muted));
    }

    // ------------------------------------------------------------------
    // Advanced diagnostics
    // ------------------------------------------------------------------

    /// Session, output and restore controls. Deliberately not in the
    /// everyday mapping flow - they are maintenance controls.
    fn troubleshooting_panel(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            section_label(ui, "Troubleshooting");
            ui.label(
                RichText::new(
                    "Only needed for live remapping or lighting writes. Key output starts off and every session restores the mode it found.",
                )
                .size(10.5)
                .color(pal().muted),
            );
        ui.label(
            RichText::new("Device control")
                .strong()
                .size(12.0)
                .color(pal().ink),
        );
        ui.horizontal_wrapped(|ui| {
            let can_start = self.core.can_start_session();
            if ui
                .add_enabled(
                    can_start,
                    egui::Button::new(if self.core.session_active() {
                        "Session active"
                    } else {
                        "Start control session"
                    }),
                )
                .clicked()
                && !self.core.session_active()
            {
                match self.core.start_session() {
                    Ok(()) => self.set_status(true, "control session started (mode 2)"),
                    Err(e) => self.set_status(false, e),
                }
            }
            if self.core.session_active() && ui.button("Stop session / restore mode").clicked() {
                match self.core.stop_session() {
                    Ok(()) => self.set_status(true, "session stopped; prior mode restored"),
                    Err(e) => self.set_status(false, e),
                }
            }
            if self.core.output_enabled() {
                if ui.button("Disable key output").clicked() {
                    match self.core.set_output_enabled(false) {
                        Ok(()) => self.set_status(true, "output disabled; keys released"),
                        Err(e) => self.set_status(false, e),
                    }
                }
                if ui.button("Release all keys").clicked() {
                    self.core.release_all_output();
                }
            } else if ui
                .add_enabled(
                    self.core.selected().is_some() || self.core.legacy_ready(),
                    egui::Button::new("Enable key output"),
                )
                .clicked()
            {
                match self.core.set_output_enabled(true) {
                    Ok(()) => self.set_status(true, "output enabled (uinput keyboard)"),
                    Err(e) => self.set_status(false, e),
                }
            }
        });
        if let Some(error) = self.core.output_error() {
            ui.label(RichText::new(error).size(10.5).color(pal().error));
        }
        let session = match self.core.session() {
            Some(session) if session.is_active() && session.max_duration() == Duration::MAX => {
                format!(
                    "MODE 2  ·  no time limit  ·  prior {}  ·  heartbeat {}",
                    session.prior_mode(),
                    if session.mode_healthy() { "OK" } else { "FAILED" }
                )
            }
            Some(session) if session.is_active() => format!(
                "MODE 2  ·  {}s left  ·  prior {}",
                self.core
                    .session_remaining()
                    .map(|d| d.as_secs())
                    .unwrap_or(0),
                session.prior_mode()
            ),
            Some(session) => format!(
                "STOPPED  ·  last mode {:?}  ·  prior {}",
                session.last_mode(),
                session.prior_mode()
            ),
            None => "NO SESSION".to_string(),
        };
        ui.label(
            RichText::new(session)
                .strong()
                .size(11.0)
                .color(if self.core.session_active() {
                    pal().primary
                } else {
                    pal().muted
                }),
        );
        });
    }

    fn advanced_section(&mut self, ui: &mut egui::Ui) {
        card(ui, |ui| {
            egui::CollapsingHeader::new(
                RichText::new("Advanced diagnostics")
                    .strong()
                    .size(12.0)
                    .color(pal().primary),
            )
            .default_open(false)
            .show(ui, |ui| {
                self.advanced_contents(ui);
            });
        });
    }

    fn advanced_contents(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(
            RichText::new("Control transfer log")
                .strong()
                .size(12.0)
                .color(pal().ink),
        );
        ScrollArea::vertical()
            .id_salt("control_log")
            .max_height(150.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for entry in self.core.last_session_log() {
                    ui.horizontal_wrapped(|ui| {
                        ui.monospace(format!("{:>7.3}s", entry.at.as_secs_f64()));
                        ui.colored_label(log_kind_color(entry.kind), format!("{:?}", entry.kind));
                        ui.monospace(&entry.text);
                    });
                }
            });
        ui.add_space(6.0);
        ui.label(
            RichText::new("Event log")
                .strong()
                .size(10.0)
                .color(pal().ink),
        );
        let stats = self.core.decoder_stats();
        ui.label(
            RichText::new(format!(
                "reports ok {} / ignored {} / wrong header {} / short {}",
                stats.accepted_reports,
                stats.ignored_reports,
                stats.wrong_header_reports,
                stats.short_reports
            ))
            .size(10.5)
            .color(pal().muted),
        );
        ScrollArea::vertical()
            .id_salt("event_log")
            .max_height(150.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for event in self.core.events() {
                    ui.horizontal_wrapped(|ui| {
                        ui.monospace(format!("{:>7.3}s", event.at.as_secs_f64()));
                        ui.colored_label(kind_color(event.kind), format!("{:?}", event.kind));
                        ui.label(&event.text);
                    });
                }
            });
        ui.add_space(6.0);
        ui.label(
            RichText::new("Raw detection")
                .strong()
                .size(10.0)
                .color(pal().ink),
        );
        for line in &self.core.detection().raw {
            ui.monospace(line);
        }
        for note in &self.core.detection().notes {
            ui.label(RichText::new(note).color(pal().accent_dark));
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new("Permissions and paths")
                .strong()
                .size(10.0)
                .color(pal().ink),
        );
        egui::Grid::new("permissions_grid")
            .num_columns(2)
            .spacing([12.0, 3.0])
            .show(ui, |ui| {
                if let Some(device) = self.core.selected() {
                    permission_row(ui, "Control hidraw", device.control_hidraw.as_deref());
                    permission_row(ui, "Side hidraw", device.side_hidraw.as_deref());
                } else {
                    permission_row(ui, "Control hidraw", None);
                    permission_row(ui, "Side hidraw", None);
                }
                permission_row(ui, "uinput", Some(std::path::Path::new("/dev/uinput")));
                ui.label(RichText::new("Profiles").color(pal().muted));
                ui.monospace(self.core.profile_store().root().display().to_string());
                ui.end_row();
                ui.label(RichText::new("Control read").color(pal().muted));
                ui.monospace(self.read_strategy.label());
                ui.end_row();
            });
        ui.label(
            RichText::new("The app does not change permissions. See README for narrow example rules.")
                .size(10.5)
                .color(pal().muted),
        );
    }
}

// ----------------------------------------------------------------------
// Painting / small helpers
// ----------------------------------------------------------------------

/// Small per-user UI preferences, stored next to the profiles directory.
fn ui_prefs_path(store: &ProfileStore) -> Option<std::path::PathBuf> {
    store.root().parent().map(|dir| dir.join("ui.json"))
}

#[derive(Default, Clone)]
struct UiPrefs {
    theme: Option<ThemeName>,
    layout: Option<AppLayout>,
    /// Action expressions the user pinned in the action library, newest last.
    pinned_actions: Vec<String>,
    /// Recently applied actions, newest first.
    recent_actions: Vec<String>,
}

fn load_ui_prefs(store: &ProfileStore) -> UiPrefs {
    let Some(path) = ui_prefs_path(store) else {
        return UiPrefs::default();
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return UiPrefs::default();
    };
    #[derive(Default, serde::Deserialize)]
    struct Raw {
        #[serde(default)]
        theme: String,
        #[serde(default)]
        layout: String,
        #[serde(default)]
        pinned_actions: Vec<String>,
        #[serde(default)]
        recent_actions: Vec<String>,
    }
    let raw: Raw = serde_json::from_str(&text).unwrap_or_default();
    UiPrefs {
        theme: ThemeName::from_slug(&raw.theme),
        layout: AppLayout::from_slug(&raw.layout),
        pinned_actions: raw.pinned_actions,
        recent_actions: raw.recent_actions,
    }
}

fn save_ui_prefs(store: &ProfileStore, prefs: &UiPrefs) {
    let Some(path) = ui_prefs_path(store) else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    #[derive(serde::Serialize)]
    struct Raw<'a> {
        theme: &'a str,
        layout: &'a str,
        pinned_actions: &'a [String],
        recent_actions: &'a [String],
    }
    let raw = Raw {
        theme: prefs.theme.map(|theme| theme.slug()).unwrap_or_default(),
        layout: prefs.layout.map(|layout| layout.slug()).unwrap_or_default(),
        pinned_actions: &prefs.pinned_actions,
        recent_actions: &prefs.recent_actions,
    };
    let Ok(text) = serde_json::to_string_pretty(&raw) else {
        return;
    };
    let _ = std::fs::write(path, format!("{text}\n"));
}

fn apply_theme(ctx: &egui::Context) {
    let p = pal();
    ctx.all_styles_mut(|style| {
        style.animation_time = 0.16;
        style.spacing.item_spacing = Vec2::new(10.0, 6.0);
        style.spacing.button_padding = Vec2::new(12.0, 5.0);
        style.spacing.interact_size.y = 28.0;
        style.spacing.window_margin = Margin::same(16);
        style.spacing.menu_margin = Margin::same(8);
        style.spacing.indent = 18.0;
        style.text_styles.insert(
            egui::TextStyle::Heading,
            egui::FontId::proportional(20.0),
        );
        style.text_styles.insert(
            egui::TextStyle::Body,
            egui::FontId::proportional(13.0),
        );
        style.text_styles.insert(
            egui::TextStyle::Button,
            egui::FontId::proportional(12.5),
        );
        style.text_styles.insert(
            egui::TextStyle::Small,
            egui::FontId::proportional(11.0),
        );
        style.text_styles.insert(
            egui::TextStyle::Monospace,
            egui::FontId::monospace(12.0),
        );

        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = p.bg;
        visuals.window_fill = p.surface;
        visuals.extreme_bg_color = p.bg;
        visuals.faint_bg_color = p.surface_alt;
        visuals.override_text_color = Some(p.ink);
        visuals.hyperlink_color = p.accent;
        visuals.window_stroke = Stroke::new(1.0, p.surface_alt);

        visuals.widgets.noninteractive.bg_fill = p.surface;
        visuals.widgets.noninteractive.weak_bg_fill = p.surface;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.surface_alt);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.ink);
        visuals.widgets.noninteractive.corner_radius = 10.into();

        visuals.widgets.inactive.bg_fill = p.surface_alt;
        visuals.widgets.inactive.weak_bg_fill = p.surface_alt;
        visuals.widgets.inactive.bg_stroke = Stroke::NONE;
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.ink);
        visuals.widgets.inactive.corner_radius = 9.into();

        visuals.widgets.hovered.bg_fill = p.surface_alt;
        visuals.widgets.hovered.weak_bg_fill = p.surface_alt;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent_dark);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, p.ink);
        visuals.widgets.hovered.corner_radius = 9.into();

        visuals.widgets.active.bg_fill = p.accent;
        visuals.widgets.active.weak_bg_fill = p.accent;
        visuals.widgets.active.bg_stroke = Stroke::NONE;
        visuals.widgets.active.fg_stroke = Stroke::new(1.0, p.on_accent);
        visuals.widgets.active.corner_radius = 9.into();

        visuals.widgets.open.bg_fill = p.surface_alt;
        visuals.widgets.open.weak_bg_fill = p.surface_alt;
        visuals.widgets.open.bg_stroke = Stroke::new(1.0, p.accent_dark);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0, p.ink);
        visuals.widgets.open.corner_radius = 9.into();

        visuals.selection.bg_fill = p.primary.gamma_multiply(0.35);
        visuals.selection.stroke = Stroke::new(1.5, p.primary);
        visuals.window_corner_radius = 14.into();
        visuals.menu_corner_radius = 12.into();
        visuals.window_shadow = egui::epaint::Shadow {
            offset: [0, 10],
            blur: 30,
            spread: 0,
            color: Color32::from_black_alpha(160),
        };
        visuals.popup_shadow = visuals.window_shadow;

        style.visuals = visuals;
    });
}

fn card(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
    Frame::NONE
        .fill(pal().surface)
        .stroke(Stroke::new(1.0, pal().surface_alt))
        .corner_radius(9.0)
        .inner_margin(Margin::same(12))
        .show(ui, add);
}

/// Blend two opaque colors by weight, preserving actual configured RGB independently.
fn mix_rgb(base:Color32, accent:Color32, weight:f32)->Color32 {
    let c=|a:u8,b:u8| (a as f32*(1.-weight)+b as f32*weight).round() as u8;
    Color32::from_rgb(c(base.r(),accent.r()),c(base.g(),accent.g()),c(base.b(),accent.b()))
}

/// Twelve unambiguous slot colors for the selector UI. These are navigation
/// accents, intentionally independent of the user's saved device RGB colors.
fn group_accent(index:usize)->Color32 {
    const COLORS:[[u8;3];12]=[
        [231,91,92],   // coral
        [234,140,68],  // orange
        [215,179,62],  // amber
        [154,190,67],  // lime
        [70,183,112],  // emerald
        [42,176,154],  // jade
        [47,174,208],  // cyan
        [74,135,230],  // sapphire
        [116,111,225], // indigo
        [164,111,220], // violet
        [208,102,194], // magenta
        [228,102,142], // rose
    ];
    let [r,g,b]=COLORS[index%COLORS.len()];
    Color32::from_rgb(r,g,b)
}

/// Reserve the red UI key for the first exact Main name (case insensitive)
/// and assign each remaining slot its own non-red accent, without changing RGB.
fn group_accent_for_slot(index:usize,main_slot:Option<usize>)->Color32 {
    match main_slot {
        Some(main) if index==main => group_accent(0),
        Some(main) => group_accent(if index<main {index+1}else{index}),
        None => group_accent(index),
    }
}

#[cfg(test)]
mod group_key_palette_tests {
    use super::*;
    #[test]
    fn twelve_unique_accents_and_legible_names() {
        let colors:std::collections::HashSet<_>=(0..12).map(|i|group_accent(i).to_array()).collect();
        assert_eq!(colors.len(),12);
        for main in 0..12 {
            assert_eq!(group_accent_for_slot(main,Some(main)),group_accent(0));
            let colors:std::collections::HashSet<_>=(0..12).map(|i|group_accent_for_slot(i,Some(main)).to_array()).collect();
            assert_eq!(colors.len(),12);
        }
        for theme in [ThemeName::IvoryAtelier,ThemeName::MidnightNavy] {
            set_theme(theme);
            for i in 0..12 {
                for weight in [0.12,0.20,0.32] {
                    let bg=mix_rgb(pal().surface,group_accent(i),weight);
                    let fg=readable_on(bg);
                    let a=relative_luminance(bg);let b=relative_luminance(fg);
                    assert!((a.max(b)+0.05)/(a.min(b)+0.05)>=4.5);
                }
            }
        }
        set_theme(ThemeName::System);
    }
}

/// A keyboard-style group key: slot number and LED dot sit above the saved name.
/// Selected keys carry an inset tint, prominent border and explicit live marker.
fn group_key(ui:&mut egui::Ui,index:usize,name:&str,device_rgb:Color32,rgb:Color32,active:bool,width:f32)->egui::Response {
    let (rect,response)=ui.allocate_exact_size(Vec2::new(width,39.),Sense::click());
    let p=pal();
    let hover=response.hovered();
    let fill=mix_rgb(p.surface,rgb,if active {0.32} else if hover {0.20} else {0.12});
    let edge=mix_rgb(if active {p.primary}else{p.surface_alt},rgb,if active {0.85}else{0.44});
    let painter=ui.painter();
    painter.rect_filled(rect,7.,fill);
    painter.rect_stroke(rect,7.,Stroke::new(if active {1.8}else{1.0},edge),StrokeKind::Inside);
    if active {
        painter.rect_stroke(rect.shrink(2.5),5.,Stroke::new(1.0,mix_rgb(fill,rgb,0.35)),StrokeKind::Inside);
    }
    let dot=rect.left_top()+Vec2::new(10.,10.);
    painter.circle_filled(dot,3.8,rgb);
    painter.circle_stroke(dot,4.6,Stroke::new(0.8,mix_rgb(p.ink,rgb,0.55)));
    painter.text(rect.left_top()+Vec2::new(18.,5.),Align2::LEFT_TOP,format!("{:02}",index+1),FontId::monospace(10.),readable_on(fill));
    if active && width>=75. {
        painter.text(rect.right_top()+Vec2::new(-8.,5.),Align2::RIGHT_TOP,"ACTIVE",FontId::proportional(9.),p.ink);
    }
    let mut job=egui::text::LayoutJob::simple_singleline(name.to_owned(),FontId::proportional(12.5),readable_on(fill));
    job.wrap=egui::text::TextWrapping{max_width:(rect.width()-16.).max(10.),max_rows:1,break_anywhere:true,overflow_character:Some('…')};
    let text=painter.layout_job(job);
    painter.galley(rect.left_top()+Vec2::new(8.,20.),text,readable_on(fill));
    if response.has_focus() {painter.rect_stroke(rect.shrink(1.5),6.,Stroke::new(2.,p.primary),StrokeKind::Inside);}
    if hover {ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);}
    response.widget_info(||egui::WidgetInfo::selected(egui::Role::Button,true,active,format!("Group {}: {}",index+1,name)));
    response.on_hover_text(format!("{} · {}{}\nDevice side RGB #{:02X}{:02X}{:02X}",index+1,name,if active{" · active"}else{""},device_rgb.r(),device_rgb.g(),device_rgb.b()))
}

/// Small uppercase section label used inside cards.
fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .strong()
            .size(10.5)
            .color(pal().muted),
    );
}

/// A small non-interactive tinted pill.
fn tag(ui: &mut egui::Ui, text: &str, fg: Color32) {
    Frame::NONE
        .fill(fg.gamma_multiply(0.16))
        .corner_radius(6.0)
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).strong().size(10.5).color(fg));
        });
}

/// One small clickable chip that shows the single connection state.
fn status_chip(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), FontId::proportional(11.5), fg);
    let size = galley.size() + Vec2::new(20.0, 8.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    ui.painter().rect_filled(rect, 12.0, bg);
    ui.painter()
        .galley(rect.min + Vec2::new(10.0, 4.0), galley, fg);
    response.on_hover_text("Device status · click to rescan or open device settings")
}

fn nav_tab(ui: &mut egui::Ui, current: &mut Tab, value: Tab, label: &str) -> egui::Response {
    let selected = *current == value;
    let button = egui::Button::new(
        RichText::new(label)
            .size(12.0)
            .strong()
            .color(if selected {
                pal().on_accent
            } else {
                pal().ink
            }),
    )
    .fill(if selected {
        pal().primary
    } else {
        Color32::TRANSPARENT
    })
    .stroke(Stroke::NONE)
    .corner_radius(6.0)
    .min_size(Vec2::new(0.0, 30.0));
    let response = ui.add(button);
    if response.clicked() {
        *current = value;
    }
    response
}

fn mouse_glyph(ui: &mut egui::Ui, body: Color32, accent: Color32, line: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(44.0, 66.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 20.0, body);
    painter.rect_stroke(
        rect,
        20.0,
        Stroke::new(1.0, line),
        StrokeKind::Inside,
    );
    let center_x = rect.center().x;
    let top = rect.top() + 6.0;
    painter.line_segment(
        [
            egui::pos2(center_x, top),
            egui::pos2(center_x, top + 26.0),
        ],
        Stroke::new(1.0, line),
    );
    painter.rect_filled(
        egui::Rect::from_center_size(egui::pos2(center_x, top + 16.0), Vec2::new(6.0, 13.0)),
        3.0,
        accent,
    );
    for i in 0..3 {
        painter.circle_filled(
            egui::pos2(rect.right() - 8.0, rect.top() + 36.0 + i as f32 * 8.0),
            2.2,
            accent,
        );
    }
}

/// Read one key combination from this frame's input. `Some("")` means the
/// capture was cancelled with Escape; `None` means nothing complete arrived.
fn capture_chord(ui: &egui::Ui) -> Option<String> {
    let mut captured = None;
    ui.input(|input| {
        for event in &input.events {
            let egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } = event
            else {
                continue;
            };
            if *key == egui::Key::Escape && modifiers.is_none() {
                captured = Some(String::new());
                break;
            }
            let name = format!("{key:?}");
            let name = name
                .strip_prefix("Num")
                .map(str::to_string)
                .unwrap_or(name);
            let name = match name.as_str() {
                "ArrowUp" => "Up",
                "ArrowDown" => "Down",
                "ArrowLeft" => "Left",
                "ArrowRight" => "Right",
                "Quote" => "Apostrophe",
                "Backtick" => "Grave",
                "Equals" => "Equal",
                "OpenBracket" => "LeftBracket",
                "CloseBracket" => "RightBracket",
                other => other,
            };
            let Some(main) = Key::from_name(name) else {
                continue;
            };
            let mut parts = Vec::new();
            if modifiers.ctrl {
                parts.push("Ctrl".to_string());
            }
            if modifiers.shift {
                parts.push("Shift".to_string());
            }
            if modifiers.alt {
                parts.push("Alt".to_string());
            }
            if modifiers.mac_cmd || modifiers.command {
                parts.push("Meta".to_string());
            }
            parts.push(main.name().to_string());
            captured = Some(parts.join("+"));
            break;
        }
    });
    captured
}

/// Deterministic monogram colour per app category.
fn app_category_color(category: AppCategory) -> Color32 {
    match category {
        AppCategory::Internet => Color32::from_rgb(0x4F, 0x9D, 0xE8),
        AppCategory::Development => Color32::from_rgb(0x9B, 0x7B, 0xE8),
        AppCategory::Games => Color32::from_rgb(0xE8, 0x6B, 0x6B),
        AppCategory::Graphics => Color32::from_rgb(0xE8, 0x9B, 0x4F),
        AppCategory::Media => Color32::from_rgb(0xE8, 0x5F, 0xB0),
        AppCategory::Office => Color32::from_rgb(0x5F, 0xB0, 0xA8),
        AppCategory::Utilities => Color32::from_rgb(0x8F, 0xC1, 0x5F),
        AppCategory::System => Color32::from_rgb(0x8A, 0x93, 0xA1),
        AppCategory::Other => Color32::from_rgb(0xA7, 0x8B, 0xFA),
    }
}

fn recent(core: &AppCore, index: usize, now: Duration) -> bool {
    core.recent_press_age(index, now)
        .map(|age| age < TAP_FLASH)
        .unwrap_or(false)
}

fn permission_row(ui: &mut egui::Ui, label: &str, path: Option<&std::path::Path>) {
    ui.label(RichText::new(label).color(pal().muted));
    match path {
        Some(path) => ui.monospace(format!(
            "{} ({})",
            path.display(),
            path_status(path).describe()
        )),
        None => ui.monospace("not found"),
    };
    ui.end_row();
}

fn log_kind_color(kind: crate::session::ControlLogKind) -> Color32 {
    use crate::session::ControlLogKind;
    match kind {
        ControlLogKind::Error => pal().error,
        ControlLogKind::Write => pal().primary,
        ControlLogKind::Verify => pal().accent_dark,
        ControlLogKind::Read => pal().accent_dark,
        ControlLogKind::Open => pal().primary,
        ControlLogKind::Info => pal().muted,
    }
}

fn kind_color(kind: EventKind) -> Color32 {
    match kind {
        EventKind::Info => pal().muted,
        EventKind::Detection => pal().primary,
        EventKind::Session => pal().primary,
        EventKind::Input => pal().ink,
        EventKind::Output => pal().accent_dark,
        EventKind::Profile => pal().primary,
        EventKind::Warning => pal().accent_dark,
        EventKind::Error => pal().error,
    }
}

/// Native desktop OSD, not a second focusable window. Bounded queue keeps input responsive.
fn group_osd_worker()->mpsc::SyncSender<String> {
    let (tx,rx)=mpsc::sync_channel::<String>(1);
    std::thread::spawn(move || {
        while let Ok(mut text)=rx.recv() {
            while let Ok(newest)=rx.try_recv(){text=newest;}
            let shown=async_io::block_on(async {
                let connection=zbus::Connection::session().await?;
                connection.call_method(Some("org.kde.plasmashell"),"/org/kde/osdService",Some("org.kde.osdService"),"showText",&("input-mouse",text.as_str())).await?;
                Ok::<(),zbus::Error>(())
            }).is_ok();
            if !shown {
                let _=std::process::Command::new("notify-send").args(["--app-name=Q-Control","--expire-time=2000","--transient","--icon=input-mouse","Current shortcut group",text.as_str()]).status();
            }
        }
    });
    tx
}

impl eframe::App for QControlApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = self.now();
        if crate::signals::requested() {
            self.core.request_signal_shutdown();
        }
        self.poll_background_tasks();
        if self.pending_show {
            self.window_hidden = false;
            self.pending_show = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.core.shutdown_requested() {
            if self.on_close_requested() == CloseDecision::HideToTray {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
        }
        let before = self.core.activity_seq();
        self.core.tick(now);
        self.core.poll_input();
        self.sync_cluster_context();
        let after = self.core.activity_seq();
        let seq=self.core.group_osd_seq();
        if seq!=self.group_osd_seen {
            self.group_osd_seen=seq;
            let tx=self.group_osd_tx.get_or_insert_with(group_osd_worker);
            let _=tx.try_send(self.core.group_osd_text());
        }
        if after != before {
            // Paint the TAP/HELD state immediately; a rapid tap may already be
            // released by the time this frame is processed.
            ctx.request_repaint();
        }
        if self.core.shutdown_done() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        let repaint = if self.core.any_recent_press(now, TAP_FLASH) {
            Duration::from_millis(33)
        } else if self.core.session_active() {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(500)
        };
        ctx.request_repaint_after(repaint);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw_ui(ui);
    }
}
