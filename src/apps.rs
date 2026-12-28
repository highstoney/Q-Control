//! Discover installed applications from XDG desktop entries for the app
//! library. Everything here is read-only: a catalog entry carries the exact
//! argv that would be launched, and nothing is spawned by this module.

use crate::action::quote_arg;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Coarse bucket used to group the library, derived from the desktop entry's
/// `Categories` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AppCategory {
    Internet,
    Development,
    Games,
    Graphics,
    Media,
    Office,
    Utilities,
    System,
    Other,
}

impl AppCategory {
    pub const ALL: [AppCategory; 9] = [
        AppCategory::Internet,
        AppCategory::Development,
        AppCategory::Games,
        AppCategory::Graphics,
        AppCategory::Media,
        AppCategory::Office,
        AppCategory::Utilities,
        AppCategory::System,
        AppCategory::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AppCategory::Internet => "Internet",
            AppCategory::Development => "Development",
            AppCategory::Games => "Games",
            AppCategory::Graphics => "Graphics",
            AppCategory::Media => "Media",
            AppCategory::Office => "Office",
            AppCategory::Utilities => "Utilities",
            AppCategory::System => "System",
            AppCategory::Other => "Other",
        }
    }

    fn from_categories(categories: &str) -> Self {
        for item in categories.split(';') {
            let mapped = match item {
                "Network" | "WebBrowser" | "Email" | "Chat" | "InstantMessaging" | "IRCClient"
                | "Feed" | "FileTransfer" | "RemoteAccess" | "Telephony" => {
                    Some(AppCategory::Internet)
                }
                "Development" | "IDE" | "TextEditor" | "Debugger" | "GUIDesigner" => {
                    Some(AppCategory::Development)
                }
                "Game" | "ActionGame" | "AdventureGame" | "Emulator" => Some(AppCategory::Games),
                "Graphics" | "Photography" | "2DGraphics" | "3DGraphics" | "VectorGraphics"
                | "RasterGraphics" => Some(AppCategory::Graphics),
                "AudioVideo" | "Audio" | "Video" | "Player" | "Recorder" => {
                    Some(AppCategory::Media)
                }
                "Office" | "Spreadsheet" | "WordProcessor" | "Presentation" | "Calendar" => {
                    Some(AppCategory::Office)
                }
                "Utility" | "Calculator" | "Clock" | "Archive" | "FileManager" => {
                    Some(AppCategory::Utilities)
                }
                "System" | "Settings" | "Monitor" | "Security" | "PackageManager" => {
                    Some(AppCategory::System)
                }
                _ => None,
            };
            if let Some(category) = mapped {
                return category;
            }
        }
        AppCategory::Other
    }
}

/// One launchable application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    /// Desktop file id, e.g. `firefox.desktop` or `org.kde.konsole.desktop`.
    pub desktop_id: String,
    pub name: String,
    pub generic_name: String,
    pub comment: String,
    /// Exact argv, already field-code-expanded and terminal-wrapped.
    pub argv: Vec<String>,
    pub category: AppCategory,
    pub icon: String,
}

impl AppEntry {
    /// The editor text form: `Launch:` followed by quoted argv.
    pub fn launch_text(&self) -> String {
        let mut text = String::from("Launch:");
        for (index, arg) in self.argv.iter().enumerate() {
            if index > 0 {
                text.push(' ');
            }
            text.push_str(&quote_arg(arg));
        }
        text
    }

    /// What a monogram tile shows.
    pub fn monogram(&self) -> char {
        self.name
            .chars()
            .find(|c| c.is_alphanumeric())
            .unwrap_or('?')
            .to_ascii_uppercase()
    }
}

/// All discovered applications, de-duplicated by desktop file id.
#[derive(Clone, Debug, Default)]
pub struct AppCatalog {
    entries: Vec<AppEntry>,
}

impl AppCatalog {
    /// Scan the standard XDG application directories.
    pub fn scan() -> Self {
        Self::from_data_dirs(&data_dirs())
    }

