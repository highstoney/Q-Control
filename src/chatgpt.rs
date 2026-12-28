use serde::Deserialize;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, SyncSender};

#[derive(Clone, Copy)]
pub enum Request { ChatGptToggle, DiscordChatGptSwitch }

pub struct Worker {
    pub requests: SyncSender<Request>,
    pub results: Receiver<Result<String, String>>,
}

impl Worker {
    // Serialize read/change pairs without blocking the mouse input loop.
    pub fn start() -> Self {
        let (requests, queue) = mpsc::sync_channel(8);
        let (tx, results) = mpsc::channel();
        std::thread::spawn(move || {
            for request in queue {
                let result = match request {
                    Request::ChatGptToggle => toggle(pactl),
                    Request::DiscordChatGptSwitch => switch_voice(pactl),
                };
                let message = match &result {
                    Ok(s) | Err(s) => s.clone(),
                };
                if tx.send(result).is_err() {
                    break;
                }
                let _ = Command::new("notify-send")
                    .args(["-a", "Q Control", "-t", "1800", "Q Control", &message])
                    .status();
            }
        });
        Self { requests, results }
    }
}

fn pactl(args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("pactl")
        .args(args)
        .output()
        .map_err(|e| format!("ChatGPT mic: cannot run pactl: {e}"))?;
    if !output.status.success() {
        return Err("ChatGPT mic: audio command failed. Check mute state.".into());
    }
    Ok(output.stdout)
}

#[derive(Deserialize)]
struct Stream {
    index: u32,
    mute: bool,
    properties: serde_json::Value,
}

fn toggle(mut run: impl FnMut(&[&str]) -> Result<Vec<u8>, String>) -> Result<String, String> {
    let data = run(&["-f", "json", "list", "source-outputs"])?;
    let mut streams: Vec<Stream> = serde_json::from_slice(&data)
        .map_err(|_| "ChatGPT mic: cannot read audio streams".to_string())?;
    // Chromium's generic input name is shared by many unrelated apps.
    streams.retain(|s| s.properties["application.process.binary"] == "ChatGPT");
    if streams.is_empty() {
        return Err("ChatGPT has no active microphone stream".into());
    }
    // Mixed states should always go to muted first.
    let mute = streams.iter().any(|s| !s.mute);
    for stream in streams {
        if stream.mute != mute {
            run(&[
                "set-source-output-mute",
                &stream.index.to_string(),
                if mute { "1" } else { "0" },
            ])?;
        }
    }
    Ok(if mute { "ChatGPT mic muted" } else { "ChatGPT mic unmuted" }.into())
}

fn streams(run: &mut impl FnMut(&[&str]) -> Result<Vec<u8>, String>) -> Result<Vec<Stream>, String> {
    serde_json::from_slice(&run(&["-f", "json", "list", "source-outputs"])?).map_err(|_| "Voice switch: cannot read audio streams".into())
}
fn is_app(stream: &Stream, binary: &str) -> bool {
    stream.properties["application.process.binary"] == binary
}
fn set_stream(run: &mut impl FnMut(&[&str]) -> Result<Vec<u8>, String>, index: u32, mute: bool) -> Result<(), String> {
    run(&["set-source-output-mute", &index.to_string(), if mute {"1"} else {"0"}]).map(|_| ())
}

