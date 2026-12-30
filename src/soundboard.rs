//! Optional, local-only Soundboard integration. Audio path and names are
//! never used as commands; every action is a fixed executable and pad number.
use crate::action::Action;
use std::path::{Path, PathBuf};

pub(crate) const PAD_COUNT: usize = 12;
const LAUNCHER: &str = "spiritus-soundboard";

#[derive(Clone, Debug)]
pub(crate) struct PadChoice {
    pub label: String,
    pub expression: String,
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|p| !p.is_empty()).map(PathBuf::from)
}

pub(crate) fn launcher() -> Option<PathBuf> {
    home().map(|p| p.join(".local/bin").join(LAUNCHER)).filter(|p| p.is_file())
}

fn config() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty()).map(PathBuf::from)
        .or_else(|| home().map(|p| p.join(".config")))
        .map(|p| p.join(LAUNCHER).join("board.json"))
}

fn names_from(path: &Path) -> Vec<String> {
    let names = std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() <= 65536)
        .and_then(|_| std::fs::read(path).ok())
        .and_then(|v| serde_json::from_slice::<serde_json::Value>(&v).ok());
    (0..PAD_COUNT).map(|i| {
        let name = names.as_ref().and_then(|x| x.get("pads")).and_then(|x| x.get(i))
            .and_then(|p| p.get("name")).and_then(|v| v.as_str()).unwrap_or("");
        let clean: String = name.chars().filter(|c| !c.is_control()).take(48).collect();
        if clean.trim().is_empty() { format!("Sound {}", i+1) } else { clean.trim().to_owned() }
    }).collect()
}

fn choices(program: &Path, names: &[String]) -> Vec<PadChoice> {
    let program = program.to_string_lossy().to_string();
    let mut pads: Vec<_> = (0..PAD_COUNT).map(|i| PadChoice {
        label: format!("{:02} · {}", i+1, names.get(i).cloned().unwrap_or_else(|| format!("Sound {}", i+1))),
        expression: Action::Launch(vec![program.clone(), "trigger".into(), (i+1).to_string()]).to_string(),
    }).collect();
    pads.push(PadChoice { label: "■ Stop All".into(),
        expression: Action::Launch(vec![program, "stop-all".into()]).to_string() });
    pads
}

pub(crate) fn read_names() -> Vec<String> {
    config().map(|p| names_from(&p)).unwrap_or_default()
}

pub(crate) fn library(names: &[String]) -> Option<Vec<PadChoice>> {
    let p = launcher()?;
    Some(choices(&p, names))
}

/// Only recognized typed pad actions get a display name. Names never enter argv.
pub(crate) fn named_label(argv: &[String], names: &[String]) -> Option<String> {
    let program = Path::new(argv.first()?).file_name()?.to_str()?;
    if program != LAUNCHER { return None; }
    match argv {
        [_, cmd, number] if cmd == "trigger" => {
            let n = number.parse::<usize>().ok()?;
            if !(1..=PAD_COUNT).contains(&n) { return None; }
            let name = names.get(n-1).filter(|s| !s.trim().is_empty()).cloned()
                .unwrap_or_else(|| format!("Sound {}", n));
            Some(name)
        }
        [_,cmd] if cmd == "stop-all" => Some("Stop All".into()),
        _ => None,
    }
}

pub(crate) fn short_label(argv: &[String]) -> Option<String> {
    named_label(argv, &[])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_typed_actions_and_no_command_in_names() {
        let path=Path::new("/home/example user/.local/bin/spiritus-soundboard");
        let choices=choices(path, &["Hello; $(something)".into()]);
        assert_eq!(choices.len(),13);
        assert!(choices[0].label.contains("Hello; $(something)"));
        assert_eq!(Action::parse(&choices[0].expression).unwrap(),
            Action::Launch(vec![path.to_string_lossy().into(), "trigger".into(), "1".into()]));
        assert_eq!(Action::parse(&choices[12].expression).unwrap(),
            Action::Launch(vec![path.to_string_lossy().into(), "stop-all".into()]));
    }
    #[test]
    fn tile_labels_follow_renames_without_changing_action() {
        let path = "/home/example/.local/bin/spiritus-soundboard";
        let action = Action::Launch(vec![path.into(), "trigger".into(), "2".into()]);
        let expression = action.to_string();
        let Action::Launch(argv) = &action else { panic!("executable action"); };
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("board.json");
        std::fs::write(&p, r#"{"pads":[{"name":"First"},{"name":"Original title"}]}"#).unwrap();
        assert_eq!(named_label(argv, &names_from(&p)).as_deref(), Some("Original title"));
        std::fs::write(&p, r#"{"pads":[{"name":"First"},{"name":"Renamed title"}]}"#).unwrap();
        assert_eq!(named_label(argv, &names_from(&p)).as_deref(), Some("Renamed title"));
        assert_eq!(action.to_string(), expression);
        assert_eq!(named_label(argv, &[]).as_deref(), Some("Sound 2"));
        assert!(named_label(&[path.into(), "trigger".into(), "13".into()], &[]).is_none());
        assert!(named_label(&[path.into(), "trigger".into(), "2".into(), "extra".into()], &[]).is_none());
        assert!(named_label(&["other-program".into(), "trigger".into(), "2".into()], &[]).is_none());
    }
    #[test]
    fn metadata_is_bounded_and_fallback_works() {
        let d=tempfile::tempdir().unwrap();
        let p=d.path().join("board.json");
        std::fs::write(&p,r#"{"pads":[{"name":"Shut up!"},{"name":"\n"}]}"#).unwrap();
        let names=names_from(&p);
        assert_eq!(names.len(),12);assert_eq!(&names[0],"Shut up!");assert_eq!(&names[1],"Sound 2");
        std::fs::write(&p,vec![b'a';65537]).unwrap();
        assert_eq!(names_from(&p)[0],"Sound 1");
    }
}
