//! Headless UI tests with real egui layout rectangles.
//!
//! These tests render the actual app at 1040x720 and 1320x940, assert that all
//! thirteen control tiles are inside the screen and non-overlapping, then drive
//! pointer and text events to test selection, remapping and rapid-tap flashes.
//! Device/sink factories panic if the UI ever tries to open a backend.

use q_control::app::{QControlApp, UiLayout};
use q_control::action::Action;
use q_control::apps::AppCatalog;
use q_control::detect::{Detection, UsbMatch};
use q_control::input::{word_from_controls, Transport};
use q_control::keymap::KeyChord;
use q_control::profile::ProfileStore;
use q_control::runtime::{AppCore, RuntimeDeps};
use q_control::usb::ReadStrategy;
use q_control::{CONTROL_COUNT, DPI_CONTROL};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn device() -> UsbMatch {
    UsbMatch {
        transport: Transport::Wireless,
        sysfs_dir: "/sys/headless-test/1-9".into(),
        vid: 0x1b1c,
        pid: 0x1bdc,
        manufacturer: Some("Corsair".into()),
        product: Some("Scimitar Elite Wireless".into()),
        serial: None,
        bus: 1,
        devnum: 4,
        control_interface: 1,
        protocol_target: 0x09,
        control_usb_endpoints: vec![0x04, 0x84],
        control_hidraw: None,
        side_hidraw: None,
    }
}

fn core(with_device: bool, detection_enabled: bool) -> (AppCore, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let detection = Arc::new(Mutex::new(if with_device {
        let mut d = Detection::default();
        d.wireless = Some(device());
        d.selected = d.wireless.clone();
        d
    } else {
        Detection::default()
    }));
    let deps = RuntimeDeps {
        detector: {
            let detection = detection.clone();
            Box::new(move || detection.lock().unwrap().clone())
        },
        control_factory: Box::new(|_| {
            panic!("headless UI test must never open a control backend")
        }),
        sink_factory: Box::new(|| panic!("headless UI test must never open a key sink")),
        launcher: Box::new(|_| Ok(())),
        profile_store: ProfileStore::new(dir.path().join("profiles")),
        session_max: Duration::from_secs(30),
        scan_interval: Duration::from_secs(1),
        debounce: Duration::from_millis(5),
        auto_session: false,
    };
    let mut core = AppCore::new(deps, detection_enabled);
    core.tick(Duration::ZERO);
    (core, dir)
}

fn report(transport: Transport, controls: u16) -> Vec<u8> {
    let word = word_from_controls(controls);
    let header = transport.expected_header();
    let mut bytes = vec![header[0], header[1]];
    bytes.extend_from_slice(&word.to_le_bytes());
    bytes.extend_from_slice(&[0, 0]);
    bytes
}

struct Harness {
    ctx: egui::Context,
    app: QControlApp,
    screen: egui::Rect,
    /// Deterministic egui time, one frame per step.
    clock: f64,
    _dir: tempfile::TempDir,
}

impl Harness {
    fn new(with_device: bool, size: (f32, f32)) -> Self {
        let (core, dir) = core(with_device, true);
        let screen = egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(size.0, size.1),
        );
        Self {
            ctx: egui::Context::default(),
            app: QControlApp::new(core, ReadStrategy::InputReport),
            screen,
            clock: 0.0,
            _dir: dir,
        }
    }

    fn from_core(core: AppCore, dir: tempfile::TempDir, size: (f32, f32)) -> Self {
        let screen = egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(size.0, size.1),
        );
        Self {
            ctx: egui::Context::default(),
            app: QControlApp::new(core, ReadStrategy::InputReport),
            screen,
            clock: 0.0,
            _dir: dir,
        }
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> &UiLayout {
        let input = egui::RawInput {
            screen_rect: Some(self.screen),
            time: Some(self.clock),
            events,
            ..Default::default()
        };
        self.clock += 1.0 / 60.0;
        let mut output = self.ctx.run_ui(input, |ui| self.app.draw_ui(ui));
        output.textures_delta.clear();
        self.app.layout()
    }

    fn press(&mut self, pos: egui::Pos2) {
        self.frame(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
        ]);
    }

    fn release(&mut self, pos: egui::Pos2) {
        self.frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }]);
    }

    fn click(&mut self, pos: egui::Pos2) {
        self.frame(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
        ]);
        self.frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }]);
    }

    fn text(&mut self, text: &str) {
        self.frame(vec![egui::Event::Text(text.to_string())]);
    }

    fn escape(&mut self) {
        self.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        }]);
    }
}

