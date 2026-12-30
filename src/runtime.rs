//! Application core: detection, control session, side-button decoding, chord
//! output and profile state, with all hardware behind injectable interfaces.
//!
//! The egui layer only calls this type. Tests and `--selftest` construct it with
//! fake detectors, fake control backends and fake key sinks, so no automated run
//! ever opens a real device or `/dev/uinput`.

use crate::action::{Action, GroupAction, ClusterAction, LayerAction, ProfileAction, SessionAction};
use crate::detect::{Detection, UsbMatch};
use crate::input::{SideDecoder, SideEvent, Transport};
use crate::keymap::KeyChord;
use crate::macro_seq::{MacroSequence, MACRO_TAP_MS};
use crate::lighting::{self, LightingRequest, Rgb};
use crate::output::{ChordEngine, KeySink, NullSink, OutputError};
use crate::profile::{Profile, ProfileError, ProfileStore};
use crate::session::{
    ControlLogEntry, ControlSession, HeartbeatOutcome, StopOutcome, StopReason,
};
use crate::usb::{ScimitarControl, UsbError};
use crate::{control_label, CONTROL_COUNT, DPI_CONTROL, SIDE_BUTTON_COUNT};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::Duration;

pub const EVENT_LOG_LIMIT: usize = 500;

/// A continuous DPI hold shows the current group.
pub const DPI_GROUP_HOLD: Duration = Duration::from_secs(3);
pub const GROUP_SELECT_WINDOW: Duration = Duration::from_secs(3);
const DPI_TAP_MAX:Duration=Duration::from_millis(400);
const DPI_TRIPLE_WINDOW:Duration=Duration::from_millis(1200);

/// Delay before the first automatic-session retry; it doubles after each
/// consecutive failure up to [`AUTO_RETRY_MAX`]. Retries are scheduled on the
/// core clock, so a failing device (e.g. a receiver whose paired mouse has
/// not woken yet) is re-probed at most once per delay, never in a busy loop.
const AUTO_RETRY_BASE: Duration = Duration::from_secs(1);
const AUTO_RETRY_MAX: Duration = Duration::from_secs(30);

/// Group-switch confirmation: one blink step and the number of steps
/// (off, on, off, on, off, final on).
const BLINK_STEP: Duration = Duration::from_millis(120);
const BLINK_STEPS: usize = 5;

/// How long a per-button lighting override stays on the shared side zone
/// after a button press, then restores the active group colour.
const BUTTON_FEEDBACK_RESTORE: Duration = Duration::from_millis(900);

/// Profile slot that always holds the latest settings, so a restart picks up
/// exactly where the last run left off.
pub const AUTOSAVE_PROFILE: &str = "autosave";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventKind {
    Info,
    Detection,
    Session,
    Input,
    Output,
    Profile,
    Warning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UiEvent {
    pub at: Duration,
    pub kind: EventKind,
    pub text: String,
}

/// One candidate in the priority order for a press, shown by the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolutionStep {
    /// Human source, e.g. `Layer 2 (held by B12)` or `Group 1 (active)`.
    pub source: String,
    pub action: Option<Action>,
    /// Whether this context is part of the live chain at all.
    pub active: bool,
    /// The step whose action is actually emitted.
    pub winner: bool,
}

/// Why a press resolves the way it does: the winner plus everything it
/// shadowed. Read-only; used by the editor's resolution panel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolution {
    pub control: usize,
    pub result: Option<Action>,
    pub steps: Vec<ResolutionStep>,
}

/// Hardware boundaries injected into [`AppCore`].
pub struct RuntimeDeps {
    pub detector: Box<dyn FnMut() -> Detection>,
    pub control_factory:
        Box<dyn Fn(&UsbMatch) -> Result<Box<dyn ScimitarControl>, UsbError>>,
    pub sink_factory: Box<dyn FnMut() -> Result<Box<dyn KeySink>, OutputError>>,
    /// Spawn an application by exact argv. Injected so tests never start a
    /// real process; production uses `std::process::Command` with no shell.
    pub launcher: Box<dyn FnMut(&[String]) -> Result<(), String>>,
    pub profile_store: ProfileStore,
    pub session_max: Duration,
    pub scan_interval: Duration,
    pub debounce: Duration,
    /// Start (and re-start after reconnect) a control session automatically.
    pub auto_session: bool,
}

/// A short on/off confirmation on the side zone after a group switch.
struct LightingBlink {
    started: Duration,
    /// Next step to apply. Even steps are "off", odd steps are "on"; the
    /// sequence ends on step 5 with the new group colour.
    step: usize,
    final_side: Rgb,
    logo: Rgb,
}

/// Synthetic chord-engine control id used for macro step taps. Macro steps
/// never collide with real side-button indices.
pub const MACRO_CONTROL_ID: usize = 100;

/// A macro runs as a plan of chord taps (held for [`MACRO_TAP_MS`]) and
/// delays, replayed `sequence.repeat` times.
enum MacroPlanStep {
    Chord(KeyChord),
    Delay(u64),
}

enum MacroPendingKind {
    /// The chord tap's hold ended; release it.
    ChordHoldDone,
    /// The current delay (or sequence pass) ended; move on.
    StepBoundary,
}

struct MacroRun {
    sequence: MacroSequence,
    control: usize,
    steps: Vec<MacroPlanStep>,
    index: usize,
    pass_left: u32,
    finished: bool,
    /// A scheduled future event: the time it is due, and what happens.
    pending: Option<(Duration, MacroPendingKind)>,
}

/// A pending per-button press feedback: the override colour for one
/// side button, to be written on the shared side zone and restored after
/// [`BUTTON_FEEDBACK_RESTORE`].
#[derive(Clone, Copy)]
struct ButtonPressFeedback {
    control: usize,
    color: Rgb,
    restore_at: Duration,
    last_write: Option<Duration>,
}

pub struct AppCore {
    chatgpt: Option<crate::chatgpt::Worker>,
    deps: RuntimeDeps,
    now: Duration,
    next_scan: Duration,
    detection_enabled: bool,
    detection: Detection,
    selected: Option<UsbMatch>,
    session: Option<ControlSession>,
    last_session_log: Vec<ControlLogEntry>,
    decoder: SideDecoder,
    chords: ChordEngine<Box<dyn KeySink>>,
    output_enabled: bool,
    /// Last failure while enabling key output (e.g. /dev/uinput permissions).
    output_error: Option<String>,
    held: [bool; CONTROL_COUNT],
    // One armed system action, tied to the original physical button and decoder generation.
    session_hold: Option<(usize, SessionAction, Duration, Duration, u64)>,
    recent_press: [Option<Duration>; CONTROL_COUNT],
    /// DPI gesture: physical modifier and bounded tap-to-select Cluster 1 mode.
    dpi_pressed_at: Option<Duration>,
    dpi_hold_fired: bool,
    dpi_taps:u8,
    dpi_first_tap:Option<Duration>,
    dpi_last_release:Option<Duration>,
    group_select_until: Option<Duration>,
    group_osd_seq: u64,
    dpi_consumed: bool,
    /// Three-flash confirmation on the side lighting zone after a group switch.
    lighting_blink: Option<LightingBlink>,
    /// Layers currently held / toggled, as bitmasks.
    layer_hold: u16,
    layer_toggle: u16,
    /// Which layer a control is holding down, so release clears exactly it.
    held_layer_by_control: [Option<u8>; CONTROL_COUNT],
    auto_session: bool,
    /// Set by a manual Stop so the next scan does not immediately restart.
    auto_suppressed: bool,
    /// Device an automatic-session retry is pending for, when it may be
    /// attempted, and how many consecutive attempts have failed. A pending
    /// retry exists only after a *failed* automatic start: successful starts,
    /// timeouts and device errors never create one, so their stop semantics
    /// are unchanged. Clearing it (device change, manual stop, successful
    /// start) cancels the retry; disabling detection only pauses it.
    auto_retry_target: Option<UsbMatch>,
    auto_retry_at: Option<Duration>,
    auto_retry_attempts: u32,
    /// Whether saved RGB should be reapplied through the verified session
    /// path when an automatic session starts: true when the profile was
    /// restored from the autosave slot at startup, when a saved profile is
    /// loaded, or when colours are explicitly applied. The zones themselves
    /// are always read from the current profile at restore time, so neither
    /// temporary group-blink frames nor stale zones from an earlier
    /// profile/session can be replayed.
    restore_saved_lighting: bool,
    activity_seq: u64,
    profile: Profile,
    /// Serialized profile last written to the autosave slot, so unchanged
    /// settings are never rewritten.
    last_saved_profile: Option<String>,
    /// The macro currently playing, if any. A macro only plays while it is
    /// explicitly started (a press on its binding); it is cancelled by
    /// stop_macro, group/layer changes, output changes, profile changes,
    /// session stop and shutdown.
    macro_run: Option<MacroRun>,
    /// Pending per-button press feedback (brief override colour on the
    /// shared side zone), if any.
    button_press_feedback: Option<ButtonPressFeedback>,
    events: VecDeque<UiEvent>,
    legacy_reader: Option<crate::legacy_ckb::Reader>,
    legacy_mode: bool,
    legacy_ready: bool,
    legacy_wait_release: bool,
    input_file: Option<File>,
    input_path: Option<PathBuf>,
    shutdown_requested: bool,
    shutdown_reason: StopReason,
    shutdown_done: bool,
}

impl AppCore {
    pub fn new(deps: RuntimeDeps, detection_enabled: bool) -> Self {
        let transport = Transport::Wired;
        let debounce = deps.debounce;
        let auto_session = deps.auto_session;
        let mut core = Self {
            chatgpt: None,
            deps,
            now: Duration::ZERO,
            next_scan: Duration::ZERO,
            detection_enabled,
            detection: Detection::default(),
            selected: None,
            session: None,
            last_session_log: Vec::new(),
            decoder: SideDecoder::new(transport, debounce),
            chords: ChordEngine::new(Box::new(NullSink)),
            output_enabled: false,
            output_error: None,
            held: [false; CONTROL_COUNT],
            session_hold: None,
            recent_press: [None; CONTROL_COUNT],
            dpi_pressed_at: None,
            dpi_hold_fired: false,
            dpi_taps:0,
            dpi_first_tap:None,
            dpi_last_release:None,
            group_select_until: None,
            group_osd_seq: 0,
            dpi_consumed:false,
            lighting_blink: None,
            layer_hold: 0,
            layer_toggle: 0,
            held_layer_by_control: [None; CONTROL_COUNT],
            auto_session,
            auto_suppressed: false,
            auto_retry_target: None,
            auto_retry_at: None,
            auto_retry_attempts: 0,
            restore_saved_lighting: false,
            activity_seq: 0,
            profile: Profile::empty("default"),
            last_saved_profile: None,
            macro_run: None,
            button_press_feedback: None,
            events: VecDeque::new(),
            legacy_reader: None,
            legacy_mode: false,
            legacy_ready: false,
            legacy_wait_release: false,
            input_file: None,
            input_path: None,
            shutdown_requested: false,
            shutdown_reason: StopReason::Shutdown,
            shutdown_done: false,
        };
        core.log(
            EventKind::Info,
            format!(
                "started: detection {}, key output disabled, no control session",
                if detection_enabled { "enabled" } else { "disabled" }
            ),
        );
        match core.deps.profile_store.load(AUTOSAVE_PROFILE) {
            Ok(profile) => {
                core.restore_saved_lighting = true;
                core.profile = profile;
                core.log(EventKind::Profile, "restored the settings from the last run");
            }
            Err(e) => {
                let exists = core
                    .deps
                    .profile_store
                    .list()
                    .map(|names| names.iter().any(|n| n == AUTOSAVE_PROFILE))
                    .unwrap_or(false);
                if exists {
                    core.log(
                        EventKind::Warning,
                        format!("could not restore the saved settings: {e}"),
                    );
                }
            }
        }
        // Persist schema migration on the first regular autosave, even when
        // the old profile already has all twelve groups.
        core.last_saved_profile = None;
        core.profile.ensure_cluster_one();
        core
    }

    // ------------------------------------------------------------------
    // Accessors used by the UI
    // ------------------------------------------------------------------

    pub fn now(&self) -> Duration {
        self.now
    }

    pub fn detection_enabled(&self) -> bool {
        self.detection_enabled
    }

    pub fn detection(&self) -> &Detection {
        &self.detection
    }

    pub fn selected(&self) -> Option<&UsbMatch> {
        self.selected.as_ref()
    }

    pub fn legacy_mode(&self)->bool { self.legacy_mode }
    pub fn legacy_ready(&self)->bool { self.legacy_ready }
    /// Explicit, mutually exclusive input adapter. The native USB detector and
    /// control factory are not used in this mode. No ckb commands are written.
    pub fn attach_legacy(&mut self,reader:crate::legacy_ckb::Reader)->Result<(),String> {
        if self.selected.is_some()||self.session_active()||self.detection_enabled {return Err("Stop native USB detection before attaching legacy adapter".into())}
        self.legacy_mode=true;self.legacy_ready=true;self.legacy_wait_release=false;self.legacy_reader=Some(reader);
        self.decoder.connect(Transport::Wired);
        self.set_output_enabled(true)?;
        self.log(EventKind::Detection,"Experimental ckb-next 1b8b notification adapter ready; hardware RGB/DPI settings unavailable");
        Ok(())
    }
    fn disconnect_legacy(&mut self,reason:&str) {
        self.legacy_reader=None;self.legacy_ready=false;self.legacy_wait_release=false;
        self.close_input_and_release();
        let _=self.set_output_enabled(false);
        self.log(EventKind::Warning,format!("Legacy input stopped: {reason}. Re-arm dedicated notification FIFO and relaunch in legacy mode."));
    }
    fn ingest_legacy_mask(&mut self,mask:u16,now:Duration) {
        if !self.legacy_mode||!self.legacy_ready{return}
        if !self.output_enabled {self.legacy_wait_release=mask!=0;return}
        if self.legacy_wait_release {if mask==0{self.legacy_wait_release=false}return}
        self.ingest_report(&crate::legacy_ckb::internal_report(mask),now);
    }

    pub fn session(&self) -> Option<&ControlSession> {
        self.session.as_ref()
    }