/// Exclusive switch of *capture streams* only. Never touches sink playback or
/// global source mute. Re-read and verify identity/state before unmuting.
fn switch_voice(mut run: impl FnMut(&[&str]) -> Result<Vec<u8>, String>) -> Result<String, String> {
    let initial = streams(&mut run)?;
    if !initial.iter().any(|s| is_app(s,"Discord")) || !initial.iter().any(|s| is_app(s,"ChatGPT")) {
        return Err("Voice switch needs active Discord and ChatGPT microphone streams; no change made".into());
    }
    let discord_muted = initial.iter().filter(|s|is_app(s,"Discord")).all(|s|s.mute);
    let chat_active = initial.iter().filter(|s|is_app(s,"ChatGPT")).any(|s|!s.mute);
    let (mute_app,open_app) = if discord_muted && chat_active {("ChatGPT","Discord")} else {("Discord","ChatGPT")};
    // Mute the outgoing app first, then verify every outgoing stream is mute.
    for stream in initial.iter().filter(|s|is_app(s,mute_app)&&!s.mute) {
        let current=streams(&mut run)?;
        if !current.iter().any(|s|s.index==stream.index&&is_app(s,mute_app)) { return Err("Voice streams changed; switch cancelled before unmuting".into()); }
        set_stream(&mut run,stream.index,true)?;
    }
    let verified=streams(&mut run)?;
    if !verified.iter().any(|s|is_app(s,mute_app)) || verified.iter().any(|s|is_app(s,mute_app)&&!s.mute) || !verified.iter().any(|s|is_app(s,open_app)) {
        return Err("Voice switch could not confirm outgoing mute; no incoming stream enabled".into());
    }
    for stream in verified.iter().filter(|s|is_app(s,open_app)&&s.mute) {
        let current=streams(&mut run)?;
        if current.iter().any(|s|is_app(s,mute_app)&&!s.mute) || !current.iter().any(|s|is_app(s,mute_app)) || !current.iter().any(|s|s.index==stream.index&&is_app(s,open_app)) {
            return Err("Voice streams changed during switch; stopped before enabling another stream".into());
        }
        set_stream(&mut run,stream.index,false)?;
    }
    let final_state=streams(&mut run)?;
    if !final_state.iter().any(|s|is_app(s,mute_app)) || !final_state.iter().any(|s|is_app(s,open_app)) || final_state.iter().any(|s|is_app(s,mute_app)&&!s.mute) || !final_state.iter().filter(|s|is_app(s,open_app)).all(|s|!s.mute) { return Err("Voice switch could not verify final state; check both apps".into()); }
    Ok(format!("{open_app} mic active · {mute_app} muted"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_presses_only_change_chatgpt() {
        let mut muted = false;
        for expected in [true, false] {
            toggle(|args| {
                if args == ["-f", "json", "list", "source-outputs"] {
                    return Ok(serde_json::to_vec(&serde_json::json!([
                        {"index":1,"mute":muted,"properties":{"application.process.binary":"ChatGPT"}},
                        {"index":2,"mute":false,"properties":{"application.process.binary":"Discord"}},
                        {"index":3,"mute":false,"properties":{"application.name":"Chromium input"}}
                    ])).unwrap());
                }
                assert_eq!(args, ["set-source-output-mute", "1", if expected { "1" } else { "0" }]);
                muted = expected;
                Ok(vec![])
            }).unwrap();
            assert_eq!(muted, expected);
        }
    }

    #[test]
    fn exclusive_voice_switch_mutes_first_and_never_touches_other_apps() {
        let mut discord=false; let mut chat=true;
        for (want_chat,want_discord) in [(false,true),(true,false)] {
            let mut writes=Vec::new();
            switch_voice(|args| {
                if args==["-f","json","list","source-outputs"] {
                    return Ok(serde_json::to_vec(&serde_json::json!([
                      {"index":1,"mute":chat,"properties":{"application.process.binary":"ChatGPT"}},
                      {"index":2,"mute":discord,"properties":{"application.process.binary":"Discord"}},
                      {"index":3,"mute":false,"properties":{"application.process.binary":"Other"}}
                    ])).unwrap());
                }
                assert_eq!(args[0],"set-source-output-mute");
                let mute=args[2]=="1"; writes.push(mute);
                match args[1] {"1"=>chat=mute,"2"=>discord=mute,_=>panic!("other stream was changed")}
                assert!(chat||discord,"never both mics open during switch"); Ok(vec![])
            }).unwrap();
            assert_eq!(writes,vec![true,false]); assert_eq!((chat,discord),(want_chat,want_discord));
        }
    }
    #[test]
    fn missing_stream_or_mute_failure_never_unmutes() {
        assert!(switch_voice(|args| { assert_eq!(args[0],"-f"); Ok(b"[]".to_vec()) }).is_err());
        assert!(switch_voice(|args| {
            if args[0]=="-f" { return Ok(serde_json::to_vec(&serde_json::json!([
              {"index":1,"mute":true,"properties":{"application.process.binary":"ChatGPT"}},
              {"index":2,"mute":false,"properties":{"application.process.binary":"Discord"}}
            ])).unwrap()); }
            assert_eq!(args,["set-source-output-mute","2","1"]); Err("failed to mute".into())
        }).is_err());
    }

    #[test]
    fn no_stream_never_falls_back_to_system_mute() {
        assert!(toggle(|args| {
            assert_eq!(args[0], "-f");
            Ok(b"[]".to_vec())
        }).is_err());
    }
}