fn contains(outer: egui::Rect, inner: egui::Rect) -> bool {
    inner.min.x >= outer.min.x
        && inner.min.y >= outer.min.y
        && inner.max.x <= outer.max.x
        && inner.max.y <= outer.max.y
}

fn overlaps(a: egui::Rect, b: egui::Rect) -> bool {
    a.min.x < b.max.x && b.min.x < a.max.x && a.min.y < b.max.y && b.min.y < a.max.y
}

#[test]
fn all_thirteen_tiles_fit_and_are_clickable_at_both_sizes() {
    for size in [(1040.0, 720.0), (1320.0, 940.0)] {
        let mut h = Harness::new(true, size);
        let screen = h.screen;
        let layout = h.frame(Vec::new()).clone();
        assert_eq!(layout.screen, screen);
        let mut rects = Vec::new();
        for index in 0..CONTROL_COUNT {
            let rect = layout.tiles[index]
                .unwrap_or_else(|| panic!("tile {index} missing at {size:?}"));
            assert!(contains(screen, rect), "tile {index} outside screen at {size:?}: {rect:?}");
            assert!(
                rect.width() >= 60.0 && rect.height() >= 25.0,
                "tile {index} too small at {size:?}: {rect:?}"
            );
            rects.push((index, rect));
        }
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                assert!(
                    !overlaps(rects[i].1, rects[j].1),
                    "tiles {} and {} overlap at {size:?}",
                    rects[i].0,
                    rects[j].0
                );
            }
        }

        // Click every side tile and the DPI tile at both sizes. The editor
        // overlay opens on each click, so dismiss it before the next one.
        for index in 0..12 {
            let center = h.app.layout().tiles[index].unwrap().center();
            h.click(center);
            assert_eq!(
                h.app.selected_control(),
                Some(index),
                "B{} click at {size:?}",
                index + 1
            );
            h.escape();
        }
        let dpi = h.app.layout().tiles[DPI_CONTROL].unwrap().center();
        h.click(dpi);
        assert_eq!(
            h.app.selected_control(),
            Some(DPI_CONTROL),
            "DPI click at {size:?}"
        );
        h.escape();
    }
}

#[test]
fn cluster_popup_adds_only_on_request_and_selects_without_losing_groups() {
    let mut h=Harness::new(true,(1040.,720.));
    h.app.core_mut().set_action(0,Some(Action::Key(KeyChord::parse("F13").unwrap())));
    h.frame(Vec::new());
    assert!(h.app.layout().layer_buttons.iter().all(Option::is_none));
    assert_eq!(h.app.core_mut().profile().cluster_count(),1);
    let menu=h.app.layout().cluster_menu.expect("cluster chooser").center();
    h.click(menu);h.frame(Vec::new());
    assert_eq!(h.app.layout().cluster_rows.len(),1);
    h.click(h.app.layout().add_cluster_button.expect("add cluster").center());
    assert_eq!(h.app.core_mut().profile().cluster_count(),2);
    assert_eq!(h.app.core_mut().active_cluster(),1);
    assert!(h.app.core_mut().profile().groups.iter().all(|g|g.bindings.iter().all(Option::is_none)));
    assert_eq!(h.app.mapping(0),None);
    h.click(h.app.layout().cluster_menu.expect("cluster chooser").center());h.frame(Vec::new());
    h.click(h.app.layout().cluster_rows[0].center());
    assert_eq!(h.app.core_mut().active_cluster(),0);
    assert_eq!(h.app.mapping(0),Some(Action::Key(KeyChord::parse("F13").unwrap())));
}