    pub fn session_active(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.is_active())
    }

    /// The Start button condition: a detected device and no active session.
    pub fn can_start_session(&self) -> bool {
        !self.session_active() && self.selected.is_some()
    }

    pub fn session_remaining(&self) -> Option<Duration> {
        self.session
            .as_ref()
            .filter(|s| s.is_active())
            .map(|s| s.remaining(self.now))
    }

    pub fn last_session_log(&self) -> &[ControlLogEntry] {
        if let Some(session) = &self.session {
            session.log()
        } else {
            &self.last_session_log
        }
    }

    pub fn output_enabled(&self) -> bool {
        self.output_enabled
    }

    pub fn held(&self) -> &[bool; CONTROL_COUNT] {
        &self.held
    }

    /// Monotonic counter bumped on every press/release, so the UI can repaint
    /// immediately instead of waiting for the next idle tick.
    pub fn activity_seq(&self) -> u64 {
        self.activity_seq
    }

    pub fn recent_press_age(&self, control: usize, now: Duration) -> Option<Duration> {
        self.recent_press
            .get(control)
            .copied()
            .flatten()
            .map(|at| now.saturating_sub(at))
    }

    pub fn any_recent_press(&self, now: Duration, window: Duration) -> bool {
        (0..CONTROL_COUNT).any(|i| {
            self.recent_press_age(i, now)
                .map(|age| age < window)
                .unwrap_or(false)
        })
    }

    pub fn requested_lighting(&self) -> LightingRequest {
        self.profile.lighting
    }

    pub fn profile(&self) -> &Profile {
        &self.profile
    }

    /// Mutable access to the live profile (used by the UI to edit overrides).
    pub fn profile_mut(&mut self) -> &mut Profile {
        &mut self.profile
    }

    pub fn events(&self) -> impl Iterator<Item = &UiEvent> {
        self.events.iter()
    }

    pub fn decoder_stats(&self) -> crate::input::DecoderStats {
        self.decoder.stats()
    }

    pub fn input_path(&self) -> Option<&PathBuf> {
        self.input_path.as_ref()
    }

    pub fn shutdown_done(&self) -> bool {
        self.shutdown_done
    }

    pub fn profile_store(&self) -> &ProfileStore {
        &self.deps.profile_store
    }

    // ------------------------------------------------------------------
    // Logging
    // ------------------------------------------------------------------

    fn log(&mut self, kind: EventKind, text: impl Into<String>) {
        let text = text.into();
        if self.events.len() >= EVENT_LOG_LIMIT {
            self.events.pop_front();
        }
        crate::eventlog::append(self.now, kind, &text);
        self.events.push_back(UiEvent {
            at: self.now,
            kind,
            text,
        });
    }

    // ------------------------------------------------------------------
    // Main loop
    // ------------------------------------------------------------------

    pub fn tick(&mut self, now: Duration) {
        self.now = now;
        self.autosave_profile();
        while let Some(result) = self.chatgpt.as_ref().and_then(|w| w.results.try_recv().ok()) {
            match result {
                Ok(message) => self.log(EventKind::Output, message),
                Err(message) => self.log(EventKind::Error, message),
            }
        }
        if self.shutdown_requested {
            self.perform_shutdown();
            return;
        }
        if self.detection_enabled && now >= self.next_scan {
            let detection = (self.deps.detector)();
            self.next_scan = now + self.deps.scan_interval;
            self.apply_detection(detection);
        }
        self.check_session_timeout();
        self.pump_auto_retry();
        self.pump_session_heartbeat();
        let events = self.decoder.tick(now);
        self.handle_side_events(events);
        self.check_dpi_hold(now);
        self.pump_lighting_blink(now);
        self.pump_session_hold(now);
        self.pump_macro(now);
        self.pump_button_press_feedback(now);
    }

    /// Expire the tap selector and display the current group on a continuous hold.
    fn check_dpi_hold(&mut self, now: Duration) {
        if self.group_select_until.is_some_and(|t| now >= t) {self.cancel_group_selection();self.log(EventKind::Profile,"Group selection cancelled (timeout)");}
        if self.dpi_pressed_at.is_some_and(|t|now.saturating_sub(t)>=DPI_GROUP_HOLD) && !self.dpi_consumed && !self.dpi_hold_fired && self.decoder.stats().last_mask.is_some_and(|mask|mask & (1 << DPI_CONTROL) != 0) {
            self.dpi_hold_fired=true;
            self.cancel_group_selection();
            self.show_group_osd();
            self.log(EventKind::Profile,"Current cluster and group displayed");
        }
    }

    pub fn group_osd_seq(&self)->u64 {self.group_osd_seq}
    pub fn group_osd_text(&self)->String {
        let cluster=self.profile.cluster_name(self.profile.active_cluster());
        if self.group_select_active(self.now) {return format!("{cluster} · Select group\nPress B1–B12 within 3 seconds");}
        let n=self.active_group();let name=&self.profile.group(n).name;
        format!("{cluster} · {} / 12\n{}",n+1,name)
    }
    fn show_group_osd(&mut self){self.group_osd_seq=self.group_osd_seq.wrapping_add(1);}

    pub fn group_select_active(&self, now: Duration) -> bool { self.group_select_until.is_some_and(|t| now < t) }

    fn reset_dpi_taps(&mut self){self.dpi_taps=0;self.dpi_first_tap=None;self.dpi_last_release=None;}
    pub fn cancel_group_selection(&mut self) { self.group_select_until=None;self.reset_dpi_taps(); }

    pub fn dpi_hold_fraction(&self, now: Duration) -> Option<f32> {
        self.group_select_until.map(|t|(t.saturating_sub(now).as_secs_f32()/GROUP_SELECT_WINDOW.as_secs_f32()).clamp(0.,1.)).or_else(|| {
            if self.dpi_consumed || self.dpi_hold_fired {return None;}
            self.dpi_pressed_at.map(|t|(now.saturating_sub(t).as_secs_f32()/DPI_GROUP_HOLD.as_secs_f32()).clamp(0.,1.))
        })
    }

    pub fn force_scan(&mut self) {
        if self.legacy_mode {return;}
        let detection = (self.deps.detector)();
        self.next_scan = self.now + self.deps.scan_interval;
        self.apply_detection(detection);
    }

    fn apply_detection(&mut self, detection: Detection) {
        let new_selected = detection.selected.clone();
        let old_selected = self.selected.clone();
        self.detection = detection;
        if old_selected == new_selected {
            // The selection is unchanged (e.g. the same receiver after the
            // mouse wakes from sleep), but a previously failed automatic
            // start may now be due for its scheduled retry.
            self.pump_auto_retry();
            return;
        }

        let change = match (&old_selected, &new_selected) {
            (Some(old), Some(new)) => format!(
                "device changed: {} -> {}",
                old.identity(),
                new.identity()
            ),
            (Some(old), None) => format!("device disconnected: {}", old.identity()),
            (None, Some(new)) => format!("device connected: {}", new.identity()),
            (None, None) => "no device".into(),
        };
        self.log(EventKind::Detection, change);
        // A new device or a reconnect re-arms automatic control and cancels
        // any retry pending for the previous selection; the new selection
        // gets an immediate attempt below.
        self.auto_suppressed = false;
        self.clear_auto_retry();

        if self.session_active() {
            self.terminate_session(StopReason::Reconnect);
        } else {
            self.close_input_and_release();
            if self.output_enabled {
                let _ = self.set_output_enabled(false);
            }
        }

        self.selected = new_selected.clone();
        match new_selected {
            Some(device) => {
                self.decoder.connect(device.transport);
                self.log(
                    EventKind::Detection,
                    format!(
                        "selected {} ({}) control hidraw {}, side hidraw {}",
                        device.transport.label(),
                        device.vid_pid(),
                        device
                            .control_hidraw
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "none".into()),
                        device
                            .side_hidraw
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_else(|| "none".into())
                    ),
                );
            }
            None => {
                self.log(
                    EventKind::Warning,
                    "no Scimitar detected; side-button output is inactive",
                );
            }
        }
        if self.auto_session && !self.auto_suppressed && self.selected.is_some() {
            self.start_auto_session();
        }
    }

    /// Connect immediately: start the bounded session and, if possible, the
    /// key output. Manual Stop suppresses this until the next device change.
    /// A failed start schedules a bounded-backoff retry for the same
    /// selection (see [`Self::pump_auto_retry`]); the retry goes through the
    /// same [`Self::start_session`] path, so no verification is bypassed.
    fn start_auto_session(&mut self) {
        self.start_auto_session_inner(true);
    }

    /// `restore_lighting` is false only from `apply_lighting`, which writes
    /// its zones itself immediately after starting, so they are not written
    /// twice.
    fn start_auto_session_inner(&mut self, restore_lighting: bool) {
        if self.session_active() {
            self.clear_auto_retry();
            return;
        }
        let Some(device) = self.selected.clone() else {
            self.clear_auto_retry();
            return;
        };
        match self.start_session() {
            Ok(()) => {
                self.clear_auto_retry();
                self.log(EventKind::Session, "automatic control session started on connect");
                if !self.output_enabled {
                    match self.set_output_enabled(true) {
                        Ok(()) => self.log(EventKind::Output, "automatic key output enabled"),
                        Err(e) => self.log(
                            EventKind::Warning,
                            format!("automatic key output could not be enabled: {e}"),
                        ),
                    }
                }
                if restore_lighting {
                    self.restore_saved_lighting();
                }
            }
            Err(e) => {
                if self.auto_session {
                    let delay = self.schedule_auto_retry(&device);
                    self.log(
                        EventKind::Warning,
                        format!(
                            "automatic control session could not start: {e}; retrying in {}s (attempt {})",
                            delay.as_secs(),
                            self.auto_retry_attempts
                        ),
                    );
                } else {
                    self.log(
                        EventKind::Warning,
                        format!("automatic control session could not start: {e}"),
                    );
                }
            }
        }
    }

    fn clear_auto_retry(&mut self) {
        self.auto_retry_target = None;
        self.auto_retry_at = None;
        self.auto_retry_attempts = 0;
    }

    /// Record the next retry for `device` after another consecutive failure:
    /// 1 s, 2 s, 4 s, ... capped at [`AUTO_RETRY_MAX`]. Returns the delay.
    fn schedule_auto_retry(&mut self, device: &UsbMatch) -> Duration {
        self.auto_retry_attempts = self.auto_retry_attempts.saturating_add(1);
        let shift = (self.auto_retry_attempts - 1).min(5);
        let delay = (AUTO_RETRY_BASE * (1u32 << shift)).min(AUTO_RETRY_MAX);
        self.auto_retry_target = Some(device.clone());
        self.auto_retry_at = Some(self.now + delay);
        delay
    }

    /// Attempt a due automatic-session retry. Runs while the same device
    /// stays selected and detection/auto are enabled; a manual stop,
    /// disabling detection, unplugging or switching device cancels or
    /// pauses it (see `set_detection_enabled` and `apply_detection`).
    fn pump_auto_retry(&mut self) {
        if self.shutdown_requested
            || !self.detection_enabled
            || !self.auto_session
            || self.auto_suppressed
            || self.session_active()
        {
            return;
        }
        let (Some(target), Some(at)) = (self.auto_retry_target.clone(), self.auto_retry_at)
        else {
            return;
        };
        if self.selected.as_ref() != Some(&target) {
            self.clear_auto_retry();
            return;
        }
        if self.now < at {
            return;
        }
        self.start_auto_session();
    }

    /// Reapply the profile's saved RGB zones on a freshly started automatic
    /// session, through the session's verified lighting path. Zones are
    /// read from the current profile, never from a cached earlier write.
    fn restore_saved_lighting(&mut self) {
        if !self.restore_saved_lighting {
            return;
        }
        let zones = self.profile.lighting.zones();
        let now = self.now;
        let result = match self.session.as_mut().filter(|s| s.is_active()) {
            Some(session) => session
                .apply_lighting(zones, now)
                .map(|report| report.status_summary())
                .map_err(|e| e.to_string()),
            None => return,
        };
        match result {
            Ok(summary) => self.log(
                EventKind::Output,
                format!(
                    "restored saved RGB (logo {}, side {}): {summary}",
                    zones[0].hex(),
                    zones[1].hex()
                ),
            ),
            Err(e) => self.log(
                EventKind::Warning,
                format!("saved RGB could not be restored on reconnect: {e}"),
            ),
        }
    }

    pub fn auto_session(&self) -> bool {
        self.auto_session
    }

    pub fn set_detection_enabled(&mut self, enabled: bool) {
        if self.legacy_mode {return;}
        if self.detection_enabled == enabled {
            return;
        }
        self.detection_enabled = enabled;
        if enabled {
            self.next_scan = self.now;
            // Resume a retry that was paused while detection was disabled.
            if self.auto_session
                && !self.auto_suppressed
                && !self.session_active()
                && self.auto_retry_target.is_some()
                && self.auto_retry_target == self.selected
            {
                self.auto_retry_at = Some(self.now);
            }
            self.log(EventKind::Detection, "detection enabled");
        } else {
            // Pause (do not cancel) any pending automatic-session retry.
            self.auto_retry_at = None;
            let had_output = self.output_enabled;
            if had_output {
                let _ = self.set_output_enabled(false);
            }
            self.log(
                EventKind::Detection,
                if had_output {
                    "detection disabled (current selection kept, no new scans); key output was disabled for safety"
                } else {
                    "detection disabled (current selection is kept; no new scans)"
                },
            );
        }
    }

    // ------------------------------------------------------------------
    // Control session
    // ------------------------------------------------------------------

    pub fn start_session(&mut self) -> Result<(), String> {
        if self.session_active() {
            return Err("a control session is already active".into());
        }
        let device = self
            .selected
            .clone()
            .ok_or_else(|| "no Scimitar detected".to_string())?;
        let control = (self.deps.control_factory)(&device).map_err(|e| e.to_string())?;
        let session =
            ControlSession::start(device, control, self.now, self.deps.session_max)
                .map_err(|e| e.to_string())?;
        let prior = session.prior_mode();
        self.log(
            EventKind::Session,
            format!("control session started; prior mode {prior}, mode 2 active"),
        );
        self.session = Some(session);
        self.auto_suppressed = false;
        self.clear_auto_retry();

        if let Err(e) = self.open_input() {
            self.log(
                EventKind::Warning,
                format!("session started but side-button input could not be opened: {e}"),
            );
        } else if let Some(path) = &self.input_path {
            self.log(
                EventKind::Session,
                format!("side-button input opened read-only: {}", path.display()),
            );
        }
        Ok(())
    }

    pub fn stop_session(&mut self) -> Result<(), String> {
        if !self.session_active() {
            return Err("no active control session".into());
        }
        self.auto_suppressed = true;
        self.clear_auto_retry();
        match self.terminate_session(StopReason::User) {
            Some(outcome @ StopOutcome::Failed { .. }) => Err(outcome.summary()),
            _ => Ok(()),
        }
    }

    fn check_session_timeout(&mut self) {
        let outcome = match self.session.as_mut() {
            Some(session) if session.expired(self.now) => {
                Some(session.stop(self.now, StopReason::Timeout))
            }
            _ => None,
        };
        if let Some(outcome) = outcome {
            self.after_session_stopped(outcome, "session timeout");
        }
    }

    /// Keep the device in software mode while the session is active. The
    /// session itself is the only owner of the control interface; Stop makes
    /// this a no-op immediately.
    fn pump_session_heartbeat(&mut self) {
        let now = self.now;
        let outcome = match self.session.as_mut() {
            Some(session) if session.is_active() => session.heartbeat(now),
            _ => None,
        };
        match outcome {
            None | Some(HeartbeatOutcome::Kept) => {}
            Some(HeartbeatOutcome::Recovered) => self.log(
                EventKind::Session,
                "mode heartbeat recovered software mode; lighting handle reopened and last colours reapplied",
            ),
            Some(HeartbeatOutcome::LightingFailed(e)) => self.log(
                EventKind::Warning,
                format!("mode recovered but lighting reapply failed: {e}"),
            ),
            Some(HeartbeatOutcome::Failed(e)) => self.log(
                EventKind::Warning,
                format!("mode heartbeat failed: {e}"),
            ),
        }
    }

    fn terminate_session(&mut self, reason: StopReason) -> Option<StopOutcome> {
        let outcome = self
            .session
            .as_mut()
            .map(|session| session.stop(self.now, reason));
        match &outcome {
            Some(outcome) => self.after_session_stopped(outcome.clone(), reason.label()),
            None => {
                self.close_input_and_release();
                if self.output_enabled {
                    let _ = self.set_output_enabled(false);
                }
            }
        }
        outcome
    }

    fn after_session_stopped(&mut self, outcome: StopOutcome, reason: &str) {
        self.cancel_runtime_overrides();
        self.log(
            EventKind::Session,
            format!("control session stopped ({reason}): {}", outcome.summary()),
        );
        if let Some(session) = &self.session {
            self.last_session_log = session.log().to_vec();
        }
        self.close_input_and_release();
        if self.output_enabled {
            let _ = self.set_output_enabled(false);
        }
    }

    fn open_input(&mut self) -> Result<(), String> {
        let path = self
            .selected
            .as_ref()
            .and_then(|d| d.side_hidraw.clone())
            .ok_or_else(|| "interface 2 hidraw node not found".to_string())?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .map_err(|e| {
                format!(
                    "open {} read-only: {e} (needs read access; see README)",
                    path.display()
                )
            })?;
        self.input_file = Some(file);
        self.input_path = Some(path);
        Ok(())
    }

    fn close_input_and_release(&mut self) {
        self.cancel_group_selection();self.dpi_pressed_at=None;self.dpi_hold_fired=false;self.dpi_consumed=true;
        self.session_hold = None;
        self.input_file = None;
        self.input_path = None;
        let events = self.decoder.disconnect();
        self.handle_side_events(events);
    }

    // ------------------------------------------------------------------
    // Side-button input
    // ------------------------------------------------------------------

    /// Read all currently available reports from interface 2 without blocking.
    pub fn poll_input(&mut self) {
        if self.legacy_mode {
            if let Some(reader)=self.legacy_reader.as_mut(){
                match reader.poll(){
                    Ok(masks)=>{for mask in masks{self.ingest_legacy_mask(mask,self.now);}},
                    Err(e)=>self.disconnect_legacy(&e),
                }
            }
            return;
        }
        let mut file = self.input_file.take();
        let mut reports = Vec::new();
        let mut read_error = None;
        if let Some(file) = file.as_mut() {
            let mut buf = [0u8; 256];
            loop {
                match file.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => reports.push(buf[..n].to_vec()),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => {
                        read_error = Some(e);
                        break;
                    }
                }
            }
        }
        if read_error.is_some() {
            file = None;
        }
        self.input_file = file;
        if let Some(e) = read_error {
            self.input_path = None;
            self.log(
                EventKind::Error,
                format!("side-button input read failed: {e}; releasing held keys"),
            );
            if self.session_active() {
                self.terminate_session(StopReason::DeviceError);
            } else {
                self.cancel_group_selection();self.dpi_pressed_at=None;self.dpi_hold_fired=false;self.dpi_consumed=true;
                let events = self.decoder.disconnect();
                self.handle_side_events(events);
                if self.output_enabled {
                    let _ = self.set_output_enabled(false);
                }
            }
        }
        for report in reports {
            self.ingest_report(&report, self.now);
        }
    }

    /// Feed one raw interface-2 report. Public for tests and the input reader.
    pub fn ingest_report(&mut self, report: &[u8], now: Duration) {
        self.now = now;
        self.check_dpi_hold(now);
        let events = self.decoder.ingest(report, now);
        // A raw release cancels immediately, even during release debounce.
        if let Some((index, _, _, _, _)) = self.session_hold {
            if self.decoder.stats().last_mask.is_none_or(|mask| mask & (1u16 << index) == 0) {
                self.session_hold = None;
            }
        }
        // A side press immediately after raw DPI release must see the tap's
        // selector even when the ordinary release debounce has not elapsed.
        if self.dpi_pressed_at.is_some() && self.decoder.stats().last_mask.is_some_and(|mask|mask & (1 << DPI_CONTROL)==0)
            && events.iter().any(|e|matches!(e,SideEvent::Press(b) if (*b as usize)<SIDE_BUTTON_COUNT)) {
            self.finish_dpi_gesture();
        }
        self.handle_side_events(events);
    }

    fn finish_dpi_gesture(&mut self) {
        let start=self.dpi_pressed_at.take();
        if let Some(start)=start.filter(|_|!self.dpi_consumed&&!self.dpi_hold_fired) {
            let short=self.now.saturating_sub(start)<=DPI_TAP_MAX;
            let within=self.dpi_first_tap.is_some_and(|first|self.now.saturating_sub(first)<=DPI_TRIPLE_WINDOW);
            if short && self.dpi_taps>0 && within {
                self.dpi_taps+=1;self.dpi_last_release=Some(self.now);
                if self.dpi_taps>=3 {
                    self.cancel_group_selection();
                    self.cycle_cluster();
                } else {
                    self.group_select_until=None;
                }
            } else if self.dpi_taps==0 {
                // A standalone short tap arms the group selector; only rapid taps
                // count towards the cluster gesture.
                if short {self.dpi_taps=1;self.dpi_first_tap=Some(start);self.dpi_last_release=Some(self.now);}
                self.group_select_until=Some(self.now+GROUP_SELECT_WINDOW);
                self.show_group_osd();
                self.log(EventKind::Profile,"Press side button 1–12 to select a group in the active cluster");
            } else {
                self.cancel_group_selection();
            }
        } else if start.is_some() {
            self.reset_dpi_taps();
        }
        self.dpi_consumed=false;self.dpi_hold_fired=false;
    }

    fn handle_side_events(&mut self, mut events: Vec<SideEvent>) {
        // If DPI and a side button arrive in the same report, arm DPI first.
        events.sort_by_key(|event| !matches!(event, SideEvent::Press(button) if *button as usize == DPI_CONTROL));
        for event in events {
            match event {
                SideEvent::Press(button) => {
                    let index = button as usize;
                    if index < CONTROL_COUNT {
                        self.held[index] = true;
                        self.recent_press[index] = Some(self.now);
                        self.activity_seq = self.activity_seq.wrapping_add(1);
                    }
                    if index < SIDE_BUTTON_COUNT
                        && self.lighting_blink.is_none()
                        && self.session.as_ref().is_some_and(|s| s.is_active())
                    {
                        self.request_button_press_feedback(index);
                    }
                    if index == DPI_CONTROL {
                        self.dpi_pressed_at=Some(self.now);self.dpi_hold_fired=false;self.dpi_consumed=false;
                        let rapid=self.dpi_last_release.is_some_and(|last|self.now.saturating_sub(last)<=DPI_TAP_MAX)
                            && self.dpi_first_tap.is_some_and(|first|self.now.saturating_sub(first)<=DPI_TRIPLE_WINDOW);
                        if self.group_select_active(self.now) {
                            self.group_select_until=None;
                            if !rapid {self.reset_dpi_taps();self.dpi_consumed=true;}
                            self.log(EventKind::Profile,"Group selection cancelled");
                        } else if !rapid {
                            self.reset_dpi_taps();
                        }
                        continue;
                    }
                    if index < SIDE_BUTTON_COUNT && self.dpi_pressed_at.is_some() && self.decoder.stats().last_mask.is_some_and(|mask|mask & (1 << DPI_CONTROL) != 0) {
                        // Physical modifier; stays available until raw DPI release.
                        self.dpi_consumed=true;
                        self.cancel_group_selection();
                        if index==self.active_group(){self.show_group_osd();}else{self.switch_group(index);}
                        continue;
                    }
                    if index < SIDE_BUTTON_COUNT && self.group_select_active(self.now) {
                        self.cancel_group_selection();if index==self.active_group(){self.show_group_osd();}else{self.switch_group(index);}continue;
                    }
                    self.dispatch_mapped_press(index);
                }
                SideEvent::Release(button) => {
                    let index = button as usize;
                    if index < CONTROL_COUNT {self.held[index]=false;if self.session_hold.is_some_and(|(button,..)|button==index){self.session_hold=None;}self.activity_seq=self.activity_seq.wrapping_add(1);}
                    if index==DPI_CONTROL {
                        self.finish_dpi_gesture();
                        continue;
                    }
                    self.release_mapped(index);
                }
            }
        }
    }

    fn dispatch_mapped_press(&mut self,index:usize) {
                    if index < CONTROL_COUNT && self.profile.cycle_control == Some(index) {
                        // The cycle shortcut takes precedence over that
                        // control's normal mapping; the group switch releases
                        // any held chord before the mappings change.
                        self.cycle_group();
                        return;
                    }
                    match self.resolve_action(index) {
                        Some(Action::Key(chord)) => self.press_chord(index, &chord),
                        Some(Action::Session(action)) => self.arm_session_hold(index, action),
                        Some(Action::Group(action)) => self.apply_group_action(action),
                        Some(Action::Cluster(action)) => self.apply_cluster_action(action),
                        Some(Action::Layer(action)) => {
                            if index < CONTROL_COUNT {
                                self.apply_layer_action(index, action);
                            }
                        }
                        Some(Action::Profile(action)) => self.apply_profile_action(action),
                        Some(action @ (Action::ChatGptMicToggle | Action::DiscordChatGptMicSwitch)) => {
                            let req = if action == Action::ChatGptMicToggle { crate::chatgpt::Request::ChatGptToggle } else { crate::chatgpt::Request::DiscordChatGptSwitch };
                            let worker = self.chatgpt.get_or_insert_with(crate::chatgpt::Worker::start);
                            if worker.requests.try_send(req).is_err() {
                                self.log(EventKind::Error, "Voice toggle busy or unavailable");
                            }
                        }
                        Some(Action::Launch(argv)) => self.launch_app(&argv),
                        Some(Action::Macro(sequence)) => self.start_macro(index, sequence),
                        Some(Action::Disabled) => self.log(
                            EventKind::Input,
                            format!("{} press consumed (Disabled)", control_label(index)),
                        ),
                        Some(Action::Passthrough) => self.log(
                            EventKind::Input,
                            format!("{} press (passthrough/default)", control_label(index)),
                        ),
                        None => self.log(
                            EventKind::Input,
                            format!("{} press (no mapping)", control_label(index)),
                        ),
                    }
    }
    fn release_mapped(&mut self,index:usize) {
                    if index < CONTROL_COUNT {
                        if let Some(layer) = self.held_layer_by_control[index].take() {
                            self.session_hold = None;
                            self.layer_hold &= !(1u16 << layer);
                            if self.output_enabled {
                                self.release_all_output();
                            }
                            self.log(
                                EventKind::Input,
                                format!(
                                    "{} released layer {}",
                                    control_label(index),
                                    layer + 1
                                ),
                            );
                        }
                    }
                    if self.output_enabled {
                        if let Err(e) = self.chords.release(index) {
                            self.log(
                                EventKind::Error,
                                format!(
                                    "{} release failed: {e}; disabling output",
                                    control_label(index)
                                ),
                            );
                            let _ = self.set_output_enabled(false);
                        } else {
                            self.log(
                                EventKind::Input,
                                format!("{} release", control_label(index)),
                            );
                        }
                    } else {
                        self.log(EventKind::Input, format!("{} release", control_label(index)));
                    }
    }

    fn arm_session_hold(&mut self, index: usize, action: SessionAction) {
        if index >= CONTROL_COUNT || !self.session_active() || !self.output_enabled {
            self.log(EventKind::Warning, "Session action not armed: verified device and enabled output required");
            return;
        }
        if self.session_hold.is_some() { self.session_hold = None; return; }
        self.session_hold = Some((index, action, self.now, self.now, self.decoder.generation()));
        self.log(EventKind::Input, format!("{}: hold 3 seconds to trigger {}", control_label(index), action.name()));
    }

    fn pump_session_hold(&mut self, now: Duration) {
        let Some((index, action, started, checked, generation)) = self.session_hold.take() else { return; };
        if !self.session_active() || !self.output_enabled || self.shutdown_requested || self.decoder.generation() != generation
            || !self.held[index] || !self.decoder.is_held(index)
            || self.decoder.stats().last_mask.is_none_or(|mask| mask & (1u16 << index) == 0)
            || self.resolve_action(index) != Some(Action::Session(action))
            || now.saturating_sub(checked) > Duration::from_secs(1) { return; }
        if now.saturating_sub(started) < Duration::from_secs(3) {
            self.session_hold = Some((index, action, started, now, generation));
            return;
        }
        // Exactly once per uninterrupted press; no sudo, force, arbitrary argv or real preview.
        self.log(EventKind::Input, format!("{} held 3 seconds: {}", control_label(index), action.name()));
        let argv = action.argv().iter().map(|arg| (*arg).to_string()).collect::<Vec<_>>();
        self.launch_app(&argv);
    }

    fn press_chord(&mut self, index: usize, chord: &KeyChord) {
        if self.output_enabled {
            match self.chords.press(index, chord) {
                Ok(()) => self.log(
                    EventKind::Input,
                    format!("{} press -> {} (uinput)", control_label(index), chord),
                ),
                Err(e) => {
                    self.log(
                        EventKind::Error,
                        format!(
                            "{} press failed for {}: {e}; disabling output",
                            control_label(index),
                            chord
                        ),
                    );
                    let _ = self.set_output_enabled(false);
                }
            }
        } else {
            self.log(
                EventKind::Input,
                format!(
                    "{} press -> {} (preview only; output disabled)",
                    control_label(index),
                    chord
                ),
            );
        }
    }

    /// Run a Launch action. Independent of key output (no uinput needed), but
    /// still only on an actual press. The argv is passed through untouched:
    /// no shell, no interpolation.
    fn launch_app(&mut self, argv: &[String]) {
        if argv.first().is_none_or(|program| program.is_empty()) {
            self.log(EventKind::Error, "launch refused: empty command");
            return;
        }
        let shown = argv.join(" ");
        match (self.deps.launcher)(argv) {
            Ok(()) => self.log(EventKind::Output, format!("launched {shown}")),
            Err(e) => self.log(
                EventKind::Error,
                format!("launch failed for {shown}: {e}"),
            ),
        }
    }

    /// Highest active layer: held layers win over toggled ones only by index,
    /// so the resolution is deterministic and visible in the UI.
    pub fn active_layer(&self) -> Option<usize> {
        let bits = (self.layer_hold | self.layer_toggle) & ((1u16 << crate::profile::LAYER_COUNT) - 1);
        if bits == 0 {
            None
        } else {
            Some(15 - bits.leading_zeros() as usize)
        }
    }

    fn resolve_action(&self, control: usize) -> Option<Action> {
        if self.profile.cycle_control == Some(control) { return Some(Action::Group(GroupAction::Next)); }
        if control == DPI_CONTROL {
            return self.profile.dpi_binding.clone();
        }
        if let Some(layer) = self.active_layer() {
            if let Some(action) = self.profile.layer_binding(layer, control) {
                return Some(action);
            }
        }
        self.profile.group_binding(control)
    }

    /// Which control is holding a layer down, if any (toggled layers have no
    /// single holder).
    pub fn layer_holder(&self, layer: usize) -> Option<usize> {
        self.held_layer_by_control
            .iter()
            .position(|held| *held == Some(layer as u8))
    }

    /// Every active layer, highest first, matching [`Self::active_layer`].
    fn active_layers(&self) -> Vec<usize> {
        let bits = (self.layer_hold | self.layer_toggle)
            & ((1u16 << crate::profile::LAYER_COUNT) - 1);
        (0..crate::profile::LAYER_COUNT)
            .rev()
            .filter(|layer| bits & (1u16 << layer) != 0)
            .collect()
    }

    /// Explain what a press of `control` would do right now: the live layer
    /// chain, then the active group, with the winner marked. This is the same
    /// resolution the input path uses, not a UI re-implementation.
    pub fn resolution(&self, control: usize) -> Resolution {
        let mut steps = Vec::new();
        if self.profile.cycle_control == Some(control) {
            steps.push(ResolutionStep { source: "Switch groups (global override)".into(), action: Some(Action::Group(GroupAction::Next)), active: true, winner: false });
        }
        if control == DPI_CONTROL {
            steps.push(ResolutionStep {
                source: "DPI binding".to_string(),
                action: self.profile.dpi_binding.clone(),
                active: true,
                winner: false,
            });
            if self.profile.cycle_control == Some(DPI_CONTROL) {
                steps.push(ResolutionStep {
                    source: "DPI tap or hold · select B1–B12".to_string(),
                    action: None,
                    active: true,
                    winner: false,
                });
            }
        } else {
            for layer in self.active_layers() {
                steps.push(ResolutionStep {
                    source: match self.layer_holder(layer) {
                        Some(holder) => {
                            format!("Layer {} (held by {})", layer + 1, control_label(holder))
                        }
                        None => format!("Layer {} (toggled)", layer + 1),
                    },
                    action: self.profile.layer_binding(layer, control),
                    active: true,
                    winner: false,
                });
            }
            steps.push(ResolutionStep {
                source: format!("Group {} (active)", self.active_group() + 1),
                action: self.profile.group_binding(control),
                active: true,
                winner: false,
            });
        }
        let result = self.resolve_action(control);
        if let Some(result) = &result {
            if let Some(step) = steps
                .iter_mut()
                .find(|step| step.active && step.action.as_ref() == Some(result))
            {
                step.winner = true;
            }
        }
        Resolution {
            control,
            result,
            steps,
        }
    }

    fn apply_group_action(&mut self, action: GroupAction) {
        match action {
            GroupAction::Next => {
                self.cycle_group();
            }
            GroupAction::Previous => {
                let previous =
                    (self.active_group() + self.profile.groups.len() - 1) % self.profile.groups.len();
                self.switch_group(previous);
            }
            GroupAction::Activate(index) => self.switch_group(index as usize),
        }
    }

    fn apply_cluster_action(&mut self,action:ClusterAction) {
        match action {
            ClusterAction::Next=>{self.cycle_cluster();},
            ClusterAction::Previous=>{let previous=(self.active_cluster()+self.profile.cluster_count()-1)%self.profile.cluster_count();self.switch_cluster(previous);},
            ClusterAction::Activate(index)=>{self.switch_cluster(index as usize);}
        }
    }

    fn apply_layer_action(&mut self, control: usize, action: LayerAction) {
        match action {
            LayerAction::Hold(layer) => {
                let bit = 1u16 << layer;
                if self.layer_hold & bit == 0 {
                    self.cancel_runtime_overrides();
                    self.layer_hold |= bit;
                    self.held_layer_by_control[control] = Some(layer);
                    if self.output_enabled {
                        self.release_all_output();
                    }
                    self.log(
                        EventKind::Profile,
                        format!(
                            "{} holds layer {} (active layer {})",
                            control_label(control),
                            layer + 1,
                            self.active_layer().map(|l| l + 1).unwrap_or(0)
                        ),
                    );
                }
            }
            LayerAction::Toggle(layer) => {
                self.layer_toggle ^= 1u16 << layer;
                self.cancel_runtime_overrides();
                if self.output_enabled {
                    self.release_all_output();
                }
                self.log(
                    EventKind::Profile,
                    format!(
                        "layer {} toggled {} (active layer {})",
                        layer + 1,
                        if self.layer_toggle & (1u16 << layer) != 0 { "on" } else { "off" },
                        self.active_layer().map(|l| l + 1).unwrap_or(0)
                    ),
                );
            }
        }
    }

    fn apply_profile_action(&mut self, action: ProfileAction) {
        let names = match self.deps.profile_store.list() {
            Ok(names) if !names.is_empty() => names,
            Ok(_) => {
                self.log(EventKind::Warning, "profile action: no saved profiles");
                return;
            }
            Err(e) => {
                self.log(EventKind::Error, format!("profile action failed: {e}"));
                return;
            }
        };
        let current = names
            .iter()
            .position(|name| name == &self.profile.name)
            .unwrap_or(0);
        let len = names.len() as isize;
        let delta = match action {
            ProfileAction::Next => 1,
            ProfileAction::Previous => -1,
        };
        let next = ((current as isize + delta) % len + len) % len;
        let name = names[next as usize].clone();
        match self.deps.profile_store.load(&name) {
            Ok(profile) => {
                self.set_profile(profile);
                self.log(
                    EventKind::Profile,
                    format!("profile action switched to '{name}'"),
                );
            }
            Err(e) => self.log(
                EventKind::Error,
                format!("profile action could not load '{name}': {e}"),
            ),
        }
    }

    // ------------------------------------------------------------------
    // Macros
    // ------------------------------------------------------------------

    /// Start playing a macro sequence on its triggering control's press.
    fn start_macro(&mut self, control: usize, sequence: MacroSequence) {
        if let Err(e) = sequence.validate() {
            self.log(
                EventKind::Error,
                format!("macro '{}' refused: {e}", sequence.name),
            );
            return;
        }
        // Only one run owns the synthetic chord ID: release it before replacement.
        self.cancel_macro();
        let steps = sequence
            .steps
            .iter()
            .map(|step| match step {
                crate::macro_seq::MacroStep::Chord(chord) => MacroPlanStep::Chord(chord.clone()),
                crate::macro_seq::MacroStep::Delay(ms) => MacroPlanStep::Delay(*ms),
            })
            .collect();
        self.log(
            EventKind::Input,
            format!(
                "{} press -> macro '{}' ({} steps, about {} ms)",
                control_label(control),
                sequence.name,
                sequence.steps.len(),
                sequence.estimated_duration_ms(),
            ),
        );
        let repeat = sequence.repeat;
        self.macro_run = Some(MacroRun {
            sequence,
            control,
            steps,
            index: 0,
            pass_left: repeat,
            finished: false,
            pending: None,
        });
    }

    /// Advance a running macro by `now`. Chord taps are pressed through the
    /// refcounted chord engine (synthetic control id) and held for
    /// [`MACRO_TAP_MS`] before release; delays wait their millisecond count.
    /// Without key output the steps are previewed (logged) only.
    fn pump_macro(&mut self, now: Duration) {
        let Some(mut run) = self.macro_run.take() else {
            return;
        };
        loop {
            // Settle a due scheduled event.
            if let Some((due, kind)) = &run.pending {
                if now < *due {
                    break;
                }
                match kind {
                    MacroPendingKind::ChordHoldDone => {
                        if self.output_enabled {
                            if let Err(e) = self.chords.release(MACRO_CONTROL_ID) {
                                self.log(
                                    EventKind::Error,
                                    format!(
                                        "macro '{}' chord release failed: {e}; disabling output",
                                        run.sequence.name
                                    ),
                                );
                                let _ = self.set_output_enabled(false);
                            }
                        }
                        run.pending = None;
                    }
                    MacroPendingKind::StepBoundary => {
                        run.pending = None;
                    }
                }
                continue;
            }
            if run.finished {
                break;
            }
            if run.index >= run.steps.len() {
                if run.pass_left > 1 {
                    run.pass_left -= 1;
                    run.index = 0;
                    continue;
                }
                run.finished = true;
                break;
            }
            match &run.steps[run.index] {
                MacroPlanStep::Chord(chord) => {
                    if self.output_enabled {
                        match self.chords.press(MACRO_CONTROL_ID, chord) {
                            Ok(()) => self.log(
                                EventKind::Input,
                                format!(
                                    "macro '{}' step ({}): {} tap (uinput)",
                                    run.sequence.name,
                                    control_label(run.control),
                                    chord
                                ),
                            ),
                            Err(e) => {
                                self.log(
                                    EventKind::Error,
                                    format!(
                                        "macro '{}' chord press failed: {e}; disabling output",
                                        run.sequence.name
                                    ),
                                );
                                let _ = self.set_output_enabled(false);
                                return;
                            }
                        }
                    } else {
                        self.log(
                            EventKind::Input,
                            format!(
                                "macro '{}' step ({}): {} tap (preview only; output disabled)",
                                run.sequence.name,
                                control_label(run.control),
                                chord
                            ),
                        );
                    }
                    run.index += 1;
                    run.pending =
                        Some((now + Duration::from_millis(MACRO_TAP_MS), MacroPendingKind::ChordHoldDone));
                }
                MacroPlanStep::Delay(ms) => {
                    run.index += 1;
                    run.pending =
                        Some((now + Duration::from_millis(*ms), MacroPendingKind::StepBoundary));
                }
            }
        }
        if !run.finished {
            self.macro_run = Some(run);
        }
    }

    /// Stop the running macro, if any: cancel it and release any pressed
    /// macro chord so no key stays held.
    pub fn stop_macro(&mut self) {
        self.cancel_macro();
    }

    fn cancel_runtime_overrides(&mut self) {
        self.session_hold = None;
        self.cancel_group_selection();
        self.cancel_macro();
        if let Some(feedback) = self.button_press_feedback.take() {
            if feedback.last_write.is_some() && self.session_active() && self.lighting_blink.is_none() {
                let logo = self.profile.lighting.logo;
                let side = self.profile.group(self.active_group()).color;
                if let Err(e) = self.write_lighting_zones([logo, side]) {
                    self.log(EventKind::Warning, format!("press feedback cancel restore failed: {e}"));
                }
            }
        }
    }

    fn cancel_macro(&mut self) {
        if let Some(run) = self.macro_run.take() {
            if !run.finished {
                if self.output_enabled {
                    let _ = self.chords.release(MACRO_CONTROL_ID);
                }
                self.log(
                    EventKind::Profile,
                    format!("macro '{}' cancelled", run.sequence.name),
                );
            }
        }
    }

    /// Request the press-feedback colour for a side button whose active
    /// group defines a per-button override. Rapid presses on the same
    /// button replace the pending colour; at most one pending feedback
    /// exists at a time (writes are throttled).
    fn request_button_press_feedback(&mut self, control: usize) {
        let Some(color) = self
            .profile
            .group(self.active_group())
            .button_color_overrides
            .get(control)
            .copied()
            .flatten()
        else {
            return;
        };
        self.queue_button_feedback(control, color);
    }

    /// Preview a draft or saved color without changing the saved group color.
    pub fn preview_button_feedback(&mut self, group: usize, control: usize, color: Rgb) -> bool {
        if group != self.active_group() || control >= SIDE_BUTTON_COUNT
            || !self.session_active() || self.lighting_blink.is_some() {
            return false;
        }
        self.queue_button_feedback(control, color);
        true
    }

    fn queue_button_feedback(&mut self, control: usize, color: Rgb) {
        if let Some(fb) = self.button_press_feedback.as_mut() {
            if fb.control == control && fb.color == color {
                fb.restore_at = self.now + BUTTON_FEEDBACK_RESTORE;
                return;
            }
        }
        if self.button_press_feedback.is_some() {
            // Restore an already-applied override before replacing it.
            if let Some(old) = self.button_press_feedback.take() {
                if old.last_write.is_some() {
                    let logo = self.profile.lighting.logo;
                    let side = self.profile.group(self.active_group()).color;
                    if let Err(e) = self.write_lighting_zones([logo, side]) {
                        self.log(EventKind::Warning, format!("press feedback replacement restore failed: {e}"));
                    }
                }
            }
        }
        self.button_press_feedback = Some(ButtonPressFeedback {
            control, color, restore_at: self.now + BUTTON_FEEDBACK_RESTORE, last_write: None,
        });
    }

    /// Apply once, starting the visible interval on the first successful write.
    /// A delayed application must never skip directly to restoring the group.
    fn pump_button_press_feedback(&mut self, now: Duration) {
        let Some(fb) = self.button_press_feedback else { return; };
        if !self.session_active() || self.lighting_blink.is_some() {
            self.button_press_feedback = None;
            return;
        }
        let logo = self.profile.lighting.logo;
        if fb.last_write.is_none() {
            match self.write_lighting_zones([logo, fb.color]) {
                Ok(()) => {
                    self.log(EventKind::Input, format!("button {} press feedback: side zone -> {}", control_label(fb.control), fb.color.hex()));
                    if let Some(pending) = self.button_press_feedback.as_mut() {
                        pending.last_write = Some(now);
                        pending.restore_at = now + BUTTON_FEEDBACK_RESTORE;
                    }
                }
                Err(e) => {
                    self.log(EventKind::Error, format!("press feedback write failed: {e}"));
                    self.button_press_feedback = None;
                }
            }
        } else if now >= fb.restore_at {
            let side = self.profile.group(self.active_group()).color;
            if let Err(e) = self.write_lighting_zones([logo, side]) {
                self.log(EventKind::Error, format!("press feedback restore failed: {e}"));
            }
            self.button_press_feedback = None;
        }
    }

    /// Whether a macro is currently playing, and its name for the UI.
    pub fn macro_running(&self) -> Option<&MacroSequence> {
        self.macro_run.as_ref().map(|run| &run.sequence)
    }

    // ------------------------------------------------------------------
    // Output
    // ------------------------------------------------------------------

    /// Explicit Enable/Disable. Output always starts disabled and is disabled
    /// again when the device, session or app goes away.
    /// Last failure while enabling key output, if any.
    pub fn output_error(&self) -> Option<&str> {
        self.output_error.as_deref()
    }

    pub fn set_output_enabled(&mut self, enabled: bool) -> Result<(), String> {
        let result = self.set_output_enabled_inner(enabled);
        match &result {
            Ok(()) if enabled => self.output_error = None,
            Err(e) if enabled => self.output_error = Some(e.clone()),
            _ => {}
        }
        result
    }

    fn set_output_enabled_inner(&mut self, enabled: bool) -> Result<(), String> {
        if enabled == self.output_enabled {
            return Ok(());
        }
        if enabled {
            if self.selected.is_none() && !self.legacy_ready {
                return Err("no verified input device detected".into());
            }
            let sink = (self.deps.sink_factory)().map_err(|e| e.to_string())?;
            self.chords.set_sink(sink);
            if let Err(e) = self.chords.set_enabled(true) {
                self.chords.set_sink(Box::new(NullSink));
                return Err(e.to_string());
            }
            self.output_enabled = true;
            self.log(
                EventKind::Output,
                "key output ENABLED: minimal uinput virtual keyboard",
            );
        } else {
            let result = self.chords.set_enabled(false);
            self.chords.set_sink(Box::new(NullSink));
            self.output_enabled = false;
            if self.legacy_mode {self.legacy_wait_release=self.decoder.stats().last_mask.is_some_and(|m|m!=0);self.close_input_and_release();self.decoder.connect(Transport::Wired);}
            self.cancel_runtime_overrides();
            self.log(
                EventKind::Output,
                "key output DISABLED; every held key was released",
            );
            result.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn release_all_output(&mut self) {
        let result = self.chords.release_all();
        match result {
            Ok(()) => self.log(EventKind::Output, "all output keys released"),
            Err(e) => self.log(
                EventKind::Error,
                format!("release-all reported: {e} (continued releasing)"),
            ),
        }
    }

    pub fn set_requested_lighting(&mut self, request: LightingRequest) {
        self.profile.lighting = request;
    }

    /// Show the exact lighting frames without opening or writing anything.
    pub fn preview_lighting(&mut self, zones: [Rgb; 2]) {
        let transport = self
            .selected
            .as_ref()
            .map(|d| d.transport)
            .unwrap_or(Transport::Wired);
        let open = lighting::frame(transport, &lighting::OPEN_PAYLOAD);
        let write = lighting::frame(transport, &lighting::write_payload(zones));
        let close = lighting::frame(transport, &lighting::CLOSE_PAYLOAD);
        self.log(
            EventKind::Output,
            format!(
                "RGB preview (no write): planar [{}] | open [{}] | write [{}] | close [{}]",
                crate::usb::hex(&lighting::planar_payload(zones)),
                crate::usb::hex(&open),
                crate::usb::hex(&write),
                crate::usb::hex(&close)
            ),
        );
    }

    /// Explicit user action: apply the requested colours. If no control
    /// session is active, one is started automatically when the device is
    /// available, so applying never requires a manual session start. This
    /// touches only the volatile lighting resource.
    pub fn apply_lighting(&mut self, zones: [Rgb; 2]) -> Result<String, String> {
        if self.legacy_mode{return Err("Legacy ckb-next mode: use ckb-next for RGB/DPI settings; Q-Control does not write them".into());}
        let now = self.now;
        // The applied colours become the profile's requested colours, so a
        // later reconnect restores exactly these zones from saved state;
        // if no session can start yet, the retry restores them from there.
        self.profile.lighting = LightingRequest::from_zones(zones);
        self.restore_saved_lighting = true;
        if !self.session_active() {
            self.start_auto_session_inner(false);
        }
        let result = match self.session.as_mut().filter(|s| s.is_active()) {
            Some(session) => session.apply_lighting(zones, now),
            None => return Err("no Scimitar connected".into()),
        };
        match result {
            Ok(report) => {
                let summary = report.status_summary();
                self.log(
                    EventKind::Output,
                    format!(
                        "RGB applied to volatile resource (no onboard save): logo {}, side {}; {summary}",
                        zones[0].hex(),
                        zones[1].hex()
                    ),
                );
                Ok(summary)
            }
            Err(e) => {
                self.log(EventKind::Error, format!("RGB apply failed: {e}"));
                Err(e.to_string())
            }
        }
    }

    pub fn preview_action(&mut self, button: usize, action: &Action) {
        self.log(
            EventKind::Output,
            format!(
                "preview {} -> {action} (no key output)",
                control_label(button)
            ),
        );
    }

    pub fn preview_mapping(&mut self, button: usize) {
        if let Some(action) = self.profile.binding(button) {
            self.log(
                EventKind::Output,
                format!(
                    "preview {} -> {action} (no key output)",
                    control_label(button)
                ),
            );
        } else {
            self.log(
                EventKind::Output,
                format!("preview {} -> unmapped (no key output)", control_label(button)),
            );
        }
    }

    // ------------------------------------------------------------------
    // Profiles
    // ------------------------------------------------------------------

    pub fn action(&self, button: usize) -> Option<Action> {
        self.profile.binding(button)
    }

    pub fn set_action(&mut self, button: usize, action: Option<Action>) {
        if button >= CONTROL_COUNT {
            return;
        }
        if self.output_enabled && self.held[button] {
            let _ = self.chords.release(button);
        }
        self.session_hold = None;
        self.profile.set_binding(button, action.clone());
        match action {
            Some(action) => self.log(
                EventKind::Profile,
                format!("{} mapping set to {action}", control_label(button)),
            ),
            None => self.log(
                EventKind::Profile,
                format!("{} mapping cleared", control_label(button)),
            ),
        }
    }

    pub fn layer_action(&self, layer: usize, button: usize) -> Option<Action> {
        self.profile.layer_binding(layer, button)
    }

    pub fn set_layer_action(&mut self, layer: usize, button: usize, action: Option<Action>) {
        if button >= crate::profile::GROUP_BINDING_COUNT {
            return;
        }
        if self.output_enabled && self.held[button] {
            let _ = self.chords.release(button);
        }
        self.session_hold = None;
        self.profile
            .set_layer_binding(layer, button, action.clone());
        match action {
            Some(action) => self.log(
                EventKind::Profile,
                format!("layer {} {} set to {action}", layer + 1, control_label(button)),
            ),
            None => self.log(
                EventKind::Profile,
                format!("layer {} {} cleared", layer + 1, control_label(button)),
            ),
        }
    }

    pub fn active_group(&self) -> usize {
        self.profile.active_group()
    }

    pub fn add_group(&mut self) -> Result<usize,String> {
        let index=self.profile.add_group().map_err(|e|e.to_string())?;
        self.log(EventKind::Profile,format!("Added group {}",index+1)); Ok(index)
    }
    pub fn rename_group(&mut self,index:usize,name:&str) -> Result<(),String> {
        self.profile.rename_group(index,name).map_err(|e|e.to_string())?;
        self.log(EventKind::Profile,format!("Renamed group {}",index+1)); Ok(())
    }
    pub fn group_color(&self, index: usize) -> Rgb {
        self.profile.group(index).color
    }

    pub fn set_group_color(&mut self, index: usize, color: Rgb) {
        if index >= self.profile.groups.len() {
            return;
        }
        self.profile.group_mut(index).color = color;
        if index == self.active_group() {
            self.profile.lighting.side = color;
        }
    }

    pub fn button_color_override(&self, group: usize, button: usize) -> Option<Rgb> {
        if group >= self.profile.groups.len() || button >= crate::profile::GROUP_BINDING_COUNT {
            return None;
        }
        self.profile.group(group).button_color_overrides[button]
    }

    pub fn set_button_color_override(&mut self, group: usize, button: usize, color: Option<Rgb>) {
        if group >= self.profile.groups.len() || button >= crate::profile::GROUP_BINDING_COUNT {
            return;
        }
        self.profile.group_mut(group).button_color_overrides[button] = color;
        self.log(
            EventKind::Profile,
            match color {
                Some(c) => format!("group {} {} press feedback {}", group + 1, control_label(button), c.hex()),
                None => format!("group {} {} press feedback cleared", group + 1, control_label(button)),
            },
        );
    }

    pub fn set_cycle_control(&mut self, control: Option<usize>) {
        if control.is_some_and(|c| c >= CONTROL_COUNT) {
            return;
        }
        self.session_hold = None;
        self.profile.cycle_control = control;
        self.log(
            EventKind::Profile,
            match control {
                Some(index) => format!("{} is the group-cycle shortcut", control_label(index)),
                None => "no group-cycle shortcut".into(),
            },
        );
    }

    pub fn active_cluster(&self)->usize {self.profile.active_cluster()}
    pub fn add_cluster(&mut self)->Result<usize,String>{self.profile.add_cluster().map_err(|e|e.to_string())}
    pub fn rename_cluster(&mut self,index:usize,name:&str)->Result<(),String>{self.profile.rename_cluster(index,name).map_err(|e|e.to_string())}
    pub fn cycle_cluster(&mut self)->usize {
        let next=(self.active_cluster()+1)%self.profile.cluster_count();
        if next==self.active_cluster(){self.cancel_group_selection();self.show_group_osd();}else{self.switch_cluster(next);}next
    }
    pub fn switch_cluster(&mut self,index:usize) {
        if self.profile.switch_cluster(index) {
            self.cancel_runtime_overrides();
            self.layer_hold=0;self.layer_toggle=0;self.held_layer_by_control=[None;CONTROL_COUNT];
            let side=self.profile.lighting.side;
            self.after_context_switch(self.active_group(),side);
        }
    }

    /// Switch groups. Held chords are released first, and only the side zone
    /// colour is requested; the logo colour is preserved.
    pub fn switch_group(&mut self, index: usize) {
        if self.profile.set_active_group(index) {
            self.cancel_runtime_overrides();
            self.after_group_switch(index);
        }
    }

    pub fn cycle_group(&mut self) -> usize {
        let next = self.profile.cycle_group();
        self.cancel_runtime_overrides();
        self.after_group_switch(next);
        next
    }

    fn after_group_switch(&mut self, index: usize) {
        let color=self.profile.group(index).color;self.after_context_switch(index,color);
    }

    fn after_context_switch(&mut self,index:usize,color:Rgb) {
        self.show_group_osd();
        if self.output_enabled {
            self.release_all_output();
        }
        let name = self.profile.group(index).name.clone();
        self.profile.lighting.side = color;
        self.log(
            EventKind::Profile,
            format!(
                "{} · shortcut group {} '{name}' active; side colour {} (logo preserved)",
                self.profile.cluster_name(self.active_cluster()),index + 1,
                color.hex()
            ),
        );
        if self.session_active() {
            self.start_group_blink(color);
        }
    }

    /// Flash the side zone three times in the new group colour as a
    /// confirmation, then leave it on. The logo colour is untouched.
    fn start_group_blink(&mut self, side: Rgb) {
        let logo = self.profile.lighting.logo;
        match self.write_lighting_zones([Rgb::new(0, 0, 0), Rgb::new(0, 0, 0)]) {
            Ok(()) => {
                self.lighting_blink = Some(LightingBlink {
                    started: self.now,
                    step: 1,
                    final_side: side,
                    logo,
                });
            }
            Err(e) => self.log(
                EventKind::Warning,
                format!("group colour could not be written: {e}"),
            ),
        }
    }

    fn pump_lighting_blink(&mut self, now: Duration) {
        let Some((started, mut step, final_side, logo)) = self
            .lighting_blink
            .as_ref()
            .map(|b| (b.started, b.step, b.final_side, b.logo))
        else {
            return;
        };
        if !self.session_active() {
            self.lighting_blink = None;
            return;
        }
        let due = (now.saturating_sub(started).as_millis() / BLINK_STEP.as_millis()) as usize;
        while step <= due.min(BLINK_STEPS) {
            let zones = if step % 2 == 1 {
                [logo, final_side]
            } else {
                [Rgb::new(0, 0, 0), Rgb::new(0, 0, 0)]
            };
            if let Err(e) = self.write_lighting_zones(zones) {
                self.log(
                    EventKind::Warning,
                    format!("group colour could not be written: {e}"),
                );
                self.lighting_blink = None;
                return;
            }
            step += 1;
        }
        match self.lighting_blink.as_mut() {
            Some(blink) if step <= BLINK_STEPS => blink.step = step,
            _ => self.lighting_blink = None,
        }
    }

    fn write_lighting_zones(&mut self, zones: [Rgb; 2]) -> Result<(), String> {
        let now = self.now;
        match self.session.as_mut().filter(|s| s.is_active()) {
            Some(session) => session
                .apply_lighting(zones, now)
                .map(|_| ())
                .map_err(|e| e.to_string()),
            None => Err("no active session".into()),
        }
    }

    pub fn set_profile(&mut self, mut profile: Profile) {
        profile.ensure_cluster_one();
        // A loaded profile's colours are its saved colours; the next
        // automatic session restores them from this profile, not any
        // zones cached under the previous one.
        self.restore_saved_lighting = true;
        self.cancel_runtime_overrides();
        if self.output_enabled {
            let _ = self.set_output_enabled(false);
        }
        self.layer_hold = 0;
        self.layer_toggle = 0;
        self.held_layer_by_control = [None; CONTROL_COUNT];
        self.profile = profile;
        self.log(
            EventKind::Profile,
            format!("profile '{}' applied", self.profile.name),
        );
    }

    pub fn save_profile(&mut self, name: &str) -> Result<PathBuf, String> {
        self.profile.name = name.to_string();
        self.profile
            .validate()
            .map_err(|e| e.to_string())?;
        let path = self
            .deps
            .profile_store
            .save(&self.profile)
            .map_err(|e| e.to_string())?;
        self.log(
            EventKind::Profile,
            format!("saved profile '{}' to {}", self.profile.name, path.display()),
        );
        Ok(path)
    }

    /// Persist the working profile whenever it changes, so assignments,
    /// colours and groups survive a restart without a manual save.
    fn autosave_profile(&mut self) {
        let mut snapshot = self.profile.clone();
        snapshot.name = AUTOSAVE_PROFILE.to_string();
        let Ok(current) = serde_json::to_string(&snapshot) else {
            return;
        };
        if self.last_saved_profile.as_deref() == Some(current.as_str()) {
            return;
        }
        match self.deps.profile_store.save(&snapshot) {
            Ok(_) => self.last_saved_profile = Some(current),
            Err(e) => {
                // Do not retry (or log) on every tick until something changes.
                self.last_saved_profile = Some(current);
                self.log(
                    EventKind::Warning,
                    format!("could not save the settings: {e}"),
                );
            }
        }
    }

    pub fn load_profile(&mut self, name: &str) -> Result<(), String> {
        let profile = self
            .deps
            .profile_store
            .load(name)
            .map_err(|e| e.to_string())?;
        self.set_profile(profile);
        Ok(())
    }

    pub fn list_profiles(&self) -> Result<Vec<String>, ProfileError> {
        self.deps.profile_store.list()
    }

    // ------------------------------------------------------------------
    // Shutdown
    // ------------------------------------------------------------------

    pub fn request_shutdown(&mut self) {
        self.shutdown_requested = true;
        self.shutdown_reason = StopReason::Shutdown;
    }

    /// Shutdown triggered by SIGTERM/SIGINT; the session log records the reason.
    pub fn request_signal_shutdown(&mut self) {
        self.shutdown_requested = true;
        self.shutdown_reason = StopReason::Signal;
    }

    pub fn shutdown_requested(&self) -> bool {
        self.shutdown_requested
    }

    fn perform_shutdown(&mut self) {
        if self.shutdown_done {
            return;
        }
        self.clear_auto_retry();
        self.legacy_reader=None;self.legacy_ready=false;
        self.cancel_runtime_overrides();
        if self.session_active() {
            let reason = self.shutdown_reason;
            self.terminate_session(reason);
        } else {
            self.close_input_and_release();
            if self.output_enabled {
                let _ = self.set_output_enabled(false);
            }
        }
        self.log(EventKind::Info, "shutdown complete");
        self.shutdown_done = true;
    }
}

impl Drop for AppCore {
    fn drop(&mut self) {
        if !self.shutdown_done {
            // Never abort on a double panic while unwinding. The shutdown is
            // best-effort in Drop; the explicit path reports errors normally.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.perform_shutdown()
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::output::{FakeSink, SinkEvent};
    use crate::DPI_CONTROL;
    use crate::usb::{FakeScimitar, SetBehavior};
    use std::sync::{Arc, Mutex};

    struct SharedControl(Arc<Mutex<FakeScimitar>>);

    impl ScimitarControl for SharedControl {
        fn transport(&self) -> Transport {
            self.0.lock().unwrap().transport
        }
        fn get_mode(&mut self) -> Result<u8, UsbError> {
            self.0.lock().unwrap().get_mode()
        }
        fn set_mode(&mut self, mode: u8) -> Result<(), UsbError> {
            self.0.lock().unwrap().set_mode(mode)
        }
        fn get_paired_pid(&mut self) -> Result<u16, UsbError> {
            self.0.lock().unwrap().get_paired_pid()
        }
        fn request(&mut self, payload: &[u8], response_len: usize) -> Result<Vec<u8>, UsbError> {
            self.0.lock().unwrap().request(payload, response_len)
        }
        fn close(&mut self) {
            self.0.lock().unwrap().close();
        }
    }

    struct SharedSink(Arc<Mutex<FakeSink>>);

    impl KeySink for SharedSink {
        fn press(&mut self, keycode: u16) -> Result<(), OutputError> {
            self.0.lock().unwrap().press(keycode)
        }
        fn release(&mut self, keycode: u16) -> Result<(), OutputError> {
            self.0.lock().unwrap().release(keycode)
        }
    }

    fn device(transport: Transport) -> UsbMatch {
        UsbMatch {
            transport,
            sysfs_dir: format!("/sys/test-{transport:?}").into(),
            vid: 0x1b1c,
            pid: match transport {
                Transport::Wired => 0x1bdb,
                Transport::Wireless => 0x1bdc,
            },
            manufacturer: None,
            product: None,
            serial: None,
            bus: 1,
            devnum: 2,
            control_interface: 1,
            protocol_target: transport.protocol_target(),
            control_usb_endpoints: vec![0x04, 0x84],
            control_hidraw: Some("/dev/hidraw-control".into()),
            side_hidraw: None,
        }
    }

    fn detection(device: Option<UsbMatch>) -> Detection {
        let mut d = Detection::default();
        match device.as_ref().map(|d| d.transport) {
            Some(Transport::Wired) => d.wired = device,
            Some(Transport::Wireless) => d.wireless = device,
            None => {}
        }
        d.selected = d.wired.clone().or_else(|| d.wireless.clone());
        d
    }

    struct Harness {
        core: AppCore,
        detection: Arc<Mutex<Detection>>,
        control: Arc<Mutex<FakeScimitar>>,
        sink: Arc<Mutex<FakeSink>>,
        sink_creations: Arc<Mutex<usize>>,
        launched: Arc<Mutex<Vec<Vec<String>>>>,
        _dir: tempfile::TempDir,
    }

    fn harness(initial: Option<UsbMatch>, debounce: Duration) -> Harness {
        harness_with(initial, debounce, false, Duration::from_secs(30))
    }

    fn harness_with(
        initial: Option<UsbMatch>,
        debounce: Duration,
        auto_session: bool,
        session_max: Duration,
    ) -> Harness {
        let detection = Arc::new(Mutex::new(detection(initial.clone())));
        let control = Arc::new(Mutex::new(FakeScimitar::new(
            initial.map(|d| d.transport).unwrap_or(Transport::Wired),
        )));
        let sink = Arc::new(Mutex::new(FakeSink::default()));
        let sink_creations = Arc::new(Mutex::new(0usize));
        let launched = Arc::new(Mutex::new(Vec::new()));
        let dir = tempfile::tempdir().unwrap();
        let deps = RuntimeDeps {
            detector: {
                let detection = detection.clone();
                Box::new(move || detection.lock().unwrap().clone())
            },
            control_factory: {
                let control = control.clone();
                Box::new(move |_| Ok(Box::new(SharedControl(control.clone())) as Box<dyn ScimitarControl>))
            },
            sink_factory: {
                let sink = sink.clone();
                let creations = sink_creations.clone();
                Box::new(move || {
                    *creations.lock().unwrap() += 1;
                    Ok(Box::new(SharedSink(sink.clone())) as Box<dyn KeySink>)
                })
            },
            launcher: {
                let launched = launched.clone();
                Box::new(move |argv| {
                    launched.lock().unwrap().push(argv.to_vec());
                    Ok(())
                })
            },
            profile_store: ProfileStore::new(dir.path().join("profiles")),
            session_max,
            scan_interval: Duration::from_secs(1),
            debounce,
            auto_session,
        };
        let mut core = AppCore::new(deps, true);
        core.tick(Duration::ZERO);
        Harness {
            core,
            detection,
            control,
            sink,
            sink_creations,
            launched,
            _dir: dir,
        }
    }

    fn press(core: &mut AppCore, button: u8, mask_high: bool, now: Duration) {
        let transport = core.selected().unwrap().transport;
        let mut mask = 1u16 << button;
        if mask_high {
            mask |= 1 << 11;
        }
        let word = (mask as u32) << 5;
        let header = transport.expected_header();
        let mut report = vec![header[0], header[1]];
        report.extend_from_slice(&word.to_le_bytes());
        report.extend_from_slice(&[0, 0]);
        core.ingest_report(&report, now);
    }

    /// Full-state report for an arbitrary combination of side bits.
    fn press_mask(core: &mut AppCore, mask: u16, now: Duration) {
        let transport = core.selected().unwrap().transport;
        let word = (mask as u32) << 5;
        let header = transport.expected_header();
        let mut report = vec![header[0], header[1]];
        report.extend_from_slice(&word.to_le_bytes());
        report.extend_from_slice(&[0, 0]);
        core.ingest_report(&report, now);
    }

    fn release_report(core: &mut AppCore, now: Duration) {
        let transport = core.selected().unwrap().transport;
        let header = transport.expected_header();
        let mut report = vec![header[0], header[1]];
        report.extend_from_slice(&0u32.to_le_bytes());
        report.extend_from_slice(&[0, 0]);
        core.ingest_report(&report, now);
    }

    #[test]
    fn hotplug_loss_releases_keys_and_stops_session() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.set_action(0, Some(Action::Key(KeyChord::parse("Ctrl+F13").unwrap())));
        h.core.start_session().unwrap();
        h.core.set_output_enabled(true).unwrap();
        press(&mut h.core, 0, false, Duration::from_millis(1));
        assert!(!h.sink.lock().unwrap().pressed().is_empty());
        assert_eq!(h.control.lock().unwrap().mode, 2);

        *h.detection.lock().unwrap() = detection(None);
        h.core.tick(Duration::from_secs(1));

        let (pressed, events) = {
            let sink = h.sink.lock().unwrap();
            (sink.pressed(), sink.events.clone())
        };
        assert!(pressed.is_empty(), "still pressed: {pressed:?}; events: {events:?}");
        assert_eq!(h.control.lock().unwrap().mode, 1);
        assert!(!h.core.output_enabled());
        assert!(!h.core.session_active());
        assert!(h.core.selected().is_none());
    }

    #[test]
    fn toggle_output_starts_disabled_and_creates_sink_only_on_enable() {
        let mut h = harness(Some(device(Transport::Wireless)), Duration::ZERO);
        assert!(!h.core.output_enabled());
        assert_eq!(*h.sink_creations.lock().unwrap(), 0);
        h.core.set_output_enabled(true).unwrap();
        assert_eq!(*h.sink_creations.lock().unwrap(), 1);
        h.core.set_output_enabled(false).unwrap();
        h.core.set_output_enabled(true).unwrap();
        assert_eq!(*h.sink_creations.lock().unwrap(), 2);
    }

    #[test]
    fn rapid_press_is_captured_release_debounced_and_disconnect_releases() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::from_millis(10));
        h.core.set_action(0, Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core.set_output_enabled(true).unwrap();

        // Press is leading-edge: a rapid tap is captured immediately.
        press(&mut h.core, 0, false, Duration::from_millis(100));
        assert_eq!(
            h.sink.lock().unwrap().events,
            vec![SinkEvent::Press(crate::keymap::Key::F13.keycode())]
        );

        // Release waits for the debounce window.
        release_report(&mut h.core, Duration::from_millis(102));
        h.core.tick(Duration::from_millis(108));
        assert_eq!(h.sink.lock().unwrap().events.len(), 1);
        h.core.tick(Duration::from_millis(112));
        assert_eq!(
            h.sink.lock().unwrap().events,
            vec![
                SinkEvent::Press(crate::keymap::Key::F13.keycode()),
                SinkEvent::Release(crate::keymap::Key::F13.keycode()),
            ]
        );

        // Disconnect releases even while a release is still pending.
        press(&mut h.core, 0, false, Duration::from_millis(200));
        release_report(&mut h.core, Duration::from_millis(201));
        let released = h.core.decoder.disconnect();
        h.core.handle_side_events(released);
        assert!(h.sink.lock().unwrap().pressed().is_empty());
    }

    #[test]
    fn session_timeout_restores_mode_and_disables_output() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.start_session().unwrap();
        h.core.set_output_enabled(true).unwrap();
        assert_eq!(h.control.lock().unwrap().mode, 2);
        h.core.tick(Duration::from_secs(30));
        assert_eq!(h.control.lock().unwrap().mode, 1);
        assert!(!h.core.session_active());
        assert!(!h.core.output_enabled());
    }

    #[test]
    fn signal_shutdown_records_signal_reason() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.start_session().unwrap();
        h.core.request_signal_shutdown();
        h.core.tick(Duration::from_millis(1));
        assert!(h.core.shutdown_done());
        assert_eq!(h.control.lock().unwrap().mode, 1);
        assert!(h
            .core
            .events()
            .any(|e| e.text.contains("SIGTERM/SIGINT")));
    }

    #[test]
    fn shutdown_request_restores_mode_once() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.start_session().unwrap();
        h.core.request_shutdown();
        h.core.tick(Duration::from_millis(1));
        assert!(h.core.shutdown_done());
        assert_eq!(h.control.lock().unwrap().mode, 1);
        h.core.tick(Duration::from_millis(2));
        assert!(h.core.shutdown_done());
    }

    #[test]
    fn failed_restore_is_surfaced() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.start_session().unwrap();
        h.control
            .lock()
            .unwrap()
            .set_behaviors
            .push_back(SetBehavior::Fail);
        assert!(h.core.stop_session().unwrap_err().contains("could not restore prior mode"));
        assert!(h
            .core
            .events()
            .any(|e| e.text.contains("could not restore prior mode")));
    }

    #[test]
    fn dpi_control_maps_and_flashes_both_transports() {
        use crate::input::word_from_controls;
        for transport in [Transport::Wired, Transport::Wireless] {
            let mut h = harness(Some(device(transport)), Duration::ZERO);
            h.core
                .set_action(DPI_CONTROL, Some(Action::Key(KeyChord::parse("F13").unwrap())));
            h.core.set_output_enabled(true).unwrap();
            let word = word_from_controls(1 << DPI_CONTROL);
            let mut report = vec![transport.expected_header()[0], transport.expected_header()[1]];
            report.extend_from_slice(&word.to_le_bytes());
            report.extend_from_slice(&[0, 0]);
            h.core.ingest_report(&report, Duration::from_millis(10));
            assert!(h.core.held()[DPI_CONTROL]);
            assert!(h
                .core
                .recent_press_age(DPI_CONTROL, Duration::from_millis(20))
                .is_some());
            h.core.tick(Duration::from_millis(450));
            assert!(h.sink.lock().unwrap().events.is_empty());
            h.core.ingest_report(&report[..2].iter().copied().chain(0u32.to_le_bytes()).chain([0, 0]).collect::<Vec<_>>(), Duration::from_millis(460));
            assert!(!h.core.held()[DPI_CONTROL]);
            h.core.tick(Duration::from_millis(861));
            assert!(h.core.group_select_active(Duration::from_millis(861)));
            assert!(h.sink.lock().unwrap().events.is_empty());
            assert!(h.sink.lock().unwrap().pressed().is_empty());
        }
    }

    fn dpi_report(transport: Transport, pressed: bool, now: Duration, core: &mut AppCore) {
        use crate::input::word_from_controls;
        let word = if pressed {
            word_from_controls(1 << DPI_CONTROL)
        } else {
            0
        };
        let header = transport.expected_header();
        let mut report = vec![header[0], header[1]];
        report.extend_from_slice(&word.to_le_bytes());
        report.extend_from_slice(&[0, 0]);
        core.ingest_report(&report, now);
    }

    #[test]
    fn dpi_short_press_does_not_switch_group() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        dpi_report(Transport::Wired, true, Duration::from_millis(10), &mut h.core);
        h.core.tick(Duration::from_secs(3));
        assert_eq!(h.core.active_group(), 0, "three seconds is not enough");
        dpi_report(Transport::Wired, false, Duration::from_secs(3), &mut h.core);
        h.core.tick(Duration::from_secs(6));
        assert_eq!(h.core.active_group(), 0, "a short press keeps the group");
    }

    #[test]
    fn dpi_held_modifier_consumes_side_press_and_release() {
        for transport in [Transport::Wired,Transport::Wireless] {
            let mut h=harness(Some(device(transport)),Duration::ZERO);
            h.core.set_action(DPI_CONTROL,Some(Action::Key(KeyChord::parse("F13").unwrap())));
            h.core.set_action(7,Some(Action::Key(KeyChord::parse("F14").unwrap())));
            h.core.set_output_enabled(true).unwrap();
            let report=|mask:u16| {let mut r=transport.expected_header().to_vec();r.extend_from_slice(&crate::input::word_from_controls(mask).to_le_bytes());r.extend_from_slice(&[0,0]);r};
            h.core.ingest_report(&report((1<<DPI_CONTROL)|(1<<7)),Duration::from_millis(10));
            assert_eq!(h.core.active_group(),7);
            h.core.ingest_report(&report(1<<7),Duration::from_millis(20));
            h.core.ingest_report(&report(0),Duration::from_millis(30));
            h.core.tick(Duration::from_millis(500));
            assert!(h.sink.lock().unwrap().events.is_empty(),"both modifier and side selector must be consumed");
            h.core.set_action(7,Some(Action::Key(KeyChord::parse("F14").unwrap())));
            h.core.ingest_report(&report(1<<7),Duration::from_millis(550));
            h.core.ingest_report(&report(0),Duration::from_millis(560));
            assert_eq!(h.sink.lock().unwrap().events.len(),2,"after DPI release, normal side mapping returns");
        }
    }

    #[test]
    fn dpi_release_with_side_press_before_debounce_selects_group() {
        let transport=Transport::Wired;
        let mut h=harness(Some(device(transport)),Duration::from_millis(30));
        h.core.set_action(7,Some(Action::Key(KeyChord::parse("F14").unwrap())));
        h.core.set_output_enabled(true).unwrap();
        dpi_report(transport,true,Duration::from_millis(10),&mut h.core);
        press(&mut h.core,7,false,Duration::from_millis(20));
        assert_eq!(h.core.active_group(),7);
        release_report(&mut h.core,Duration::from_millis(35));
        h.core.tick(Duration::from_millis(75));
        assert!(!h.core.group_select_active(Duration::from_millis(75)));
        assert!(h.sink.lock().unwrap().events.is_empty());
    }
    #[test]
    fn dpi_single_tap_selects_exact_group_without_mapping() {
        let mut h=harness(Some(device(Transport::Wired)),Duration::ZERO);
        h.core.set_action(DPI_CONTROL,Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core.set_action(7,Some(Action::Key(KeyChord::parse("F14").unwrap())));
        h.core.set_output_enabled(true).unwrap();
        dpi_report(Transport::Wired,true,Duration::from_millis(10),&mut h.core);
        dpi_report(Transport::Wired,false,Duration::from_millis(20),&mut h.core);
        assert!(h.core.group_select_active(Duration::from_millis(110)));
        press(&mut h.core,7,false,Duration::from_millis(120));
        release_report(&mut h.core,Duration::from_millis(130));
        assert_eq!(h.core.active_group(),7);assert_eq!(h.core.profile().groups.len(),12);
        assert!(h.sink.lock().unwrap().events.is_empty(),"selection must not emit DPI or side-button mapping");
        assert!(!h.core.group_select_active(Duration::from_millis(130)));
    }

    #[test]
    fn dpi_three_second_hold_shows_group_once_without_action_or_change() {
        for transport in [Transport::Wired,Transport::Wireless] {
            let mut h=harness(Some(device(transport)),Duration::ZERO);
            h.core.set_action(DPI_CONTROL,Some(Action::Key(KeyChord::parse("F13").unwrap())));
            h.core.set_output_enabled(true).unwrap();h.core.switch_group(7);
            let seq=h.core.group_osd_seq();
            dpi_report(transport,true,Duration::from_millis(10),&mut h.core);
            h.core.tick(Duration::from_millis(3009));
            assert_eq!(h.core.group_osd_seq(),seq);
            assert!(h.sink.lock().unwrap().events.is_empty());
            h.core.tick(Duration::from_millis(3010));
            assert_eq!(h.core.group_osd_seq(),seq+1);
            h.core.tick(Duration::from_millis(4500));
            dpi_report(transport,false,Duration::from_millis(4600),&mut h.core);
            h.core.tick(Duration::from_millis(5100));
            assert_eq!(h.core.active_group(),7);assert_eq!(h.core.group_osd_seq(),seq+1);
            assert!(h.core.group_osd_text().contains("Group 8"));assert!(!h.core.group_select_active(Duration::from_millis(5100)));
            assert!(h.sink.lock().unwrap().events.is_empty());
        }
    }

    #[test]
    fn dpi_raw_release_before_threshold_does_not_show_during_debounce() {
        let mut h=harness(Some(device(Transport::Wired)),Duration::from_millis(30));
        h.core.set_action(DPI_CONTROL,Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core.set_output_enabled(true).unwrap();
        let seq=h.core.group_osd_seq();
        dpi_report(Transport::Wired,true,Duration::from_millis(10),&mut h.core);
        dpi_report(Transport::Wired,false,Duration::from_millis(3000),&mut h.core);
        h.core.tick(Duration::from_millis(3010));
        assert_eq!(h.core.group_osd_seq(),seq);
        h.core.tick(Duration::from_millis(3040));
        h.core.tick(Duration::from_millis(3450));
        assert_eq!(h.core.group_osd_seq(),seq+1);
        assert!(h.core.group_osd_text().contains("Select group"));
        assert!(h.sink.lock().unwrap().events.is_empty());
        assert!(h.core.group_select_active(Duration::from_millis(3450)));
    }

    #[test]
    fn dpi_second_tap_only_cancels_selection() {
        let mut h=harness(Some(device(Transport::Wired)),Duration::ZERO);
        h.core.set_action(DPI_CONTROL,Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core.set_output_enabled(true).unwrap();
        let seq=h.core.group_osd_seq();
        for start in [10,100] {
            dpi_report(Transport::Wired,true,Duration::from_millis(start),&mut h.core);
            dpi_report(Transport::Wired,false,Duration::from_millis(start+20),&mut h.core);
        }
        h.core.tick(Duration::from_millis(1000));
        assert_eq!(h.core.active_group(),0);assert_eq!(h.core.group_osd_seq(),seq+1);
        assert!(!h.core.group_select_active(Duration::from_millis(1000)));
        assert!(h.sink.lock().unwrap().events.is_empty());
    }
    #[test]
    fn dpi_triple_tap_single_cluster_shows_group_without_creating_cluster() {
        let mut h=harness(Some(device(Transport::Wired)),Duration::ZERO);
        h.core.set_output_enabled(true).unwrap();h.core.switch_group(10);
        let seq=h.core.group_osd_seq();
        for t in [10,110,210] {
            dpi_report(Transport::Wired,true,Duration::from_millis(t),&mut h.core);
            dpi_report(Transport::Wired,false,Duration::from_millis(t+25),&mut h.core);
        }
        assert_eq!(h.core.profile().cluster_count(),1);assert_eq!(h.core.active_cluster(),0);assert_eq!(h.core.active_group(),10);
        assert!(h.core.group_osd_seq()>seq);assert!(!h.core.group_select_active(Duration::from_millis(250)));
        assert!(h.sink.lock().unwrap().events.is_empty());
    }
    #[test]
    fn dpi_triple_tap_cycles_actual_clusters_without_mapping() {
        for transport in [Transport::Wired,Transport::Wireless] {
            let mut h=harness(Some(device(transport)),Duration::ZERO);
            h.core.set_action(DPI_CONTROL,Some(Action::Key(KeyChord::parse("F13").unwrap())));
            h.core.set_output_enabled(true).unwrap();h.core.switch_group(10);
            assert_eq!(h.core.profile().cluster_count(),1);
            assert_eq!(h.core.add_cluster().unwrap(),1);assert_eq!(h.core.add_cluster().unwrap(),2);
            let extra=h.core.add_cluster().unwrap();assert_eq!(extra,3);
            for (base,expect) in [(0,1),(2000,2),(4000,3),(6000,0)] {
                for t in [10,110,210] {
                    dpi_report(transport,true,Duration::from_millis(base+t),&mut h.core);
                    dpi_report(transport,false,Duration::from_millis(base+t+25),&mut h.core);
                }
                assert_eq!(h.core.active_cluster(),expect);
                assert!(!h.core.group_select_active(Duration::from_millis(base+250)));
                assert!(h.sink.lock().unwrap().events.is_empty());
            }
            assert_eq!(h.core.active_group(),10);
            assert!(h.core.group_osd_text().contains("Cluster 1"));
        }
    }

    #[test]
    fn dpi_side_selection_resets_triple_tap_and_slow_taps_do_not_switch_cluster() {
        let mut h=harness(Some(device(Transport::Wired)),Duration::ZERO);
        h.core.set_output_enabled(true).unwrap();
        for t in [10,600,1200] {
            dpi_report(Transport::Wired,true,Duration::from_millis(t),&mut h.core);
            dpi_report(Transport::Wired,false,Duration::from_millis(t+20),&mut h.core);
        }
        assert_eq!(h.core.active_cluster(),0);
        // Select a group via armed first tap, then two fast taps must only cancel.
        h.core.cancel_group_selection();
        dpi_report(Transport::Wired,true,Duration::from_millis(2000),&mut h.core);
        dpi_report(Transport::Wired,false,Duration::from_millis(2030),&mut h.core);
        press(&mut h.core,2,false,Duration::from_millis(2050));release_report(&mut h.core,Duration::from_millis(2060));
        for t in [2100,2200] {
            dpi_report(Transport::Wired,true,Duration::from_millis(t),&mut h.core);
            dpi_report(Transport::Wired,false,Duration::from_millis(t+20),&mut h.core);
        }
        assert_eq!(h.core.active_cluster(),0);assert_eq!(h.core.active_group(),2);
        assert!(h.sink.lock().unwrap().events.is_empty());
    }
    #[test]
    fn typed_cluster_action_switches_without_key_output() {
        let mut h=harness(Some(device(Transport::Wired)),Duration::ZERO);
        h.core.set_output_enabled(true).unwrap();
        h.core.add_cluster().unwrap();h.core.add_cluster().unwrap();
        h.core.set_action(0,Some(Action::parse("Cluster:3").unwrap()));
        press(&mut h.core,0,false,Duration::from_millis(10));release_report(&mut h.core,Duration::from_millis(20));
        assert_eq!(h.core.active_cluster(),2);assert!(h.sink.lock().unwrap().events.is_empty());
    }

    #[test]
    fn dpi_selection_timeout_cancel_and_group_twelve() {
        let mut h=harness(Some(device(Transport::Wireless)),Duration::ZERO);
        h.core.set_output_enabled(true).unwrap();
        h.core.set_action(11,Some(Action::Key(KeyChord::parse("F24").unwrap())));
        for (start, select) in [(10,false),(4000,true)] {
            dpi_report(Transport::Wireless,true,Duration::from_millis(start),&mut h.core);
            dpi_report(Transport::Wireless,false,Duration::from_millis(start+20),&mut h.core);
            assert!(h.core.group_select_active(Duration::from_millis(start+110)));
            if select {
                press(&mut h.core,11,false,Duration::from_millis(start+120));release_report(&mut h.core,Duration::from_millis(start+130));
                assert_eq!(h.core.active_group(),11);
            } else {
                h.core.tick(Duration::from_millis(start+3200));assert!(!h.core.group_select_active(Duration::from_millis(start+3200)));
                assert_eq!(h.core.active_group(),0);
            }
        }
        assert!(h.sink.lock().unwrap().events.is_empty());
    }
    #[test]
    fn dpi_single_tap_arms_without_mapping() {
        let mut h=harness(Some(device(Transport::Wired)),Duration::ZERO);
        h.core.set_action(DPI_CONTROL,Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core.set_output_enabled(true).unwrap();
        dpi_report(Transport::Wired,true,Duration::from_millis(10),&mut h.core);
        dpi_report(Transport::Wired,false,Duration::from_millis(20),&mut h.core);
        assert!(h.sink.lock().unwrap().events.is_empty());
        h.core.tick(Duration::from_millis(430));
        assert!(h.core.group_select_active(Duration::from_millis(430)));
        assert!(h.sink.lock().unwrap().events.is_empty());
    }
    #[test]
    fn rapid_tap_keeps_a_recent_press_flash_after_release() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.set_action(3, Some(Action::Key(KeyChord::parse("F16").unwrap())));
        h.core.set_output_enabled(true).unwrap();
        press(&mut h.core, 3, false, Duration::from_millis(100));
        release_report(&mut h.core, Duration::from_millis(105));
        assert!(!h.core.held()[3], "not held after the rapid release");
        let age = h.core.recent_press_age(3, Duration::from_millis(150));
        assert!(age.is_some(), "TAP flash must survive the rapid release");
        assert!(age.unwrap() < Duration::from_millis(320));
        assert!(h.sink.lock().unwrap().pressed().is_empty());
    }

    #[test]
    fn start_is_available_for_wireless_with_endpoints_04_84_without_writes() {
        let mut h = harness(Some(device(Transport::Wireless)), Duration::ZERO);
        assert!(h.core.can_start_session());
        assert!(h.control.lock().unwrap().writes.is_empty());
        h.core.start_session().unwrap();
        assert_eq!(
            h.control.lock().unwrap().writes,
            vec![crate::usb::mode_set_frame(Transport::Wireless, 2)]
        );
    }

    #[test]
    fn rgb_apply_auto_starts_session_and_writes_only_lighting_frames() {
        use crate::lighting::Rgb;
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.apply_lighting([Rgb::BABY_BLUE; 2]).unwrap();
        let frames = h.control.lock().unwrap().frames.clone();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], vec![0x00, 0x08, 0x0d, 0x00, 0x01]);
        assert_eq!(frames[1][..6], [0x00, 0x08, 0x06, 0x00, 0x0c, 0x00]);
        assert!(frames.iter().all(|f| f[2] != 0x01 || f[3] != 0x03), "no mode/assignment frame");

        h.core.stop_session().unwrap();
        assert_eq!(h.control.lock().unwrap().mode, 1);
        let frames = h.control.lock().unwrap().frames.clone();
        assert_eq!(frames.last().unwrap(), &vec![0x00, 0x08, 0x05, 0x01, 0x00]);
    }

    #[test]
    fn group_switch_releases_held_chord_and_preserves_logo() {
        use crate::lighting::Rgb;
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core
            .set_action(0, Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core.switch_group(1);
        h.core
            .set_action(0, Some(Action::Key(KeyChord::parse("F14").unwrap())));
        h.core.switch_group(0);
        h.core.set_output_enabled(true).unwrap();

        press(&mut h.core, 0, false, Duration::from_millis(1));
        assert!(h
            .sink
            .lock()
            .unwrap()
            .pressed()
            .contains(&crate::keymap::Key::F13.keycode()));

        h.core.switch_group(1);
        assert_eq!(h.core.active_group(), 1);
        assert!(
            h.sink.lock().unwrap().pressed().is_empty(),
            "held chord must be released before the group changes"
        );
        assert_eq!(
            h.core.profile().binding(0),
            Some(Action::Key(KeyChord::parse("F14").unwrap()))
        );
        assert_eq!(
            h.core.requested_lighting().side,
            h.core.group_color(1),
            "side zone follows the active group"
        );
        assert_eq!(
            h.core.requested_lighting().logo,
            Rgb::BABY_BLUE,
            "logo colour is preserved"
        );
    }

    #[test]
    fn reserved_dpi_selector_does_not_run_legacy_cycle_override() {
        use crate::input::word_from_controls;
        let mut h = harness(Some(device(Transport::Wireless)), Duration::ZERO);
        h.core.set_cycle_control(Some(DPI_CONTROL));
        h.core
            .set_action(DPI_CONTROL, Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core.set_output_enabled(true).unwrap();
        let word = word_from_controls(1 << DPI_CONTROL);
        let header = Transport::Wireless.expected_header();
        let mut report = vec![header[0], header[1]];
        report.extend_from_slice(&word.to_le_bytes());
        report.extend_from_slice(&[0, 0]);
        h.core.ingest_report(&report, Duration::from_millis(1));
        dpi_report(Transport::Wireless,false,Duration::from_millis(40),&mut h.core);
        h.core.tick(Duration::from_millis(450));
        assert_eq!(h.core.active_group(), 0);
        assert!(h.core.group_select_active(Duration::from_millis(450)));
        assert!(
            h.sink.lock().unwrap().pressed().is_empty(),
            "DPI selector suppresses the legacy cycle shortcut"
        );
    }

    #[test]
    fn exact_legacy_virtual_mouse_maps_all_buttons_dpi_and_disconnect() {
        let mut h=harness(None,Duration::ZERO);
        h.core.set_detection_enabled(false);
        h.core.legacy_mode=true;h.core.legacy_ready=true;
        h.core.decoder.connect(Transport::Wired);
        h.core.set_output_enabled(true).unwrap();
        let mut mouse=crate::legacy_ckb::VirtualMouse::default();
        assert!(mouse.connect(0x1b1c,0x1b8b));
        for n in 1..=12 {
            h.core.set_action(n-1,Some(Action::Key(KeyChord::parse(&format!("F{}",n+12)).unwrap())));
            let press=mouse.notification(&format!("key +thumb{n}")).unwrap();
            h.core.ingest_legacy_mask(press,Duration::from_millis(n as u64*100));
            assert_eq!(h.sink.lock().unwrap().pressed().len(),1);
            let release=mouse.notification(&format!("key -thumb{n}")).unwrap();
            h.core.ingest_legacy_mask(release,Duration::from_millis(n as u64*100+10));
            h.core.tick(Duration::from_millis(n as u64*100+20));
            assert!(h.sink.lock().unwrap().pressed().is_empty());
        }
        let mask=mouse.notification("key +dpiup").unwrap();
        h.core.ingest_legacy_mask(mask,Duration::from_secs(2));
        let mask=mouse.notification("key +thumb2").unwrap();
        h.core.ingest_legacy_mask(mask,Duration::from_millis(2100));
        assert_eq!(h.core.active_group(),1);
        assert!(h.sink.lock().unwrap().pressed().is_empty());
        h.core.disconnect_legacy("synthetic disconnect");
        mouse.disconnect();
        assert!(!h.core.output_enabled());assert!(!h.core.legacy_ready());
        assert!(h.sink.lock().unwrap().pressed().is_empty());
        assert!(h.core.selected().is_none());assert!(!h.core.session_active());
        assert!(mouse.connect(0x1b1c,0x1b8b));
        h.core.legacy_ready=true;h.core.decoder.connect(Transport::Wired);h.core.set_output_enabled(true).unwrap();
        h.core.set_action(0,Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core.ingest_legacy_mask(mouse.notification("key +thumb1").unwrap(),Duration::from_secs(3));
        assert_eq!(h.sink.lock().unwrap().pressed().len(),1);
        h.core.set_output_enabled(false).unwrap();
        h.core.set_output_enabled(true).unwrap();
        h.core.ingest_legacy_mask(mouse.notification("key +thumb2").unwrap(),Duration::from_millis(3100));
        assert!(h.sink.lock().unwrap().pressed().is_empty());
        h.core.ingest_legacy_mask(mouse.notification("key -thumb1").unwrap(),Duration::from_millis(3200));
        h.core.ingest_legacy_mask(mouse.notification("key -thumb2").unwrap(),Duration::from_millis(3300));
        h.core.ingest_legacy_mask(mouse.notification("key +thumb1").unwrap(),Duration::from_millis(3400));
        assert_eq!(h.sink.lock().unwrap().pressed().len(),1);
        h.core.disconnect_legacy("synthetic second disconnect");
        assert!(h.sink.lock().unwrap().pressed().is_empty());
    }

    #[test]
    fn all_twelve_buttons_both_transports_through_core() {
        for transport in [Transport::Wired, Transport::Wireless] {
            let mut h = harness(Some(device(transport)), Duration::ZERO);
            for button in 0..12 {
                h.core
                    .set_action(button, Some(Action::Key(KeyChord::parse(&format!("F{}", 13 + button)).unwrap())));
            }
            h.core.set_output_enabled(true).unwrap();
            for button in 0..12u8 {
                press(&mut h.core, button, false, Duration::from_millis(1));
                release_report(&mut h.core, Duration::from_millis(2));
            }
            assert!(h.sink.lock().unwrap().pressed().is_empty(), "{transport:?}");
        }
    }

    #[test]
    fn auto_session_connects_immediately_without_a_time_limit() {
        let mut h = harness_with(
            Some(device(Transport::Wireless)),
            Duration::ZERO,
            true,
            Duration::MAX,
        );
        assert!(h.core.session_active(), "session starts with the device");
        assert!(h.core.output_enabled(), "key output follows in auto mode");
        h.core.tick(Duration::from_secs(24 * 3600));
        assert!(h.core.session_active(), "no five-minute expiry");

        h.core.stop_session().unwrap();
        assert!(!h.core.session_active());
        h.core.tick(Duration::from_secs(24 * 3600 + 1));
        assert!(
            !h.core.session_active(),
            "a manual stop stays stopped until reconnect"
        );

        // Reconnect re-arms automatic control.
        *h.detection.lock().unwrap() = detection(None);
        h.core.tick(Duration::from_secs(24 * 3600 + 2));
        *h.detection.lock().unwrap() = detection(Some(device(Transport::Wireless)));
        h.core.tick(Duration::from_secs(24 * 3600 + 3));
        assert!(h.core.session_active(), "reconnect reconnects automatically");
        assert!(h.core.output_enabled());
    }

    /// Auto-session harness whose first automatic start for the wireless
    /// receiver fails at t=2 s (paired-PID query fails, as when the mouse
    /// has not woken yet), leaving a retry due at t=3 s. `control.reads`
    /// counts paired-PID queries, so exactly one read per attempt.
    fn auto_retry_harness() -> Harness {
        let mut h = harness_with(
            Some(device(Transport::Wireless)),
            Duration::ZERO,
            true,
            Duration::MAX,
        );
        assert!(h.core.session_active(), "starts online");
        h.core.stop_session().unwrap();
        {
            // Reset mock history so assertions below see only retry traffic.
            let mut control = h.control.lock().unwrap();
            control.writes.clear();
            control.frames.clear();
        }
        h.control.lock().unwrap().pid_failure = true;
        *h.detection.lock().unwrap() = detection(None);
        h.core.tick(Duration::from_secs(1));
        *h.detection.lock().unwrap() = detection(Some(device(Transport::Wireless)));
        h.core.tick(Duration::from_secs(2));
        assert!(!h.core.session_active(), "the t=2 s attempt must fail");
        assert!(h.control.lock().unwrap().writes.is_empty(), "no SET sent");
        h
    }

    #[test]
    fn auto_retry_recovers_same_identity_when_mouse_wakes() {
        let mut h = auto_retry_harness();
        h.core.set_action(0, Some(Action::Key(KeyChord::parse("F13").unwrap())));
        assert!(!h.core.output_enabled());
        let reads = h.control.lock().unwrap().reads;

        // The mouse wakes: the receiver identity is unchanged, only the
        // paired-child query starts answering.
        h.control.lock().unwrap().pid_failure = false;
        h.core.tick(Duration::from_millis(2500));
        assert_eq!(h.control.lock().unwrap().reads, reads, "retry not due yet");
        assert!(!h.core.session_active());

        h.core.tick(Duration::from_secs(3));
        assert!(h.core.session_active(), "due retry reconnects");
        assert!(h.core.output_enabled(), "key output follows the recovered session");
        assert_eq!(h.control.lock().unwrap().mode, 2);
        assert_eq!(
            h.control.lock().unwrap().writes,
            vec![crate::usb::mode_set_frame(Transport::Wireless, 2)],
            "exactly one verified session, no duplicates"
        );
        assert!(
            h.control.lock().unwrap().frames.is_empty(),
            "no saved/applied RGB in this run, so no automatic lighting write"
        );

        // The saved mapping is live again through the recovered session.
        press(&mut h.core, 0, false, Duration::from_millis(3100));
        assert!(h.sink.lock().unwrap().pressed().contains(&crate::keymap::Key::F13.keycode()));
        release_report(&mut h.core, Duration::from_millis(3200));
        assert!(h.sink.lock().unwrap().pressed().is_empty());

        h.core.tick(Duration::from_secs(10));
        assert_eq!(h.control.lock().unwrap().writes.len(), 1, "later ticks start nothing");
    }

    #[test]
    fn auto_retry_spacing_backs_off_and_never_bypasses_wrong_child() {
        let mut h = auto_retry_harness();
        // A persistent safety mismatch instead of a transient failure: the
        // exact child PID never matches.
        {
            let mut control = h.control.lock().unwrap();
            control.pid_failure = false;
            control.paired_pid = 0x1234;
        }
        let mut reads = h.control.lock().unwrap().reads;
        // Attempts at 3 s (delay was 1 s), then 5, 9, 17, 33 s with doubling
        // delays, capped at 30 s (next at 63 s). One PID query per attempt
        // and no other traffic between attempts.
        for (tick_at, expect_attempt) in [
            (3, true),
            (4, false),
            (5, true),
            (8, false),
            (9, true),
            (16, false),
            (17, true),
            (32, false),
            (33, true),
            (62, false),
        ] {
            h.core.tick(Duration::from_secs(tick_at));
            let now_reads = h.control.lock().unwrap().reads;
            if expect_attempt {
                assert_eq!(now_reads, reads + 1, "one attempt at {tick_at}s");
            } else {
                assert_eq!(now_reads, reads, "no attempt at {tick_at}s (backoff)");
            }
            reads = now_reads;
            assert!(!h.core.session_active(), "mismatch never starts a session");
            assert!(!h.core.output_enabled());
            assert!(h.control.lock().unwrap().writes.is_empty(), "no SET for a wrong child");
            assert_eq!(h.control.lock().unwrap().mode, 1);
        }
        // The correct child appears; the capped retry at 63 s connects.
        h.control.lock().unwrap().paired_pid = crate::usb::PAIRED_CHILD_PID;
        h.core.tick(Duration::from_secs(63));
        assert!(h.core.session_active());
        assert_eq!(h.control.lock().unwrap().mode, 2);
        assert_eq!(
            h.control.lock().unwrap().writes,
            vec![crate::usb::mode_set_frame(Transport::Wireless, 2)]
        );
    }

    #[test]
    fn auto_retry_is_cancelled_by_unplug() {
        let mut h = auto_retry_harness();
        *h.detection.lock().unwrap() = detection(None);
        h.core.tick(Duration::from_secs(3)); // unplug lands at the due time
        let reads = h.control.lock().unwrap().reads;
        h.core.tick(Duration::from_secs(60));
        assert_eq!(h.control.lock().unwrap().reads, reads, "no retry after unplug");
        assert!(!h.core.session_active());
        assert!(h.core.selected().is_none());
        assert!(h.control.lock().unwrap().writes.is_empty());

        // Replugging the same receiver attempts immediately on the change.
        h.control.lock().unwrap().pid_failure = false;
        *h.detection.lock().unwrap() = detection(Some(device(Transport::Wireless)));
        h.core.tick(Duration::from_secs(61));
        assert!(h.core.session_active(), "replug reconnects");
        assert_eq!(h.control.lock().unwrap().mode, 2);
    }

    #[test]
    fn auto_retry_switch_to_wired_cancels_pending_wireless_retry() {
        let mut h = auto_retry_harness();
        h.core.tick(Duration::from_secs(3)); // attempt 2 fails; next due t=5 s
        assert!(!h.core.session_active());

        // The device comes back as a different (wired) selection before the
        // wireless retry is due: it is attempted immediately instead.
        {
            let mut control = h.control.lock().unwrap();
            control.transport = Transport::Wired;
            control.pid_failure = false;
        }
        *h.detection.lock().unwrap() = detection(Some(device(Transport::Wired)));
        h.core.tick(Duration::from_secs(4));
        assert!(h.core.session_active(), "switch attempts the new device at once");
        assert_eq!(h.core.selected().unwrap().transport, Transport::Wired);
        assert_eq!(
            h.control.lock().unwrap().writes,
            vec![crate::usb::mode_set_frame(Transport::Wired, 2)]
        );

        h.core.tick(Duration::from_secs(10));
        assert_eq!(
            h.control.lock().unwrap().writes.len(),
            1,
            "the cancelled wireless retry never fires"
        );
    }

    #[test]
    fn detection_disable_pauses_retry_and_manual_stop_suppresses_it() {
        let mut h = auto_retry_harness();
        h.core.set_detection_enabled(false);
        h.control.lock().unwrap().pid_failure = false;
        let reads = h.control.lock().unwrap().reads;
        h.core.tick(Duration::from_secs(10));
        assert_eq!(h.control.lock().unwrap().reads, reads, "paused while disabled");
        assert!(!h.core.session_active());

        h.core.set_detection_enabled(true);
        h.core.tick(Duration::from_secs(10));
        assert!(h.core.session_active(), "re-enabling resumes the pending retry");
        assert_eq!(h.control.lock().unwrap().mode, 2);

        h.core.stop_session().unwrap();
        assert_eq!(h.control.lock().unwrap().mode, 1, "stop restores prior mode");
        let reads = h.control.lock().unwrap().reads;
        h.core.tick(Duration::from_secs(3600));
        assert!(!h.core.session_active(), "manual stop stays stopped");
        assert_eq!(h.control.lock().unwrap().reads, reads, "no retry after manual stop");
    }

    #[test]
    fn auto_retry_restores_requested_rgb_and_mapping_on_recovery() {
        use crate::lighting::{self, Rgb};
        let mut h = auto_retry_harness();
        h.core.set_action(1, Some(Action::Key(KeyChord::parse("F14").unwrap())));
        let zones = [Rgb::new(255, 0, 0), Rgb::new(0, 255, 0)];
        assert!(h.core.apply_lighting(zones).is_err(), "no session yet (t=2 s)");

        h.control.lock().unwrap().pid_failure = false;
        h.core.tick(Duration::from_secs(3));
        assert!(!h.core.session_active(), "the failed Apply pushed the retry to t=4 s");
        assert!(h.control.lock().unwrap().frames.is_empty());

        h.core.tick(Duration::from_secs(4));
        assert!(h.core.session_active());
        assert!(h.core.output_enabled());
        let expected = vec![
            lighting::frame(Transport::Wireless, &lighting::OPEN_PAYLOAD),
            lighting::frame(Transport::Wireless, &lighting::write_payload(zones)),
        ];
        assert_eq!(h.control.lock().unwrap().frames, expected, "saved RGB restored");
        assert_eq!(
            h.control.lock().unwrap().writes,
            vec![crate::usb::mode_set_frame(Transport::Wireless, 2)],
            "restore used only the verified session paths"
        );

        press(&mut h.core, 1, false, Duration::from_millis(4100));
        assert!(h.sink.lock().unwrap().pressed().contains(&crate::keymap::Key::F14.keycode()));
    }

    /// Auto-session harness whose profile store already holds an autosave
    /// profile with `zones` lighting and a B1 mapping, as after a previous
    /// run. The first tick happens inside construction.
    fn harness_with_saved_profile(zones: [Rgb; 2], pid_failure: bool) -> Harness {
        let detection = Arc::new(Mutex::new(detection(Some(device(Transport::Wireless)))));
        let mut fake = FakeScimitar::new(Transport::Wireless);
        fake.pid_failure = pid_failure;
        let control = Arc::new(Mutex::new(fake));
        let sink = Arc::new(Mutex::new(FakeSink::default()));
        let sink_creations = Arc::new(Mutex::new(0usize));
        let launched = Arc::new(Mutex::new(Vec::new()));
        let dir = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(dir.path().join("profiles"));
        let mut saved = Profile::empty(AUTOSAVE_PROFILE);
        saved.lighting = LightingRequest::from_zones(zones);
        saved.set_binding(0, Some(Action::Key(KeyChord::parse("F13").unwrap())));
        store.save(&saved).unwrap();
        let deps = RuntimeDeps {
            detector: {
                let detection = detection.clone();
                Box::new(move || detection.lock().unwrap().clone())
            },
            control_factory: {
                let control = control.clone();
                Box::new(move |_| Ok(Box::new(SharedControl(control.clone())) as Box<dyn ScimitarControl>))
            },
            sink_factory: {
                let sink = sink.clone();
                let creations = sink_creations.clone();
                Box::new(move || {
                    *creations.lock().unwrap() += 1;
                    Ok(Box::new(SharedSink(sink.clone())) as Box<dyn KeySink>)
                })
            },
            launcher: {
                let launched = launched.clone();
                Box::new(move |argv| {
                    launched.lock().unwrap().push(argv.to_vec());
                    Ok(())
                })
            },
            profile_store: store,
            session_max: Duration::MAX,
            scan_interval: Duration::from_secs(1),
            debounce: Duration::ZERO,
            auto_session: true,
        };
        let mut core = AppCore::new(deps, true);
        core.tick(Duration::ZERO);
        Harness {
            core,
            detection,
            control,
            sink,
            sink_creations,
            launched,
            _dir: dir,
        }
    }

    #[test]
    fn first_startup_restores_saved_profile_rgb_when_receiver_wakes() {
        use crate::lighting::{self, Rgb};
        let zones = [Rgb::new(10, 20, 30), Rgb::new(40, 50, 60)];
        // First startup: the receiver answers nothing yet, so the automatic
        // session cannot verify the paired child and must not write at all.
        let mut h = harness_with_saved_profile(zones, true);
        assert!(!h.core.session_active());
        assert!(!h.core.output_enabled());
        assert_eq!(h.core.requested_lighting().zones(), zones, "saved colours loaded");
        assert!(h.control.lock().unwrap().writes.is_empty());
        assert!(h.control.lock().unwrap().frames.is_empty());
        let reads = h.control.lock().unwrap().reads;
        h.core.tick(Duration::from_millis(500));
        assert_eq!(h.control.lock().unwrap().reads, reads, "retry waits for its delay");

        // The mouse wakes on the same receiver identity.
        h.control.lock().unwrap().pid_failure = false;
        h.core.tick(Duration::from_secs(1));
        assert!(h.core.session_active(), "retry connects on wake");
        assert!(h.core.output_enabled());
        let expected = vec![
            lighting::frame(Transport::Wireless, &lighting::OPEN_PAYLOAD),
            lighting::frame(Transport::Wireless, &lighting::write_payload(zones)),
        ];
        assert_eq!(
            h.control.lock().unwrap().frames, expected,
            "saved profile RGB restored on first startup, with no prior apply this run"
        );
        assert_eq!(
            h.control.lock().unwrap().writes,
            vec![crate::usb::mode_set_frame(Transport::Wireless, 2)]
        );

        // The saved mapping is live through the recovered session.
        press(&mut h.core, 0, false, Duration::from_millis(1100));
        assert!(h.sink.lock().unwrap().pressed().contains(&crate::keymap::Key::F13.keycode()));
        release_report(&mut h.core, Duration::from_millis(1200));
        assert!(h.sink.lock().unwrap().pressed().is_empty());
    }

    #[test]
    fn heartbeat_runs_from_tick_and_stops_with_the_session() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.start_session().unwrap();
        let writes = h.control.lock().unwrap().writes.len();
        h.core.tick(Duration::from_secs(12));
        assert_eq!(
            h.control.lock().unwrap().writes.len(),
            writes + 1,
            "one keep-alive SET after 12 s"
        );
        h.core.stop_session().unwrap();
        let after_stop = h.control.lock().unwrap().writes.len();
        h.core.tick(Duration::from_secs(24));
        assert_eq!(
            h.control.lock().unwrap().writes.len(),
            after_stop,
            "no heartbeat in a stopped session"
        );
    }

    #[test]
    fn media_key_action_emits_exact_keycode() {
        use crate::keymap::Key;
        let mut h = harness(Some(device(Transport::Wireless)), Duration::ZERO);
        h.core.set_action(
            0,
            Some(Action::Key(KeyChord::parse("MediaPlayPause").unwrap())),
        );
        h.core.set_output_enabled(true).unwrap();
        press(&mut h.core, 0, false, Duration::from_millis(1));
        assert_eq!(
            h.sink.lock().unwrap().events,
            vec![SinkEvent::Press(Key::MediaPlayPause.keycode())]
        );
        release_report(&mut h.core, Duration::from_millis(2));
        assert!(h.sink.lock().unwrap().pressed().is_empty());
    }

    #[test]
    fn hold_layer_overrides_group_and_release_restores() {
        use crate::keymap::Key;
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core
            .set_action(0, Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core
            .set_action(1, Some(Action::Layer(LayerAction::Hold(0))));
        h.core.set_layer_action(
            0,
            0,
            Some(Action::Key(KeyChord::parse("F14").unwrap())),
        );
        h.core.set_output_enabled(true).unwrap();

        press(&mut h.core, 1, false, Duration::from_millis(1));
        assert_eq!(h.core.active_layer(), Some(0));
        // Hold B2 while pressing B1: reports are full-state snapshots.
        press_mask(&mut h.core, 0b11, Duration::from_millis(2));
        assert!(h
            .sink
            .lock()
            .unwrap()
            .pressed()
            .contains(&Key::F14.keycode()));

        release_report(&mut h.core, Duration::from_millis(3));
        assert_eq!(h.core.active_layer(), None);
        assert!(h.sink.lock().unwrap().pressed().is_empty());

        press(&mut h.core, 0, false, Duration::from_millis(4));
        assert!(h
            .sink
            .lock()
            .unwrap()
            .pressed()
            .contains(&Key::F13.keycode()));
    }

    #[test]
    fn launch_action_spawns_exact_argv_without_output() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.set_action(
            0,
            Some(Action::Launch(vec![
                "/usr/bin/app".into(),
                "--flag".into(),
                "two words".into(),
            ])),
        );
        press(&mut h.core, 0, false, Duration::from_millis(1));
        assert_eq!(
            *h.launched.lock().unwrap(),
            vec![vec![
                "/usr/bin/app".to_string(),
                "--flag".to_string(),
                "two words".to_string()
            ]]
        );
        assert!(!h.core.output_enabled(), "launching does not need uinput");
    }

    #[test]
    fn cycle_control_resolution_shows_actual_action_and_preserves_saved_binding() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        let mic = Some(Action::ChatGptMicToggle);
        h.core.set_action(11, mic.clone());
        h.core.set_cycle_control(Some(11));
        let resolved = h.core.resolution(11);
        assert_eq!(resolved.result, Some(Action::Group(GroupAction::Next)));
        assert!(resolved.steps[0].winner);
        assert_eq!(h.core.action(11), mic);
        h.core.set_cycle_control(None);
        assert_eq!(h.core.resolution(11).result, mic);
    }

    #[test]
    fn resolution_names_the_winning_layer_and_the_shadowed_group() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core
            .set_action(0, Some(Action::Key(KeyChord::parse("F13").unwrap())));
        h.core
            .set_action(11, Some(Action::Layer(LayerAction::Hold(0))));
        h.core.set_layer_action(
            0,
            0,
            Some(Action::Key(KeyChord::parse("F14").unwrap())),
        );

        // No layer yet: the group is the only candidate and wins.
        let plain = h.core.resolution(0);
        assert_eq!(
            plain.result,
            Some(Action::Key(KeyChord::parse("F13").unwrap()))
        );
        assert_eq!(plain.steps.len(), 1);
        assert!(plain.steps[0].winner);

        press(&mut h.core, 11, false, Duration::from_millis(1));
        assert_eq!(h.core.active_layer(), Some(0));
        let held = h.core.resolution(0);
        assert_eq!(
            held.result,
            Some(Action::Key(KeyChord::parse("F14").unwrap()))
        );
        assert_eq!(held.steps.len(), 2);
        assert_eq!(held.steps[0].source, "Layer 1 (held by B12)");
        assert!(held.steps[0].winner);
        assert!(!held.steps[1].winner);
        assert_eq!(
            held.steps[1].action,
            Some(Action::Key(KeyChord::parse("F13").unwrap()))
        );

        // An empty layer binding falls through to the group.
        h.core.set_layer_action(0, 0, None);
        let fallback = h.core.resolution(0);
        assert_eq!(
            fallback.result,
            Some(Action::Key(KeyChord::parse("F13").unwrap()))
        );
        assert!(!fallback.steps[0].winner);
        assert!(fallback.steps[1].winner);
    }

    // ------------------------------------------------------------------
    // Macro runtime
    // ------------------------------------------------------------------

    fn sink_trace(h: &Harness) -> Vec<String> {
        let sink = h.sink.lock().unwrap();
        sink
            .events
            .iter()
            .map(|e| match e {
                SinkEvent::Press(code) => format!("P{code}"),
                SinkEvent::Release(code) => format!("R{code}"),
            })
            .collect()
    }

    #[test]
    fn session_actions_require_three_seconds_and_fire_once() {
        for action in [SessionAction::Sleep, SessionAction::PowerOff, SessionAction::Reboot, SessionAction::Lock] {
            let mut h = harness_with(Some(device(Transport::Wired)), Duration::ZERO, true, Duration::MAX);
            h.core.set_output_enabled(true).unwrap();
            h.core.set_action(0, Some(Action::Session(action)));
            press(&mut h.core, 0, false, Duration::ZERO);
            for ms in [500,1000,1500,2000,2500,2999] { h.core.tick(Duration::from_millis(ms)); }
            assert!(h.launched.lock().unwrap().is_empty());
            h.core.tick(Duration::from_millis(3000));
            h.core.tick(Duration::from_millis(3500));
            assert_eq!(h.launched.lock().unwrap().as_slice(), &[action.argv().iter().map(|s| s.to_string()).collect::<Vec<_>>()]);
        }
    }

    #[test]
    fn session_hold_cancelled_on_raw_release_or_group_change_or_disconnect() {
        for scenario in 0..3 {
            let mut h = harness_with(Some(device(Transport::Wired)), Duration::from_millis(100), true, Duration::MAX);
            h.core.set_output_enabled(true).unwrap();
            h.core.set_action(0, Some(Action::Session(SessionAction::PowerOff)));
            press(&mut h.core, 0, false, Duration::ZERO);
            for ms in [500,1000,1500,2000,2500,2990] { h.core.tick(Duration::from_millis(ms)); }
            match scenario { 0 => release_report(&mut h.core, Duration::from_millis(2999)), 1 => h.core.switch_group(1), _ => { *h.detection.lock().unwrap() = detection(None); } }
            h.core.tick(Duration::from_millis(3000));
            h.core.tick(Duration::from_millis(3500));
            assert!(h.launched.lock().unwrap().is_empty(), "scenario {scenario}");
        }
    }

    #[test]
    fn macro_binding_plays_typed_steps_in_order() {
        use crate::keymap::Key;
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.set_output_enabled(true).unwrap();
        let seq = crate::macro_seq::MacroSequence::parse(
            "Macro:Jump; Ctrl+F13; Delay:60; Ctrl+F14",
        )
        .unwrap();
        h.core.set_action(0, Some(Action::Macro(seq)));
        press(&mut h.core, 0, false, Duration::ZERO);
        for t in [
            Duration::from_millis(10),
            Duration::from_millis(50),
            Duration::from_millis(200),
            Duration::from_millis(1000),
        ] {
            h.core.tick(t);
        }
        let trace = sink_trace(&h);
        assert!(trace.iter().any(|e| e == &format!("P{}", Key::F13.keycode())), "{trace:?}");
        assert!(trace.iter().any(|e| e == &format!("R{}", Key::F13.keycode())), "{trace:?}");
        assert!(trace.iter().any(|e| e == &format!("P{}", Key::F14.keycode())), "{trace:?}");
        assert!(trace.iter().any(|e| e == &format!("R{}", Key::F14.keycode())), "{trace:?}");
        assert!(h.core.macro_running().is_none(), "macro finished");
        assert!(h.sink.lock().unwrap().pressed().is_empty(), "no stuck keys");
    }

    #[test]
    fn macro_repeat_replays_the_sequence() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.set_output_enabled(true).unwrap();
        let seq = crate::macro_seq::MacroSequence::parse("Macro:Loop; F13; F14; Repeat:2").unwrap();
        h.core.set_action(0, Some(Action::Macro(seq)));
        press(&mut h.core, 0, false, Duration::ZERO);
        for t in [
            Duration::from_millis(10),
            Duration::from_millis(200),
            Duration::from_millis(1000),
            Duration::from_millis(6000),
            Duration::from_millis(9000),
        ] {
            h.core.tick(t);
        }
        let trace = sink_trace(&h);
        let f13_p = trace.iter().filter(|e| *e == &format!("P{}", crate::keymap::Key::F13.keycode())).count();
        let f13_r = trace.iter().filter(|e| *e == &format!("R{}", crate::keymap::Key::F13.keycode())).count();
        let f14_p = trace.iter().filter(|e| *e == &format!("P{}", crate::keymap::Key::F14.keycode())).count();
        let f14_r = trace.iter().filter(|e| *e == &format!("R{}", crate::keymap::Key::F14.keycode())).count();
        assert_eq!((f13_p, f13_r, f14_p, f14_r), (2, 2, 2, 2), "{trace:?}");
        assert!(h.core.macro_running().is_none());
        assert!(h.sink.lock().unwrap().pressed().is_empty(), "no stuck keys");
    }

    #[test]
    fn macro_is_cancelled_by_group_switch_and_releases_pressed_chord() {
        use crate::keymap::Key;
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.set_output_enabled(true).unwrap();
        let seq = crate::macro_seq::MacroSequence::parse("Macro:Wait; F13; Delay:900").unwrap();
        h.core.set_action(0, Some(Action::Macro(seq)));
        press(&mut h.core, 0, false, Duration::ZERO);
        h.core.tick(Duration::from_millis(10));
        // The first chord tap is held (pressed, not yet released).
        assert!(
            h.sink.lock().unwrap().pressed().contains(&Key::F13.keycode()),
            "chord tap should be held"
        );
        h.core.switch_group(1);
        assert!(h.core.macro_running().is_none(), "group change cancels the macro");
        // The held macro chord must have been released: no stuck keys.
        assert!(h.sink.lock().unwrap().pressed().is_empty(), "no stuck keys after cancel");
        h.core.tick(Duration::from_millis(1000));
        assert!(h.sink.lock().unwrap().pressed().is_empty());
    }

    #[test]
    fn replacing_macro_releases_previous_chord() {
        use crate::keymap::Key;
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.set_output_enabled(true).unwrap();
        h.core.start_macro(0, crate::macro_seq::MacroSequence::parse("Macro:First; F13; Delay:900").unwrap());
        h.core.tick(Duration::from_millis(10));
        assert!(h.sink.lock().unwrap().pressed().contains(&Key::F13.keycode()));
        h.core.start_macro(1, crate::macro_seq::MacroSequence::parse("Macro:Second; Delay:100; F14").unwrap());
        assert!(h.sink.lock().unwrap().pressed().is_empty());
        for ms in [20, 200, 300, 1000] { h.core.tick(Duration::from_millis(ms)); }
        assert!(h.sink.lock().unwrap().pressed().is_empty());
        assert!(h.core.macro_running().is_none());
    }

    #[test]
    fn macro_without_output_is_preview_only() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        let seq = crate::macro_seq::MacroSequence::parse("Macro:Preview; F13; Delay:50").unwrap();
        h.core.set_action(0, Some(Action::Macro(seq)));
        press(&mut h.core, 0, false, Duration::ZERO);
        for t in [
            Duration::from_millis(10),
            Duration::from_millis(100),
            Duration::from_millis(1000),
        ] {
            h.core.tick(t);
        }
        assert!(h.core.macro_running().is_none(), "macro finished");
        assert!(h.sink.lock().unwrap().pressed().is_empty(), "no key output without output enabled");
    }

    #[test]
    fn stop_macro_cancels_a_running_macro() {
        let mut h = harness(Some(device(Transport::Wired)), Duration::ZERO);
        h.core.set_output_enabled(true).unwrap();
        let seq = crate::macro_seq::MacroSequence::parse("Macro:Wait; Delay:900; F13").unwrap();
        h.core.set_action(0, Some(Action::Macro(seq)));
        press(&mut h.core, 0, false, Duration::ZERO);
        h.core.tick(Duration::from_millis(20));
        assert!(h.core.macro_running().is_some());
        h.core.stop_macro();
        assert!(h.core.macro_running().is_none(), "stop_macro cancels");
        h.core.tick(Duration::from_millis(1000));
        assert!(h.sink.lock().unwrap().pressed().is_empty(), "no stuck keys");
    }

    #[test]
    fn button_color_override_temporarily_colours_side_zone() {
        use crate::lighting::Rgb;
        let mut h = harness_with(
            Some(device(Transport::Wired)),
            Duration::ZERO,
            true,
            Duration::MAX,
        );
        assert!(h.core.session_active());
        let group = h.core.active_group();
        h.core
            .profile_mut()
            .group_mut(group)
            .button_color_overrides[0] = Some(Rgb::new(0x11, 0x22, 0x33));
        press(&mut h.core, 0, false, Duration::ZERO);
        h.core.tick(Duration::from_millis(30));
        // The override colour was written to the shared side zone...
        let frames = h.control.lock().unwrap().frames.clone();
        let expected_override = crate::lighting::frame(
            Transport::Wired,
            &crate::lighting::write_payload([Rgb::BABY_BLUE, Rgb::new(0x11, 0x22, 0x33)]),
        );
        assert!(
            frames.iter().any(|f| f == &expected_override),
            "override frame not written: {frames:?}"
        );
        // ...then restored after the feedback window.
        h.core.tick(Duration::from_millis(1000));
        let frames = h.control.lock().unwrap().frames.clone();
        let expected_restore = crate::lighting::frame(
            Transport::Wired,
            &crate::lighting::write_payload([Rgb::BABY_BLUE, h.core.group_color(group)]),
        );
        assert!(
            frames.iter().any(|f| f == &expected_restore),
            "restore frame not written: {frames:?}"
        );
    }

    #[test]
    fn button_preview_survives_delayed_tick_and_restores_shared_zone_wireless() {
        let mut h = harness_with(Some(device(Transport::Wireless)), Duration::ZERO, true, Duration::MAX);
        let group = h.core.active_group();
        let color = Rgb::new(0x2b, 0xad, 0xc0);
        let saved_side = h.core.profile().lighting.side;
        h.core.set_button_color_override(group, 1, Some(color));
        assert!(h.core.preview_button_feedback(group, 1, color));
        // A busy tray/UI may not poll again for a while.
        h.core.tick(Duration::from_millis(1500));
        let expected = crate::lighting::frame(Transport::Wireless,
            &crate::lighting::write_payload([h.core.profile().lighting.logo, color]));
        assert!(h.control.lock().unwrap().frames.iter().any(|f| f == &expected));
        let count = h.control.lock().unwrap().frames.iter().filter(|f| *f == &expected).count();
        h.core.tick(Duration::from_millis(2000));
        assert_eq!(h.control.lock().unwrap().frames.iter().filter(|f| *f == &expected).count(), count);
        assert!(h.core.button_press_feedback.is_some());
        h.core.tick(Duration::from_millis(2500));
        assert!(h.core.button_press_feedback.is_none());
        assert_eq!(h.core.button_color_override(group,1),Some(color));
        assert_eq!(h.core.profile().lighting.side,saved_side);
        let restore = crate::lighting::frame(Transport::Wireless, &crate::lighting::write_payload([h.core.profile().lighting.logo, h.core.group_color(group)]));
        assert_eq!(h.control.lock().unwrap().frames.last(),Some(&restore));
        let saved = h.core.deps.profile_store.load(AUTOSAVE_PROFILE).unwrap();
        assert_eq!(saved.group(group).button_color_overrides[1],Some(color));
    }

}