    pub fn from_data_dirs(dirs: &[PathBuf]) -> Self {
        let mut by_id: BTreeMap<String, AppEntry> = BTreeMap::new();
        for dir in dirs {
            let Ok(read) = std::fs::read_dir(dir) else {
                continue;
            };
            let mut paths: Vec<PathBuf> = read
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension()
                        .map(|ext| ext.eq_ignore_ascii_case("desktop"))
                        .unwrap_or(false)
                })
                .collect();
            paths.sort();
            for path in paths {
                let Some(id) = path.file_name().map(|name| name.to_string_lossy().to_string())
                else {
                    continue;
                };
                // Earlier directories win (user over system).
                if by_id.contains_key(&id) {
                    continue;
                }
                if let Some(entry) = parse_desktop_file(&path, &id) {
                    by_id.insert(id, entry);
                }
            }
        }
        let mut entries: Vec<AppEntry> = by_id.into_values().collect();
        entries.sort_by(|a, b| {
            a.category
                .cmp(&b.category)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Self { entries }
    }

    pub fn entries(&self) -> &[AppEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Case-insensitive match over name, generic name, comment and argv.
    pub fn search(&self, needle: &str) -> Vec<&AppEntry> {
        let needle = needle.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.entries.iter().collect();
        }
        self.entries
            .iter()
            .filter(|entry| {
                entry.name.to_ascii_lowercase().contains(&needle)
                    || entry.generic_name.to_ascii_lowercase().contains(&needle)
                    || entry.comment.to_ascii_lowercase().contains(&needle)
                    || entry.argv.join(" ").to_ascii_lowercase().contains(&needle)
            })
            .collect()
    }

    /// Categories in display order that have at least one entry.
    pub fn groups(&self) -> Vec<(AppCategory, Vec<&AppEntry>)> {
        AppCategory::ALL
            .into_iter()
            .filter_map(|category| {
                let items: Vec<&AppEntry> = self
                    .entries
                    .iter()
                    .filter(|entry| entry.category == category)
                    .collect();
                (!items.is_empty()).then_some((category, items))
            })
            .collect()
    }
}

/// XDG application directories, user first. `XDG_DATA_HOME` and
/// `XDG_DATA_DIRS` are honoured with their specification defaults.
pub fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")));
    if let Some(home) = home {
        dirs.push(home.join("applications"));
    }
    let system = std::env::var_os("XDG_DATA_DIRS")
        .map(|value| value.to_string_lossy().to_string())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    for dir in system.split(':').filter(|dir| !dir.is_empty()) {
        dirs.push(PathBuf::from(dir).join("applications"));
    }
    dirs
}

/// Parse one desktop entry. Returns `None` for hidden, non-application, or
/// unusable entries (missing Exec, missing TryExec, no terminal available).
fn parse_desktop_file(path: &Path, id: &str) -> Option<AppEntry> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut in_desktop_entry = false;
    let mut name = String::new();
    let mut generic_name = String::new();
    let mut comment = String::new();
    let mut exec = String::new();
    let mut icon = String::new();
    let mut categories = String::new();
    let mut terminal = false;
    let mut no_display = false;
    let mut hidden = false;
    let mut try_exec = String::new();
    let mut entry_type = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key {
            "Type" => entry_type = value.to_string(),
            "Name" => name = value.to_string(),
            "GenericName" => generic_name = value.to_string(),
            "Comment" => comment = value.to_string(),
            "Exec" => exec = value.to_string(),
            "Icon" => icon = value.to_string(),
            "Categories" => categories = value.to_string(),
            "Terminal" => terminal = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => no_display = value.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
            "TryExec" => try_exec = value.to_string(),
            _ => {}
        }
    }
    if entry_type != "Application" || hidden || no_display || name.is_empty() || exec.is_empty() {
        return None;
    }
    if !try_exec.is_empty() && !in_path(&try_exec) {
        return None;
    }
    let mut argv = split_exec(&exec);
    // Drop empty tokens left behind by field-code removal.
    argv.retain(|arg| !arg.is_empty());
    if argv.is_empty() {
        return None;
    }
    if terminal {
        let terminal_argv = terminal_command();
        let mut wrapped = terminal_argv?;
        wrapped.extend(argv);
        argv = wrapped;
    }
    Some(AppEntry {
        desktop_id: id.to_string(),
        name,
        generic_name,
        comment,
        argv,
        category: AppCategory::from_categories(&categories),
        icon,
    })
}