#[test]
fn group_switches_are_visible_and_clickable_at_both_sizes() {
    use q_control::profile::MAX_GROUPS;
    for size in [(1040.0, 720.0), (1320.0, 940.0)] {
        let mut h = Harness::new(true, size);
        let screen = h.screen;
        h.app.core_mut().rename_group(0,"Studio Mix").unwrap();
        h.app.core_mut().rename_group(7,"Live Performance").unwrap();
        h.frame(Vec::new());
        assert_eq!(h.app.layout().group_labels[0],"Studio Mix");assert_eq!(h.app.layout().group_labels[7],"Live Performance");
        let rects: Vec<egui::Rect> = (0..MAX_GROUPS)
            .map(|index| {
                h.app.layout().group_buttons[index]
                    .unwrap_or_else(|| panic!("group {index} missing at {size:?}"))
            })
            .collect();
        for (index, rect) in rects.iter().enumerate() {
            assert!(
                contains(screen, *rect),
                "group {index} outside screen at {size:?}: {rect:?}"
            );
            assert!(
                rect.width() >= 40.0 && rect.height() >= 18.0,
                "group {index} too small at {size:?}: {rect:?}"
            );
        }
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                assert!(!overlaps(rects[i], rects[j]), "groups {i}/{j} overlap at {size:?}");
            }
        }
        for index in 0..MAX_GROUPS {
            let center = h.app.layout().group_buttons[index].unwrap().center();
            h.click(center);
            assert_eq!(h.app.active_group(), index, "group {index} click at {size:?}");
        }
    }
}

#[test]
fn live_connection_chips_reflect_transport_at_both_sizes() {
    for size in [(1040.0, 720.0), (1320.0, 940.0)] {
        let mut h = Harness::new(true, size);
        let screen = h.screen;
        let layout = h.frame(Vec::new()).clone();
        assert_eq!(layout.connection_present, [false, true], "at {size:?}");
        assert_eq!(layout.connection_selected, [false, true], "at {size:?}");
        // One status chip only, on the selected transport's slot.
        assert!(layout.connection_buttons[0].is_none(), "no duplicate chip at {size:?}");
        let wireless = layout.connection_buttons[1].expect("wireless status chip");
        assert!(contains(screen, wireless), "status chip outside at {size:?}");
        // Clicking rescans; the unchanged device stays selected.
        h.click(wireless.center());
        assert_eq!(h.app.layout().connection_present, [false, true]);
        assert_eq!(h.app.layout().connection_selected, [false, true]);
    }
}

#[test]
fn popup_blocks_clicks_to_the_grid_behind_it() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    let b1 = h.app.layout().tiles[0].unwrap().center();
    h.click(b1);
    assert_eq!(h.app.selected_control(), Some(0));
    let b5 = h.app.layout().tiles[4].unwrap().center();
    h.click(b5);
    assert_eq!(
        h.app.selected_control(),
        Some(0),
        "the popup must block the grid behind it"
    );
}

#[test]
fn browse_actions_picker_binds_from_the_full_action_view() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    let b1 = h.app.layout().tiles[0].unwrap().center();
    h.click(b1);
    let browse = h.app.layout().editor_browse.expect("browse actions button");
    h.click(browse.center());
    h.frame(Vec::new());
    let play = h.app.layout().picker_quick[0].expect("quick action in picker");
    h.click(play.center());
    h.frame(Vec::new());
    let apply = h.app.layout().editor_apply.expect("apply button");
    h.click(apply.center());
    assert_eq!(
        h.app.mapping(0),
        Some(Action::Key(KeyChord::parse("MediaPlayPause").unwrap()))
    );
}

#[test]
fn nav_tabs_are_visible_at_both_sizes() {
    for size in [(1040.0, 720.0), (1320.0, 940.0)] {
        let mut h = Harness::new(true, size);
        let screen = h.screen;
        let layout = h.frame(Vec::new()).clone();
        let nav = layout
            .nav
            .unwrap_or_else(|| panic!("nav missing at {size:?}"));
        assert!(contains(screen, nav), "nav outside screen at {size:?}: {nav:?}");
        assert!(
            nav.width() > 100.0 && nav.height() > 20.0,
            "nav too small at {size:?}: {nav:?}"
        );
    }
}

#[test]
fn selecting_b4_and_remapping_through_the_editor() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());

    let b4 = h.app.layout().tiles[3].unwrap().center();
    h.click(b4);
    assert_eq!(h.app.selected_control(), Some(3));
    assert_eq!(h.app.mapping(3), None);
    assert!(h.app.editor_open(), "overlay should be open after a tile click");

    let text_rect = h.app.layout().editor_text.expect("editor text field");
    assert!(
        contains(h.screen, text_rect),
        "editor text field off-screen: {text_rect:?} screen {:?}",
        h.screen
    );
    h.click(text_rect.center());
    h.text("F13");
    assert_eq!(h.app.editor_input(), "F13", "text field did not receive the text");

    let apply = h.app.layout().editor_apply.expect("apply button");
    h.click(apply.center());
    assert_eq!(
        h.app.mapping(3),
        Some(Action::Key(KeyChord::parse("F13").unwrap()))
    );

    // The tile and the editor both reflect the new assignment.
    assert!(h
        .app
        .layout()
        .tiles
        .iter()
        .all(|r| r.is_some()));
}

#[test]
fn global_cycle_button_label_does_not_show_shadowed_mic() {
    let mut h = Harness::new(true, (1040.0,720.0));
    h.app.core_mut().set_action(11, Some(Action::ChatGptMicToggle));
    h.app.core_mut().set_cycle_control(Some(11));
    h.frame(Vec::new());
    assert_eq!(h.app.tile_label(11), "Switch groups");
    assert_eq!(h.app.mapping(11), Some(Action::ChatGptMicToggle));
    h.app.core_mut().set_cycle_control(None);
    assert_eq!(h.app.tile_label(11), "GPT MIC");
}

#[test]
fn chatgpt_mic_quick_action_applies_to_selected_button() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    h.click(h.app.layout().tiles[0].unwrap().center());
    h.click(h.app.layout().quick_actions[7].unwrap().center());
    h.click(h.app.layout().editor_apply.unwrap().center());
    assert_eq!(h.app.mapping(0), Some(Action::ChatGptMicToggle));
}

#[test]
fn quick_actions_and_layer_editing_through_the_ui() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    assert_eq!(h.app.editing_layer(), None);

    // Selecting B1 opens the editor overlay; bind Play/Pause from Quick Actions.
    let b1 = h.app.layout().tiles[0].unwrap().center();
    h.click(b1);
    let play = h.app.layout().quick_actions[0].expect("play quick action");
    h.click(play.center());
    let apply = h.app.layout().editor_apply.expect("apply");
    h.click(apply.center());
    assert_eq!(
        h.app.mapping(0),
        Some(Action::Key(KeyChord::parse("MediaPlayPause").unwrap()))
    );

    // Legacy layers remain accessible under Advanced.
    h.click(h.app.layout().advanced_layers_button.expect("advanced layers").center());
    let layer = h.app.layout().layer_buttons[0].expect("layer 1 chip");
    h.click(layer.center());
    assert_eq!(h.app.editing_layer(), Some(0));

    // Close, select B2, bind Next in the layer.
    h.escape();
    let b2 = h.app.layout().tiles[1].unwrap().center();
    h.click(b2);
    let next = h.app.layout().quick_actions[1].expect("next quick action");
    h.click(next.center());
    let apply = h.app.layout().editor_apply.expect("apply");
    h.click(apply.center());
    assert_eq!(
        h.app.mapping(1),
        Some(Action::Key(KeyChord::parse("MediaNext").unwrap()))
    );

    // Back to the group: the layer mapping is separate.
    h.escape();
    h.frame(Vec::new());
    let layer = h.app.layout().layer_buttons[0].unwrap();
    h.click(layer.center());
    assert_eq!(h.app.editing_layer(), None);
    assert_eq!(h.app.mapping(1), None);
    assert_eq!(
        h.app.mapping(0),
        Some(Action::Key(KeyChord::parse("MediaPlayPause").unwrap()))
    );
}