/// How to run a `Terminal=true` entry. Prefers `xdg-terminal-exec`.
fn terminal_command() -> Option<Vec<String>> {
    if in_path("xdg-terminal-exec") {
        return Some(vec!["xdg-terminal-exec".to_string()]);
    }
    let term = std::env::var("TERMINAL").ok()?;
    if term.is_empty() {
        return None;
    }
    Some(vec![term, "-e".to_string()])
}

fn in_path(program: &str) -> bool {
    if program.contains('/') {
        return Path::new(program).is_file();
    }
    std::env::var_os("PATH")
        .map(|path| {
            std::env::split_paths(&path).any(|dir| {
                let candidate = dir.join(program);
                candidate.is_file()
            })
        })
        .unwrap_or(false)
}

/// Split an `Exec=` line the way the desktop entry spec describes: shell-like
/// quoting, backslash escapes, and removal of `%f`/`%u`/`%i` field codes.
fn split_exec(exec: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let mut quoted = false;
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    started = true;
                }
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            '%' => match chars.next() {
                Some('%') => {
                    current.push('%');
                    started = true;
                }
                // Placeholder arguments are dropped: the library never
                // launches with a file or URL by accident.
                Some(code) if "fFuUdDnNickvm".contains(code) => {}
                Some(other) => {
                    current.push('%');
                    current.push(other);
                    started = true;
                }
                None => {}
            },
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, id: &str, body: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(id), body).unwrap();
    }

    #[test]
    fn exec_splitting_handles_quotes_and_field_codes() {
        assert_eq!(
            split_exec("firefox %u"),
            vec!["firefox".to_string()]
        );
        assert_eq!(
            split_exec("\"/opt/My App/bin\" --new \"--window 2\" %F"),
            vec![
                "/opt/My App/bin".to_string(),
                "--new".to_string(),
                "--window 2".to_string()
            ]
        );
        assert_eq!(
            split_exec("env FOO=bar app --flag=%f"),
            vec![
                "env".to_string(),
                "FOO=bar".to_string(),
                "app".to_string(),
                "--flag=".to_string()
            ]
        );
    }

    #[test]
    fn catalog_reads_user_entries_first_and_skips_hidden_ones() {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("user");
        let system = dir.path().join("system");
        write(
            &user.join("applications"),
            "demo.desktop",
            "[Desktop Entry]\nType=Application\nName=Demo User\nExec=/bin/demo %u\nCategories=Development;\n",
        );
        write(
            &system.join("applications"),
            "demo.desktop",
            "[Desktop Entry]\nType=Application\nName=Demo System\nExec=/bin/demo\n",
        );
        write(
            &system.join("applications"),
            "hidden.desktop",
            "[Desktop Entry]\nType=Application\nName=Hidden\nExec=/bin/hidden\nNoDisplay=true\n",
        );
        write(
            &system.join("applications"),
            "browser.desktop",
            "[Desktop Entry]\nType=Application\nName=Browser\nExec=/bin/browser %U\nCategories=Network;WebBrowser;\n",
        );
        let catalog = AppCatalog::from_data_dirs(&[
            user.join("applications"),
            system.join("applications"),
        ]);
        let names: Vec<&str> = catalog.entries().iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"Demo User"));
        assert!(!names.contains(&"Demo System"));
        assert!(!names.contains(&"Hidden"));
        let browser = catalog
            .entries()
            .iter()
            .find(|entry| entry.name == "Browser")
            .unwrap();
        assert_eq!(browser.category, AppCategory::Internet);
        assert_eq!(browser.argv, vec!["/bin/browser".to_string()]);
    }

    #[test]
    fn search_matches_name_and_argv() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("applications"),
            "editor.desktop",
            "[Desktop Entry]\nType=Application\nName=Code Editor\nExec=/bin/code\nCategories=Development;\n",
        );
        let catalog = AppCatalog::from_data_dirs(&[dir.path().join("applications")]);
        assert_eq!(catalog.search("code").len(), 1);
        assert_eq!(catalog.search("editor").len(), 1);
        assert_eq!(catalog.search("nothing").len(), 0);
        assert_eq!(catalog.groups().len(), 1);
        assert_eq!(catalog.groups()[0].0, AppCategory::Development);
    }
}