#[test]
fn holding_a_layer_chip_peeks_without_retargeting_the_editor() {
    use q_control::profile::GROUP_BINDING_COUNT;
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    h.app
        .core_mut()
        .set_layer_action(0, 1, Some(Action::Key(KeyChord::parse("F13").unwrap())));
    h.frame(Vec::new());

    // A quick click still toggles layer editing.
    h.click(h.app.layout().advanced_layers_button.expect("advanced layers").center());
    let chip = h.app.layout().layer_buttons[0].expect("layer 1 chip").center();
    h.click(chip);
    assert_eq!(h.app.editing_layer(), Some(0));
    let chip = h.app.layout().layer_buttons[0].expect("layer 1 chip").center();
    h.click(chip);
    assert_eq!(h.app.editing_layer(), None);

    // Holding the chip previews the layer without changing the edit target.
    let chip = h.app.layout().layer_buttons[0].expect("layer 1 chip").center();
    h.press(chip);
    assert_eq!(
        h.app.layout().peek_layer,
        None,
        "no peek before the hold threshold"
    );
    for _ in 0..20 {
        h.frame(Vec::new());
    }
    let layout = h.app.layout().clone();
    assert_eq!(layout.peek_layer, Some(0));
    assert_eq!(layout.peek_rows.len(), GROUP_BINDING_COUNT);
    assert_eq!(
        h.app.editing_layer(),
        None,
        "peeking must not retarget the editor"
    );

    // Releasing after the hold dismisses the peek without toggling edit.
    h.release(chip);
    assert_eq!(h.app.layout().peek_layer, None);
    assert_eq!(h.app.editing_layer(), None, "a long hold is not a click");
}

#[test]
fn key_capture_fills_the_editor_and_applies() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    let b2 = h.app.layout().tiles[1].unwrap().center();
    h.click(b2);
    assert_eq!(h.app.selected_control(), Some(1));

    let capture = h.app.layout().editor_capture.expect("capture button");
    h.click(capture.center());
    h.frame(vec![egui::Event::Key {
        key: egui::Key::F13,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers {
            ctrl: true,
            shift: true,
            ..Default::default()
        },
    }]);
    let apply = h.app.layout().editor_apply.expect("apply button");
    h.click(apply.center());
    assert_eq!(
        h.app.mapping(1),
        Some(Action::Key(KeyChord::parse("Ctrl+Shift+F13").unwrap()))
    );
}

#[test]
fn rapid_tap_flashes_even_after_release() {
    let (mut core, dir) = core(true, true);
    let transport = core.selected().unwrap().transport;
    core.ingest_report(&report(transport, 1 << 3), Duration::ZERO);
    core.ingest_report(&report(transport, 0), Duration::from_millis(1));
    core.tick(Duration::from_millis(10)); // commit the debounced release
    assert!(!core.held()[3], "button is not held after the tap");
    assert!(core.recent_press_age(3, Duration::from_millis(10)).is_some());

    let mut h = Harness::from_core(core, dir, (1040.0, 720.0));
    let layout = h.frame(Vec::new());
    assert!(!layout.held[3]);
    assert!(layout.tap[3], "TAP flash must be visible after a rapid release");
}

#[test]
fn escape_backs_out_of_the_library_then_the_editor() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    let b1 = h.app.layout().tiles[0].unwrap().center();
    h.click(b1);
    assert!(h.app.editor_open());
    let browse = h.app.layout().editor_browse.expect("browse actions");
    h.click(browse.center());
    assert!(h.app.picker_open());
    h.escape();
    assert!(h.app.editor_open(), "one Escape leaves the library only");
    assert!(!h.app.picker_open());
    h.escape();
    assert!(!h.app.editor_open(), "the next Escape closes the editor");
}

#[test]
fn invalid_action_text_disables_apply() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    let b1 = h.app.layout().tiles[0].unwrap().center();
    h.click(b1);
    let text = h.app.layout().editor_text.expect("editor text field");
    h.click(text.center());
    h.text("F13");
    assert!(
        h.app.layout().editor_apply_enabled,
        "a valid chord enables Apply"
    );
    // Fresh editor on another button: invalid text disables Apply.
    h.escape();
    let b2 = h.app.layout().tiles[1].unwrap().center();
    h.click(b2);
    let text = h.app.layout().editor_text.expect("editor text field");
    h.click(text.center());
    h.text("not_a_key!!!");
    assert!(
        !h.app.layout().editor_apply_enabled,
        "an invalid action disables Apply instead of failing on click"
    );
}

#[test]
fn choosing_an_action_puts_it_in_recent() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    let b1 = h.app.layout().tiles[0].unwrap().center();
    h.click(b1);
    let browse = h.app.layout().editor_browse.expect("browse actions");
    h.click(browse.center());
    h.frame(Vec::new());
    assert!(h.app.layout().picker_recent.is_empty());
    let quick = h.app.layout().picker_quick[0].expect("quick action");
    h.click(quick.center());
    h.frame(Vec::new());
    let browse = h.app.layout().editor_browse.expect("browse actions again");
    h.click(browse.center());
    h.frame(Vec::new());
    assert!(
        !h.app.layout().picker_recent.is_empty(),
        "the chosen action is offered under Recent"
    );
}

#[test]
fn duplicate_binding_is_reported_in_the_editor() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    let b1 = h.app.layout().tiles[0].unwrap().center();
    h.click(b1);
    let quick = h.app.layout().quick_actions[0].expect("play/pause quick action");
    h.click(quick.center());
    let apply = h.app.layout().editor_apply.expect("apply");
    h.click(apply.center());
    h.escape();
    let b2 = h.app.layout().tiles[1].unwrap().center();
    h.click(b2);
    let quick = h.app.layout().quick_actions[0].expect("play/pause quick action");
    h.click(quick.center());
    let apply = h.app.layout().editor_apply.expect("apply");
    h.click(apply.center());
    h.frame(Vec::new());
    assert_eq!(
        h.app.layout().editor_conflict,
        Some(0),
        "B2 duplicates B1 and the editor should say so"
    );
}

#[test]
fn list_view_filters_and_opens_bindings() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    let b1 = h.app.layout().tiles[0].unwrap().center();
    h.click(b1);
    let quick = h.app.layout().quick_actions[0].expect("play/pause quick action");
    h.click(quick.center());
    let apply = h.app.layout().editor_apply.expect("apply");
    h.click(apply.center());
    h.escape();

    let list = h.app.layout().view_buttons[1].expect("list view button");
    h.click(list.center());
    h.frame(Vec::new());
    assert!(h.app.layout().list_rows[0].is_some());
    assert!(h.app.layout().list_rows[1].is_some());

    let bound = h.app.layout().filter_buttons[1].expect("bound filter");
    h.click(bound.center());
    h.frame(Vec::new());
    assert!(h.app.layout().list_rows[0].is_some(), "B1 is bound");
    assert!(h.app.layout().list_rows[1].is_none(), "B2 is open");

    let open = h.app.layout().filter_buttons[2].expect("open filter");
    h.click(open.center());
    h.frame(Vec::new());
    assert!(h.app.layout().list_rows[0].is_none(), "B1 is not open");
    let b2 = h.app.layout().list_rows[1].expect("B2 row");
    h.click(b2.center());
    assert_eq!(h.app.selected_control(), Some(1));
}

#[test]
fn app_library_fills_the_editor_with_a_launch_action() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("applications")).unwrap();
    std::fs::write(
        dir.path().join("applications/term.desktop"),
        "[Desktop Entry]\nType=Application\nName=Terminal\nExec=/usr/bin/term --flag\nCategories=System;\n",
    )
    .unwrap();
    let catalog = AppCatalog::from_data_dirs(&[dir.path().join("applications")]);

    let mut h = Harness::new(true, (1040.0, 720.0));
    h.app.set_app_catalog(catalog);
    h.frame(Vec::new());
    let b1 = h.app.layout().tiles[0].unwrap().center();
    h.click(b1);
    let browse = h.app.layout().editor_browse.expect("browse actions");
    h.click(browse.center());
    h.frame(Vec::new());
    let apps = h.app.layout().apps_button.expect("browse apps button");
    h.click(apps.center());
    h.frame(Vec::new());
    assert!(h.app.apps_open(), "app library should be open");
    let row = h.app.layout().app_rows[0];
    h.click(row.center());
    h.frame(Vec::new());
    assert!(!h.app.apps_open(), "choosing an app returns to the editor");
    assert_eq!(h.app.editor_input(), "Launch:/usr/bin/term --flag");
    let apply = h.app.layout().editor_apply.expect("apply button");
    h.click(apply.center());
    assert_eq!(
        h.app.mapping(0),
        Some(Action::Launch(vec![
            "/usr/bin/term".to_string(),
            "--flag".to_string()
        ]))
    );
}

#[test]
fn shell_pages_switch_from_the_nav() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    for (slot, page) in [(0, "mouse"), (1, "lighting"), (2, "profiles"), (3, "settings"), (4, "library")] {
        let rect = h
            .app
            .layout()
            .nav_buttons[slot]
            .unwrap_or_else(|| panic!("nav {page} missing"));
        h.click(rect.center());
        assert_eq!(h.app.page(), page);
        h.frame(Vec::new());
    }
}

#[test]
fn theme_change_does_not_touch_group_colours_or_lighting() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    let settings = h.app.layout().nav_buttons[3].expect("settings nav");
    h.click(settings.center());
    h.frame(Vec::new());

    let before_group = h.app.core().group_color(0).to_array();
    let before_logo = h.app.core().requested_lighting().logo.to_array();
    let before_side = h.app.core().requested_lighting().side.to_array();
    assert_ne!(h.app.theme(), "ivory-atelier");

    let ivory = h.app.layout().theme_buttons[1].expect("Ivory Atelier chip");
    h.click(ivory.center());
    h.frame(Vec::new());

    assert_eq!(h.app.theme(), "ivory-atelier");
    assert_eq!(h.app.core().group_color(0).to_array(), before_group);
    assert_eq!(h.app.core().requested_lighting().logo.to_array(), before_logo);
    assert_eq!(h.app.core().requested_lighting().side.to_array(), before_side);
}

#[test]
fn a_physical_press_selects_its_tile() {
    let mut h = Harness::new(true, (1040.0, 720.0));
    h.frame(Vec::new());
    assert_eq!(h.app.selected_control(), None);
    let transport = h.app.core().selected().unwrap().transport;
    let word = word_from_controls(1 << 4); // B5
    let header = transport.expected_header();
    let mut report = vec![header[0], header[1]];
    report.extend_from_slice(&word.to_le_bytes());
    report.extend_from_slice(&[0, 0]);
    h.app
        .core_mut()
        .ingest_report(&report, Duration::from_millis(10));
    h.frame(Vec::new());
    assert_eq!(h.app.selected_control(), Some(4), "pressing B5 selects B5");
}

#[test]
fn lighting_renders_once_and_preview_buttons_are_interactive() {
    for size in [(1040.0,720.0),(1320.0,940.0)] {
        let mut h=Harness::new(true,size);
        h.frame(Vec::new());
        h.click(h.app.layout().nav_buttons[1].unwrap().center());
        h.frame(Vec::new());
        assert_eq!(h.app.layout().lighting_preview_count,1);
        assert!(h.app.layout().lighting_mouse_buttons.iter().all(Option::is_some));
        let group=h.app.core().active_group();
        let override_color=q_control::lighting::Rgb::new(0x33,0x88,0xdd);
        h.app.core_mut().set_button_color_override(group,1,Some(override_color));
        h.frame(Vec::new());
        assert_eq!(h.app.layout().lighting_preview_colors[1],override_color.to_array());
        let transport=h.app.core().selected().unwrap().transport;
        h.app.core_mut().ingest_report(&report(transport,1<<1),Duration::from_millis(10));
        h.frame(Vec::new());
        assert!(h.app.layout().lighting_preview_pressed[1]);
        assert!(!h.app.layout().lighting_preview_pressed[0]);
        let b2=h.app.layout().lighting_mouse_buttons[1].unwrap();
        h.click(b2.center());
        h.frame(Vec::new());
        assert_eq!(h.app.layout().lighting_preview_count,1);
        assert_eq!(h.app.layout().lighting_override_rows.len(),12);
    }
}

#[test]
fn cluster_one_has_twelve_selectable_groups() {
    let mut h=Harness::new(true,(1320.0,940.0));h.frame(Vec::new());
    assert_eq!(h.app.core().profile().groups.len(),12);
    h.click(h.app.layout().group_buttons[3].unwrap().center());h.frame(Vec::new());assert_eq!(h.app.active_group(),3);
    assert!(h.app.layout().group_buttons[3].is_some());
    h.click(h.app.layout().group_buttons[0].unwrap().center());assert_eq!(h.app.active_group(),0);
}
