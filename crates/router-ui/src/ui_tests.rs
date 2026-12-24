//! Headless tests of the real screens (`egui_kittest`): they draw `RouterApp` against a scripted
//! daemon, find widgets by their accessible names, and press them with synthetic pointer events.

use crate::app::RouterApp;
use crate::governor::{Rate, Repaint};
use crate::link::{Link, Session};
use crate::model::Conn;
use crate::testing::{FakeDaemon, sample_meters};
use crate::view::{PILLAR_W, STRIP_W};
use app_core::types::{
    Command, IncomingStream, LinkState, OutgoingStream, PeerState, SeenSenderState, TxState,
};
use app_core::ui_state::{GraphicsSettings, LayoutMode, UiMode};
use audio_types::{
    FixedStr, LanRxConfig, LanTxConfig, NetworkBufferPreset, SinkEndpoint, SourceEndpoint,
    VbanDataType, WireCodec,
};
use egui::{Event, Modifiers, PointerButton, Pos2, ViewportId, ViewportInfo, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

type H = Harness<'static, RouterApp>;

fn harness_sized(fake: &Arc<FakeDaemon>, w: f32, h: f32) -> H {
    let f = Arc::clone(fake);
    let link = Link::inline(Session::new(Box::new(move || f.connect()), Duration::ZERO));
    let mut app = RouterApp::with_link(link, None);
    app.clock_override_s = Some(0.0);
    let mut harness = Harness::builder()
        .with_size(vec2(w, h))
        // Frames 16 ms apart, so two clicks in a row count as a double click (egui's limit is 0.3 s).
        .with_step_dt(0.016)
        .build_state(|ctx, app: &mut RouterApp| app.run_frame(ctx), app);
    // The same style as the real window, so sizes and positions are the ones people get.
    crate::theme::apply(&harness.ctx);
    harness.run_steps(3);
    harness
}

/// Expert mode with the slides switched off (Rich, but no spring physics): a column folds, a
/// drawer opens and a delete happens in the frame of the click. For the tests of what happens,
/// not of how it moves.
fn expert_still() -> (Arc<FakeDaemon>, H) {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        s.ui.graphics = Some(GraphicsSettings {
            card_spring_physics: false,
            ..GraphicsSettings::RICH
        });
    });
    let h = harness_sized(&fake, 1200.0, 720.0);
    (fake, h)
}

/// A daemon already in Expert mode with the strips layout.
fn expert() -> (Arc<FakeDaemon>, H) {
    let fake = FakeDaemon::new();
    fake.edit(|s| s.ui.mode = UiMode::Expert);
    let h = harness_sized(&fake, 1200.0, 720.0);
    (fake, h)
}

/// Move the clock and draw a few frames.
fn advance(h: &mut H, to_s: f64) {
    h.state_mut().clock_override_s = Some(to_s);
    h.run_steps(3);
}

fn pointer(h: &mut H, event: Event) {
    h.input_mut().events.push(event);
    h.step();
}

fn press(h: &mut H, pos: Pos2) {
    pointer(h, Event::PointerMoved(pos));
    pointer(
        h,
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        },
    );
}

fn release(h: &mut H, pos: Pos2) {
    pointer(
        h,
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        },
    );
}

fn drag(h: &mut H, from: Pos2, to: Pos2) {
    press(h, from);
    // Several small moves, like a real mouse.
    for k in 1..=6 {
        let t = k as f32 / 6.0;
        pointer(h, Event::PointerMoved(from + (to - from) * t));
    }
    release(h, to);
    h.run_steps(2);
}

/// Let half a second of egui time pass, so the next click is not the second of a double-click.
fn pause(h: &mut H) {
    h.run_steps(32);
}

fn double_click(h: &mut H, pos: Pos2) {
    pause(h);
    for _ in 0..2 {
        press(h, pos);
        release(h, pos);
    }
    h.run_steps(2);
}

/// Type into the box that has the keyboard (a fresh popup selects its whole text) and apply.
fn type_and_enter(h: &mut H, text: &str) {
    h.run_steps(2);
    pointer(h, Event::Text(text.to_owned()));
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
}

fn strip_gains(fake: &FakeDaemon, strip: u8) -> Vec<f32> {
    fake.commands()
        .into_iter()
        .filter_map(|c| match c {
            Command::StripGain { strip: s, gain_db } if s == strip => Some(gain_db),
            _ => None,
        })
        .collect()
}

// SECTION: PLAN §11 S7 acceptance tests
#[test]
fn dragging_a_fader_emits_strip_gain() {
    let (fake, mut h) = expert();
    let fader = h.get_by_label("Fader strip 1").rect();
    // From the 0 dB handle (near the top) down to the middle of the travel: about -24 dB.
    let grab = 22.0;
    let travel = fader.height() - grab;
    let top = Pos2::new(
        fader.center().x,
        fader.bottom() - grab / 2.0 - crate::widgets::db_to_pos(0.0) * travel,
    );
    let mid = Pos2::new(fader.center().x, fader.bottom() - grab / 2.0 - 0.5 * travel);
    drag(&mut h, top, mid);
    let gains = strip_gains(&fake, 0);
    assert!(!gains.is_empty(), "no StripGain was sent");
    let last = *gains.last().unwrap();
    assert!(
        (last - crate::widgets::pos_to_db(0.5)).abs() < 3.0,
        "ended at {last} dB, expected about -24"
    );
    // The daemon applied it, and the fader shows it.
    assert!((fake.snapshot_now().strips[0].config.gain_db - last).abs() < 0.01);
}

#[test]
fn double_clicking_a_fader_goes_back_to_zero_db() {
    let (fake, mut h) = expert();
    fake.edit(|s| s.strips[1].config.gain_db = -30.0);
    advance(&mut h, 1.0);
    h.get_by_label("Fader strip 2").click();
    h.get_by_label("Fader strip 2").click();
    h.run_steps(2);
    // Two quick clicks: egui reports a double click; the last command must be 0 dB.
    let g = strip_gains(&fake, 1);
    assert!(g.contains(&0.0), "{g:?}");
}

#[test]
fn collapsing_a_strip_makes_it_a_pillar_with_whole_words() {
    let (fake, mut h) = expert_still();
    assert_eq!(h.get_by_label("Strip 1 column").rect().width(), STRIP_W);
    h.get_by_label("Collapse strip 1").click();
    h.run_steps(3);
    let pillar = h.get_by_label("Strip 1 column").rect();
    assert_eq!(pillar.width(), PILLAR_W);
    assert_eq!(PILLAR_W, 42.0);
    // "Mute" and "Solo" fit inside it.
    for name in ["Mute strip 1", "Solo strip 1", "Expand strip 1"] {
        let r = h.get_by_label(name).rect();
        assert!(pillar.contains_rect(r), "{name}: {r:?} in {pillar:?}");
    }
    // Other strips are untouched, and the choice was sent to the daemon so every UI agrees.
    assert_eq!(h.get_by_label("Strip 2 column").rect().width(), STRIP_W);
    assert!(fake.snapshot_now().ui.strips[0].collapsed_in_strips);
    // And back.
    h.get_by_label("Expand strip 1").click();
    h.run_steps(3);
    assert_eq!(h.get_by_label("Strip 1 column").rect().width(), STRIP_W);
}

#[test]
fn right_clicking_a_routing_button_opens_the_send_knob() {
    let (fake, mut h) = expert();
    assert!(h.query_by_label("Send gain strip 1 to bus 1").is_none());
    h.get_by_label("Route strip 1 to bus 1").click_secondary();
    h.run_steps(2);
    assert!(
        h.query_by_label("Send gain strip 1 to bus 1").is_some(),
        "the knob did not open"
    );
    assert!(h.query_by_label("Pre-fader strip 1 to bus 1").is_some());
    // Opening the knob must not switch the send on.
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
    // A left click does switch it.
    h.get_by_label("Route strip 1 to bus 1").click();
    h.run_steps(2);
    assert!(
        matches!(fake.commands().as_slice(), [Command::Route { strip: 0, bus: 0, send }] if send.enabled)
    );
}

#[test]
fn dragging_the_send_knob_changes_the_send_gain() {
    let (fake, mut h) = expert();
    h.get_by_label("Route strip 1 to bus 1").click_secondary();
    h.run_steps(2);
    let k = h.get_by_label("Send gain strip 1 to bus 1").rect();
    drag(&mut h, k.center(), k.center() + vec2(0.0, -40.0));
    let sends: Vec<_> = fake
        .commands()
        .into_iter()
        .filter_map(|c| match c {
            Command::Route {
                strip: 0,
                bus: 0,
                send,
            } => Some(send),
            _ => None,
        })
        .collect();
    assert!(sends.last().is_some_and(|s| s.gain_db > 0.0), "{sends:?}");
}
// !SECTION: PLAN §11 S7 acceptance tests

// SECTION: The repaint governor, in the real app
#[test]
fn a_minimized_window_requests_no_repaint_in_rich_and_eco() {
    for gfx in [None, Some(GraphicsSettings::ECO)] {
        let (fake, mut h) = expert();
        fake.edit(|s| s.ui.graphics = gfx);
        fake.make_noise(true);
        advance(&mut h, 2.0);
        // Visible and loud: a timed repaint is requested.
        assert!(matches!(h.state().last_decision.1, Repaint::After(_)));
        // Minimize.
        h.input_mut().viewports.insert(
            ViewportId::ROOT,
            ViewportInfo {
                minimized: Some(true),
                focused: Some(false),
                ..Default::default()
            },
        );
        h.run_steps(2);
        assert_eq!(
            h.state().last_decision,
            (Rate::Paused, Repaint::None),
            "gfx {gfx:?}"
        );
        let delay = h
            .output()
            .viewport_output
            .get(&ViewportId::ROOT)
            .map(|v| v.repaint_delay);
        assert_eq!(
            delay,
            Some(Duration::MAX),
            "egui was asked to repaint while minimized"
        );
    }
}

#[test]
fn silence_longer_than_half_a_second_drops_to_silent_fps() {
    for (gfx, active, silent) in [(None, 60, 15), (Some(GraphicsSettings::ECO), 30, 5)] {
        let (fake, mut h) = expert();
        fake.edit(|s| s.ui.graphics = gfx);
        fake.make_noise(true);
        advance(&mut h, 10.0);
        advance(&mut h, 10.2); // meters refresh: still loud
        let fps = |h: &H| match h.state().last_decision.1 {
            Repaint::After(d) => (1.0 / d.as_secs_f64()).round() as u32,
            Repaint::None => 0,
        };
        assert_eq!(fps(&h), active, "loud, {gfx:?}");
        fake.make_noise(false);
        advance(&mut h, 10.4); // first quiet meters arrive
        assert_eq!(fps(&h), active, "quiet for under 500 ms, {gfx:?}");
        advance(&mut h, 11.0);
        assert_eq!(h.state().last_decision.0, Rate::Silent);
        assert_eq!(fps(&h), silent, "quiet for over 500 ms, {gfx:?}");
    }
}

#[test]
fn an_unfocused_window_runs_at_silent_fps() {
    let (fake, mut h) = expert();
    fake.make_noise(true);
    advance(&mut h, 1.0);
    h.input_mut().viewports.insert(
        ViewportId::ROOT,
        ViewportInfo {
            minimized: None,
            focused: Some(false),
            ..Default::default()
        },
    );
    h.run_steps(2);
    assert_eq!(h.state().last_decision.0, Rate::Silent);
}
// !SECTION: The repaint governor, in the real app

// SECTION: Other screens
#[test]
fn the_matrix_toggles_a_send_double_click_resets_and_right_click_types() {
    let (fake, mut h) = expert();
    h.get_by_label("Matrix").click();
    h.run_steps(3);
    assert_eq!(fake.snapshot_now().ui.layout, LayoutMode::Matrix);
    assert!(
        h.query_by_label("Fader strip 1").is_none(),
        "the strips are gone"
    );
    h.get_by_label("Route strip 2 to bus 3").click();
    h.run_steps(2);
    assert!(fake.snapshot_now().strips[1].config.sends[2].enabled);
    fake.edit(|s| s.strips[1].config.sends[2].gain_db = -9.0);
    advance(&mut h, 5.0);
    // A double-click resets the level and leaves the send on.
    let cell = h.get_by_label("Route strip 2 to bus 3").rect().center();
    double_click(&mut h, cell);
    let s = fake.snapshot_now().strips[1].config.sends[2];
    assert!(s.enabled && s.gain_db == 0.0, "{s:?}");
    // A right-click opens a box for the number; opening it sends nothing.
    pause(&mut h);
    fake.clear_commands();
    secondary_click(&mut h, cell);
    assert!(h.query_by_label("Value of send strip 2 to bus 3").is_some());
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
    type_and_enter(&mut h, "-12.5");
    let s = fake.snapshot_now().strips[1].config.sends[2];
    assert!(s.enabled && s.gain_db == -12.5, "{s:?}");
    assert!(h.query_by_label("Value of send strip 2 to bus 3").is_none());
}

#[test]
fn switching_two_matrix_sends_quickly_resets_neither_level() {
    let (fake, mut h) = expert();
    h.get_by_label("Matrix").click();
    h.run_steps(3);
    fake.edit(|s| s.strips[1].config.sends[2].gain_db = -9.0);
    advance(&mut h, 5.0);
    let a = h.get_by_label("Route strip 2 to bus 2").rect().center();
    let b = h.get_by_label("Route strip 2 to bus 3").rect().center();
    pause(&mut h);
    for at in [a, b] {
        press(&mut h, at);
        release(&mut h, at);
    }
    h.run_steps(2);
    let s = fake.snapshot_now().strips[1].config.sends[2];
    assert!(s.enabled && s.gain_db == -9.0, "{s:?}");
}

#[test]
fn dragging_a_matrix_cell_sets_and_enables_the_send() {
    let (fake, mut h) = expert();
    h.get_by_label("Matrix").click();
    h.run_steps(3);
    let c = h.get_by_label("Route strip 1 to bus 1").rect();
    drag(&mut h, c.center(), c.center() + vec2(0.0, -20.0));
    let s = fake.snapshot_now().strips[0].config.sends[0];
    assert!(s.enabled && s.gain_db > 0.0, "{s:?}");
}

#[test]
fn simple_mode_connects_a_send_to_a_found_machine() {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.peers.push(PeerState {
            addr: SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 6980),
            device_name: "Desktop".into(),
            application: "VoiceMeeter".into(),
            host_name: "DESKTOP".into(),
            is_lan_router: false,
            rtt_ms: None,
            age_ms: 0,
        });
    });
    let mut h = harness_sized(&fake, 1000.0, 600.0);
    assert!(
        h.query_by_label("Fader strip 1").is_none(),
        "Simple mode has no strips"
    );
    h.get_by_label("Connect send").click();
    h.run_steps(3);
    let cmds = fake.commands();
    assert!(
        cmds.iter()
            .any(|c| matches!(c, Command::StripSource { strip: 0, .. })),
        "{cmds:?}"
    );
    assert!(
        cmds.iter().any(|c| matches!(c,
            Command::SetOutgoing { index: 0, stream: Some(s) }
                if s.enabled && s.bus == 0 && s.config.peer_ipv4 == [192, 168, 1, 20])),
        "{cmds:?}"
    );
    assert!(matches!(cmds.last(), Some(Command::Route { send, .. }) if send.enabled));
    // The same strip is visible in Expert mode, labelled by the card.
    advance(&mut h, 3.0);
    h.get_by_label("Disconnect send").click();
    h.run_steps(3);
    assert!(
        h.query_by_label("Connect send").is_some(),
        "back to connectable"
    );
    assert_eq!(fake.snapshot_now().outgoing[0].stream, None);
}

#[test]
fn simple_mode_receives_a_heard_stream_through_the_incoming_table() {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.seen_senders.push(app_core::types::SeenSenderState {
            ip: [192, 168, 1, 20],
            stream_name: "Stream1".into(),
            channels: 2,
            sample_rate: 48_000,
            format: 1,
            packets: 10,
        });
    });
    let mut h = harness_sized(&fake, 1000.0, 900.0);
    h.get_by_label("Connect receive").click();
    h.run_steps(3);
    advance(&mut h, 3.0);
    let snap = fake.snapshot_now();
    let row = snap.incoming[0].stream.expect("a row");
    assert!(row.enabled);
    assert_eq!(row.config.source_ipv4, [192, 168, 1, 20]);
    assert_eq!(snap.strips[usize::from(row.strip)].network_in, Some(0));
    h.get_by_label("Disconnect receive").click();
    h.run_steps(3);
    let snap = fake.snapshot_now();
    assert_eq!(snap.incoming[0].stream, None);
    assert_eq!(snap.strips[usize::from(row.strip)].network_in, None);
}

#[test]
fn without_a_daemon_the_banner_offers_to_start_it() {
    let fake = FakeDaemon::new();
    fake.set_down(true);
    let mut h = harness_sized(&fake, 900.0, 500.0);
    assert!(matches!(h.state().model.conn, Conn::Down(_)));
    assert!(h.query_by_label("Start daemon").is_some());
    assert!(h.query_by_label_contains("is not running").is_some());
    // The daemon comes up: the banner goes away by itself.
    fake.set_down(false);
    advance(&mut h, 2.0);
    advance(&mut h, 4.0);
    assert_eq!(h.state().model.conn, Conn::Up);
    assert!(h.query_by_label("Start daemon").is_none());
}

#[test]
fn a_narrow_window_starts_with_pillars_and_full_width_inspectors() {
    let fake = FakeDaemon::new();
    fake.edit(|s| s.ui.mode = UiMode::Expert);
    let mut h = harness_sized(&fake, 480.0, 700.0);
    assert_eq!(h.get_by_label("Strip 1 column").rect().width(), PILLAR_W);
    h.get_by_label("Expand strip 1").click();
    h.run_steps(3);
    assert_eq!(h.get_by_label("Strip 1 column").rect().width(), STRIP_W);
    h.get_by_label("Open inspector strip 1").click();
    h.run_steps(3);
    let page = h.get_by_label("Inspector strip 1").rect();
    assert!(
        page.width() >= 440.0,
        "the inspector should span the window, got {}",
        page.width()
    );
    assert!(
        h.query_by_label("Fader strip 1").is_none(),
        "strips are hidden behind it"
    );
    h.get_by_label("Close inspector").click();
    h.run_steps(3);
    assert!(h.query_by_label("Fader strip 1").is_some());
}

#[test]
fn the_inspector_edits_the_compressor_and_sends_one_dsp_command() {
    let (fake, mut h) = expert_still();
    h.get_by_label("Open inspector strip 1").click();
    h.run_steps(3);
    assert!(h.query_by_label("Inspector strip 1").is_some());
    h.get_by_label("Compressor").click();
    h.run_steps(2);
    let dsp: Vec<_> = fake
        .commands()
        .into_iter()
        .filter_map(|c| match c {
            Command::StripDsp { strip: 0, dsp } => Some(dsp),
            _ => None,
        })
        .collect();
    assert_eq!(dsp.len(), 1, "{dsp:?}");
    assert!(dsp[0].comp.enabled);
}

/// What a text box shows.
fn box_text(h: &H, label: &str) -> String {
    h.get_by_label(label)
        .accesskit_node()
        .value()
        .unwrap_or_default()
}

/// Click into a box, select everything and type over it. Nothing is applied yet.
fn retype(h: &mut H, label: &str, text: &str) {
    pause(h);
    h.get_by_label(label).click();
    h.run_steps(2);
    h.key_press_modifiers(Modifiers::COMMAND, egui::Key::A);
    h.run_steps(2);
    pointer(h, Event::Text(text.to_owned()));
    h.run_steps(2);
}

/// Click into a box and type, without selecting anything first.
fn click_and_type(h: &mut H, label: &str, text: &str) {
    pause(h);
    h.get_by_label(label).click();
    h.run_steps(2);
    pointer(h, Event::Text(text.to_owned()));
    h.run_steps(2);
}

#[test]
fn clicking_into_a_filled_box_replaces_its_text() {
    let (_fake, mut h) = expert();
    h.get_by_label("Open inspector strip 1").click();
    h.run_steps(3);
    click_and_type(&mut h, "Strip name 1", "Booth");
    assert_eq!(box_text(&h, "Strip name 1"), "Booth");
}

#[test]
fn a_second_box_of_a_popup_is_replaced_too() {
    let (fake, mut h) = expert();
    let pad = h.get_by_label("Pan strip 1").rect().center();
    secondary_click(&mut h, pad);
    click_and_type(&mut h, "Distance of Pan strip 1", "30");
    press_key(&mut h, egui::Key::Enter);
    let depth = fake.commands().into_iter().rev().find_map(|c| match c {
        Command::StripDepth { strip: 0, depth } => Some(depth),
        _ => None,
    });
    assert_eq!(depth, Some(0.3));
}

// SECTION: IntelliPan
fn last_fx(fake: &FakeDaemon) -> Option<audio_types::Intellipan> {
    fake.commands().into_iter().rev().find_map(|c| match c {
        Command::StripFx { strip: 0, fx } => Some(fx),
        _ => None,
    })
}

fn show_panel(fake: &FakeDaemon, h: &mut H, panel: app_core::ui_state::PadPanel) {
    fake.edit(|s| s.ui.strips[0].panel = panel);
    // ? A new snapshot is picked up when the clock has moved on.
    advance(h, 1.0);
}

#[test]
fn the_pad_tab_goes_through_position_voice_and_modulation() {
    use app_core::ui_state::PadPanel;
    let (fake, mut h) = expert();
    assert!(h.query_by_label("Pan strip 1").is_some());
    for (want, pad, gone) in [
        (PadPanel::Voice, "Voice strip 1", "Pan strip 1"),
        (PadPanel::Modulation, "Modulation strip 1", "Voice strip 1"),
        (PadPanel::Position, "Pan strip 1", "Modulation strip 1"),
    ] {
        pause(&mut h);
        h.get_by_label("Panel of strip 1").click();
        h.run_steps(4);
        assert_eq!(fake.snapshot_now().ui.strips[0].panel, want);
        assert!(h.query_by_label(pad).is_some(), "no {pad}");
        assert!(h.query_by_label(gone).is_none(), "{gone} is still there");
    }
    // Only a view: no audio command came out of it.
    assert!(
        fake.commands().iter().all(|c| matches!(c, Command::Ui(_))),
        "{:?}",
        fake.commands()
    );
    // Another strip keeps its own panel.
    assert_eq!(fake.snapshot_now().ui.strips[1].panel, PadPanel::Position);
}

#[test]
fn the_voice_pad_sets_brightness_across_and_echo_up_and_double_click_clears_both() {
    let (fake, mut h) = expert();
    show_panel(&fake, &mut h, app_core::ui_state::PadPanel::Voice);
    let c = h.get_by_label("Voice strip 1").rect().center();
    pause(&mut h);
    drag(&mut h, c, c + vec2(40.0, -45.0));
    let fx = last_fx(&fake).expect("a StripFx command");
    assert!(fx.bright > 0.3 && fx.echo > 0.3, "{fx:?}");
    assert_eq!(
        (fx.mod_rate, fx.mod_depth),
        (0.5, 0.0),
        "the other pad is untouched"
    );
    assert!(
        fake.commands()
            .iter()
            .all(|c| !matches!(c, Command::StripPan { .. } | Command::StripDepth { .. })),
        "the position was moved too"
    );

    // Left is "Lo".
    let c = h.get_by_label("Voice strip 1").rect().center();
    pause(&mut h);
    drag(&mut h, c, c + vec2(-60.0, 0.0));
    assert!(last_fx(&fake).unwrap().bright < 0.0);

    let c = h.get_by_label("Voice strip 1").rect().center();
    double_click(&mut h, c);
    let fx = last_fx(&fake).unwrap();
    assert_eq!((fx.bright, fx.echo), (0.0, 0.0));
}

#[test]
fn the_modulation_pad_sets_across_and_up_and_keeps_the_voice_values() {
    use app_core::ui_state::PadPanel;
    let (fake, mut h) = expert();
    fake.edit(|s| {
        s.strips[0].config.fx.bright = -0.4;
        s.strips[0].config.fx.echo = 0.2;
    });
    show_panel(&fake, &mut h, PadPanel::Modulation);
    let c = h.get_by_label("Modulation strip 1").rect().center();
    pause(&mut h);
    drag(&mut h, c, c + vec2(-30.0, -40.0));
    let fx = last_fx(&fake).expect("a StripFx command");
    assert!(fx.mod_rate < 0.4 && fx.mod_depth > 0.3, "{fx:?}");
    assert_eq!(
        (fx.bright, fx.echo),
        (-0.4, 0.2),
        "the voice values must survive"
    );

    // Double-click: no modulation, and the speed back in the middle (the dot rests at the bottom
    // middle, like VoiceMeeter's).
    let c = h.get_by_label("Modulation strip 1").rect().center();
    double_click(&mut h, c);
    let fx = last_fx(&fake).unwrap();
    assert_eq!((fx.mod_rate, fx.mod_depth), (0.5, 0.0));
    assert_eq!((fx.bright, fx.echo), (-0.4, 0.2));
}

#[test]
fn a_fx_pad_takes_typed_percentages() {
    let (fake, mut h) = expert();
    show_panel(&fake, &mut h, app_core::ui_state::PadPanel::Voice);
    let pad = h.get_by_label("Voice strip 1").rect().center();
    secondary_click(&mut h, pad);
    click_and_type(&mut h, "Echo of Voice strip 1", "50");
    press_key(&mut h, egui::Key::Enter);
    assert_eq!(last_fx(&fake).map(|f| f.echo), Some(0.5));
    // The first box of a fresh popup already has the keyboard.
    pause(&mut h);
    secondary_click(&mut h, pad);
    type_and_enter(&mut h, "-80");
    let fx = last_fx(&fake).unwrap();
    assert!((fx.bright + 0.8).abs() < 1e-6 && fx.echo == 0.5, "{fx:?}");
}

#[test]
fn the_modulation_pad_takes_typed_percentages() {
    let (fake, mut h) = expert();
    fake.edit(|s| {
        s.strips[0].config.fx.bright = -0.8;
        s.strips[0].config.fx.echo = 0.5;
    });
    show_panel(&fake, &mut h, app_core::ui_state::PadPanel::Modulation);
    let pad = h.get_by_label("Modulation strip 1").rect().center();
    pause(&mut h);
    secondary_click(&mut h, pad);
    click_and_type(&mut h, "Up of Modulation strip 1", "70");
    press_key(&mut h, egui::Key::Enter);
    let fx = last_fx(&fake).unwrap();
    assert!(
        (fx.mod_depth - 0.7).abs() < 1e-6 && fx.mod_rate == 0.5,
        "{fx:?}"
    );
    assert!(
        (fx.bright + 0.8).abs() < 1e-6 && fx.echo == 0.5,
        "the voice values must survive"
    );
}

#[test]
fn the_bass_box_tunes_the_right_half_and_moving_the_dot_resets_it() {
    let (fake, mut h) = expert();
    fake.edit(|s| {
        s.strips[0].config.fx.mod_rate = 0.9;
        s.strips[0].config.fx.mod_depth = 0.8;
    });
    show_panel(&fake, &mut h, app_core::ui_state::PadPanel::Modulation);
    let pad = h.get_by_label("Modulation strip 1").rect().center();
    pause(&mut h);
    secondary_click(&mut h, pad);
    click_and_type(&mut h, "Bass of Modulation strip 1", "300");
    press_key(&mut h, egui::Key::Enter);
    let fx = last_fx(&fake).unwrap();
    assert_eq!(fx.mod_bass, 3.0, "{fx:?}");
    assert_eq!((fx.mod_rate, fx.mod_depth), (0.9, 0.8), "the dot stays");
    pause(&mut h);
    secondary_click(&mut h, pad);
    click_and_type(&mut h, "Bass up to of Modulation strip 1", "250");
    press_key(&mut h, egui::Key::Enter);
    let fx = last_fx(&fake).unwrap();
    assert_eq!((fx.mod_bass, fx.mod_bass_hz), (3.0, 250.0), "{fx:?}");

    // Dragging the dot puts the bass back, both the amount and where it ends.
    pause(&mut h);
    drag(&mut h, pad, pad + vec2(-10.0, 12.0));
    let fx = last_fx(&fake).unwrap();
    assert_eq!((fx.mod_bass, fx.mod_bass_hz), (1.0, 1000.0), "{fx:?}");
    assert!(fx.mod_rate != 0.9, "{fx:?}");

    // So does typing a new position.
    pause(&mut h);
    secondary_click(&mut h, pad);
    click_and_type(&mut h, "Bass of Modulation strip 1", "50");
    press_key(&mut h, egui::Key::Enter);
    assert_eq!(last_fx(&fake).unwrap().mod_bass, 0.5);
    pause(&mut h);
    secondary_click(&mut h, pad);
    click_and_type(&mut h, "Up of Modulation strip 1", "20");
    press_key(&mut h, egui::Key::Enter);
    assert_eq!(last_fx(&fake).unwrap().mod_bass, 1.0);
}
// !SECTION: IntelliPan

#[test]
fn a_level_typed_from_a_routing_button_switches_the_send_on() {
    let (fake, mut h) = expert();
    let button = h.get_by_label("Route strip 1 to bus 2").rect().center();
    secondary_click(&mut h, button);
    type_and_enter(&mut h, "-6");
    let send = fake.commands().into_iter().rev().find_map(|c| match c {
        Command::Route {
            strip: 0,
            bus: 1,
            send,
        } => Some(send),
        _ => None,
    });
    assert_eq!(send.map(|s| (s.enabled, s.gain_db)), Some((true, -6.0)));
}

#[test]
fn picking_a_cut_in_a_tone_knob_popup_switches_the_band_on() {
    let (fake, mut h) = expert();
    let knob = h.get_by_label("Bass strip 1").rect().center();
    secondary_click(&mut h, knob);
    h.get_by_label("Bass shape Low cut strip 1").click();
    h.run_steps(3);
    let band = fake.commands().into_iter().rev().find_map(|c| match c {
        Command::StripDsp { strip: 0, dsp } => Some((dsp.tone[0], dsp.eq[0])),
        _ => None,
    });
    assert_eq!(
        band.map(|(t, _)| (t.enabled, t.kind)),
        Some((true, audio_types::EqKind::LowCut))
    );
    // The knob owns its own bands: the 12-band equaliser is left alone.
    assert_eq!(band.map(|(_, e)| e.enabled), Some(false));
}

fn press_key(h: &mut H, key: egui::Key) {
    h.key_press(key);
    h.run_steps(3);
}

#[test]
fn the_inspector_name_box_follows_outside_changes_and_keeps_typing_through_refreshes() {
    let (fake, mut h) = expert();
    let names = |fake: &FakeDaemon| -> Vec<String> {
        fake.commands()
            .into_iter()
            .filter_map(|c| match c {
                Command::StripLabel { strip: 0, label } => Some(label),
                _ => None,
            })
            .collect()
    };
    h.get_by_label("Open inspector strip 1").click();
    h.run_steps(3);
    // Renamed elsewhere (Simple tab, a profile): the box follows.
    fake.edit(|s| s.strips[0].config.label = FixedStr::from_str_trunc("Desk"));
    advance(&mut h, 5.0);
    assert_eq!(box_text(&h, "Strip name 1"), "Desk");

    retype(&mut h, "Strip name 1", "Booth");
    fake.edit(|s| {
        s.strips[0].config.label = FixedStr::from_str_trunc("Other");
        s.strips[0].config.channels = 1;
    });
    advance(&mut h, 10.0);
    assert_eq!(
        box_text(&h, "Strip name 1"),
        "Booth",
        "typing is left alone"
    );
    assert!(names(&fake).is_empty(), "nothing is sent while typing");
    press_key(&mut h, egui::Key::Enter);
    assert_eq!(names(&fake), ["Booth"]);

    // Leaving the box applies too.
    retype(&mut h, "Strip name 1", "Stage");
    h.get_by_label("Compressor").click();
    h.run_steps(3);
    assert_eq!(names(&fake), ["Booth", "Stage"]);

    // Escape drops what was typed.
    retype(&mut h, "Strip name 1", "Nope");
    press_key(&mut h, egui::Key::Escape);
    assert_eq!(names(&fake).len(), 2);
    assert_eq!(box_text(&h, "Strip name 1"), "Stage");
}

// SECTION: Folded columns, wheel, drawers, device boxes
#[test]
fn the_wheel_moves_a_fader_three_db_a_notch() {
    let (fake, mut h) = expert();
    let start = fake.snapshot_now().strips[0].config.gain_db;
    let c = h.get_by_label("Fader strip 1").rect().center();
    pointer(&mut h, Event::PointerMoved(c));
    fake.clear_commands();
    for (notches, up) in [(1.0_f32, true), (2.0, false)] {
        pointer(
            &mut h,
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, if up { notches } else { -notches }),
                modifiers: Modifiers::NONE,
            },
        );
        h.run_steps(2);
    }
    let got = strip_gains(&fake, 0);
    assert_eq!(
        got,
        vec![start + 3.0, start - 3.0],
        "up one notch, down two"
    );
}

#[test]
fn a_touch_pad_scrolls_a_fader_in_the_same_steps() {
    let (fake, mut h) = expert();
    let start = fake.snapshot_now().strips[0].config.gain_db;
    let c = h.get_by_label("Fader strip 1").rect().center();
    pointer(&mut h, Event::PointerMoved(c));
    fake.clear_commands();
    // Ten small scrolls of 12 points are 120 points: three whole notches (40 points each).
    for _ in 0..10 {
        pointer(
            &mut h,
            Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta: vec2(0.0, 12.0),
                modifiers: Modifiers::NONE,
            },
        );
    }
    h.run_steps(2);
    let last = strip_gains(&fake, 0).last().copied();
    assert_eq!(last, Some(start + 9.0), "{:?}", strip_gains(&fake, 0));
}

#[test]
fn folded_columns_keep_the_same_places_with_or_without_a_network_tag() {
    let (fake, mut h) = expert_still();
    fake.edit(|s| {
        s.incoming[0].stream = Some(desk_row(0));
        s.strips[0].network_in = Some(0);
    });
    advance(&mut h, 1.0);
    h.get_by_label("Collapse strip 1").click();
    h.run_steps(3);
    h.get_by_label("Collapse strip 2").click();
    h.run_steps(3);
    // Strip 1 is fed by the network and has the tag; strip 2 does not.
    assert!(h.query_by_label("Open network view for strip 1").is_some());
    assert!(h.query_by_label("Open network view for strip 2").is_none());
    for what in ["Level", "Mono", "Solo", "Mute"] {
        let a = h.get_by_label(&format!("{what} strip 1")).rect().top();
        let b = h.get_by_label(&format!("{what} strip 2")).rect().top();
        assert_eq!(a, b, "{what} sits lower in the folded column with a tag");
    }
    // The order is the open column's: Mono, Solo, Mute from the top, the tag above them.
    let top = |h: &H, name: &str| h.get_by_label(name).rect().top();
    assert!(top(&h, "Open network view for strip 1") < top(&h, "Mono strip 1"));
    assert!(top(&h, "Mono strip 1") < top(&h, "Solo strip 1"));
    assert!(top(&h, "Solo strip 1") < top(&h, "Mute strip 1"));
    assert!(top(&h, "Mute strip 1") < top(&h, "Level strip 1"));
    // A folded Mono button works.
    fake.clear_commands();
    h.get_by_label("Mono strip 2").click();
    h.run_steps(2);
    assert!(
        fake.commands()
            .iter()
            .any(|c| matches!(c, Command::StripMode { strip: 1, .. })),
        "{:?}",
        fake.commands()
    );
    // The device box is at the top of the column, above Mono.
    let combos: Vec<_> = h
        .query_all_by_role(egui::accesskit::Role::ComboBox)
        .map(|n| n.rect())
        .filter(|r| r.center().x < 60.0)
        .collect();
    assert_eq!(combos.len(), 1, "one device box in strip 1's pillar");
    assert!(combos[0].bottom() <= top(&h, "Mono strip 1"));
}

#[test]
fn a_tall_console_window_shows_a_routing_overview_that_switches_sends() {
    let fake = FakeDaemon::new();
    fake.edit(|s| s.ui.mode = UiMode::Expert);
    let mut h = harness_sized(&fake, 1200.0, 1000.0);
    h.run_steps(3);
    let cell = h.get_by_label("Overview strip 1 to bus 1");
    // Under the columns, not on top of them.
    assert!(cell.rect().top() > h.get_by_label("Fader strip 1").rect().bottom());
    fake.clear_commands();
    cell.click();
    h.run_steps(2);
    assert_eq!(
        routes(&fake).len(),
        1,
        "one click, one Route command: {:?}",
        fake.commands()
    );
    // A short window has no room for it, and so no overview.
    let mut h = harness_sized(&fake, 1200.0, 640.0);
    h.run_steps(3);
    assert!(h.query_by_label("Overview strip 1 to bus 1").is_none());
}

/// The widths a named widget has over the next `frames` frames.
fn widths_over(h: &mut H, label: &str, frames: usize) -> Vec<f32> {
    (0..frames)
        .map(|_| {
            h.run_steps(1);
            h.query_by_label(label).map_or(0.0, |w| w.rect().width())
        })
        .collect()
}

/// A slide: starts near `from`, ends at `to`, and shows at least `between` frames in between.
fn assert_slides(w: &[f32], from: f32, to: f32, between: usize, what: &str) {
    let (lo, hi) = (from.min(to) + 3.0, from.max(to) - 3.0);
    let mid = w.iter().filter(|&&x| x > lo && x < hi).count();
    assert!(
        mid >= between,
        "{what}: only {mid} frames in between: {w:?}"
    );
    assert!(
        (w.last().copied().unwrap_or(-1.0) - to).abs() < 1.0,
        "{what}: ends at {:?}, not {to}: {w:?}",
        w.last()
    );
}

#[test]
fn the_inspector_drawer_slides_open_and_shut() {
    let (_fake, mut h) = expert();
    h.run_steps(3);
    h.get_by_label("Open inspector strip 1").click();
    let open = widths_over(&mut h, "Inspector strip 1", 60);
    assert_slides(&open, 0.0, crate::inspector::DRAWER_W, 4, "opening");
    h.get_by_label("Close inspector").click();
    let shut = widths_over(&mut h, "Inspector strip 1", 60);
    assert_slides(&shut, crate::inspector::DRAWER_W, 0.0, 4, "closing");
}

#[test]
fn a_column_slides_to_a_pillar_and_back() {
    let (_fake, mut h) = expert();
    h.run_steps(3);
    h.get_by_label("Collapse strip 1").click();
    let fold = widths_over(&mut h, "Strip 1 column", 60);
    assert_slides(&fold, STRIP_W, PILLAR_W, 4, "folding");
    h.get_by_label("Expand strip 1").click();
    let unfold = widths_over(&mut h, "Strip 1 column", 60);
    assert_slides(&unfold, PILLAR_W, STRIP_W, 4, "unfolding");
}

#[test]
fn deleting_a_column_slides_it_shut_and_then_deletes_it() {
    for (kind, open, delete, column) in [
        (
            "strip",
            "Open inspector strip 3",
            "Delete strip 3",
            "Strip 3 column",
        ),
        (
            "bus",
            "Open inspector bus 3",
            "Delete bus 3",
            "Bus 3 column",
        ),
    ] {
        let (fake, mut h) = expert();
        h.get_by_label(open).click();
        h.run_steps(60);
        h.get_by_label(delete).click();
        let w = widths_over(&mut h, column, 80);
        assert_slides(&w, STRIP_W, 0.0, 4, kind);
        // ? The column only ever gets narrower. It used to show at full width for one frame when
        // ? the slide ended, until the hide came back from the daemon.
        for pair in w.windows(2) {
            assert!(pair[1] <= pair[0] + 0.5, "{kind}: grew again: {w:?}");
        }
        assert_eq!(resets(&fake).len(), 1, "{kind}: one reset, sent at once");
    }
}

#[test]
fn a_column_that_is_shown_again_slides_open() {
    for (kind, delete, add, column) in [
        (
            "strip",
            "Delete strip 3",
            "Show another strip",
            "Strip 3 column",
        ),
        ("bus", "Delete bus 3", "Show another bus", "Bus 3 column"),
    ] {
        let (_fake, mut h) = expert();
        h.get_by_label(&format!("Open inspector {kind} 3")).click();
        h.run_steps(60);
        h.get_by_label(delete).click();
        h.run_steps(80);
        assert!(h.query_by_label(column).is_none(), "{kind}: still there");
        h.get_by_label(add).click();
        let w = widths_over(&mut h, column, 80);
        assert_slides(&w, 0.0, STRIP_W, 3, kind);
        for pair in w.windows(2) {
            assert!(pair[1] >= pair[0] - 0.5, "{kind}: shrank again: {w:?}");
        }
    }
}

#[test]
fn a_scroll_bar_appearing_moves_nothing() {
    // ? Bars float over the content. A bar that took room moved everything right-aligned or
    // ? sized by a share of the width, by fractions of a pixel, when it appeared.
    for ppp in [1.0_f32, 1.25, 1.5] {
        let tall = device_vertices(&network_at(1400.0, ppp));
        let short = device_vertices(&network_at(380.0, ppp));
        let mut moved = 0;
        let mut total = 0;
        for (a, b) in tall.iter().zip(&short) {
            if a.len() != b.len() {
                continue;
            }
            for (p, q) in a.iter().zip(b) {
                total += 1;
                if (q.x - p.x).abs() > 1e-3 {
                    moved += 1;
                }
            }
        }
        assert!(total > 1000, "ppp {ppp}: compared only {total} vertices");
        assert_eq!(moved, 0, "ppp {ppp}: {moved} of {total} vertices moved");
    }
}

#[test]
fn the_eco_profile_does_not_slide() {
    let (_fake, mut h) = expert_still();
    h.run_steps(3);
    h.get_by_label("Collapse strip 1").click();
    h.run_steps(2);
    assert_eq!(h.get_by_label("Strip 1 column").rect().width(), PILLAR_W);
}

#[test]
fn the_matrix_has_a_device_box_for_every_input_and_output() {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        s.ui.layout = LayoutMode::Matrix;
    });
    let mut h = harness_sized(&fake, 1200.0, 720.0);
    h.run_steps(3);
    let boxes: Vec<_> = h
        .query_all_by_role(egui::accesskit::Role::ComboBox)
        .map(|n| n.rect())
        .collect();
    let cell = h.get_by_label("Route strip 1 to bus 1").rect();
    let inputs = boxes.iter().filter(|r| r.right() <= cell.left()).count();
    let outputs = boxes.iter().filter(|r| r.bottom() <= cell.top()).count();
    let (strips, buses) = (fake.snapshot_now().ui.strips.len(), 3);
    assert!(
        inputs >= 4,
        "a box left of each shown strip, got {inputs} of {strips}"
    );
    assert!(outputs >= buses, "a box above each bus, got {outputs}");
}

#[test]
fn opening_a_strips_inspector_scrolls_it_into_view() {
    let (_fake, mut h) = {
        let fake = FakeDaemon::new();
        fake.edit(|s| s.ui.mode = UiMode::Expert);
        let h = harness_sized(&fake, 640.0, 720.0);
        (fake, h)
    };
    let screen = h.ctx.screen_rect();
    h.get_by_label("Open inspector strip 3").click();
    h.run_steps(8);
    let drawer = h.get_by_label("Inspector strip 3").rect();
    assert!(
        drawer.right() <= screen.right() + 1.0 && drawer.left() >= screen.left(),
        "the inspector is cut off: {drawer:?} in {screen:?}"
    );
}

#[test]
fn a_card_that_opens_pushes_the_next_one_down_smoothly() {
    for (arrow, first, second, label) in [
        (
            "Expand card strip 1",
            "Output socket strip 1",
            "Output socket strip 2",
            "strip",
        ),
        (
            "Expand card bus 1",
            "Input socket bus 1",
            "Input socket bus 2",
            "bus",
        ),
    ] {
        let (_fake, mut h) = patchbay();
        h.run_steps(3);
        let gap = |h: &H| {
            h.get_by_label(second).rect().center().y - h.get_by_label(first).rect().center().y
        };
        let before = gap(&h);
        h.get_by_label(arrow).click();
        let mut seen = Vec::new();
        for _ in 0..120 {
            h.step();
            seen.push(gap(&h));
        }
        let after = *seen.last().unwrap();
        assert!(after > before + 60.0, "{label}: {before} -> {after}");
        // Never closer than before (the next card is not run over), and it gets there by
        // growing over several frames, not in one jump.
        assert!(
            seen.iter().all(|&g| g >= before - 0.5),
            "{label}: the next card overlapped the open one: {seen:?}"
        );
        let distinct = seen
            .iter()
            .filter(|&&g| g > before + 2.0 && g < after - 2.0)
            .count();
        assert!(
            distinct >= 4,
            "{label}: it jumped, {distinct} in-between frames"
        );
    }
}

// !SECTION: Folded columns, wheel, drawers, device boxes

/// A symbol egui's built-in fonts lack is drawn as an empty box, which no widget test notices.
#[test]
fn every_symbol_in_the_ui_code_has_a_glyph() {
    let ctx = egui::Context::default();
    // Fonts are only loaded once a frame has run.
    let _ = ctx.run(Default::default(), |_| {});
    let sources = [
        include_str!("app.rs"),
        include_str!("controls.rs"),
        include_str!("eq_graph.rs"),
        include_str!("eq_view.rs"),
        include_str!("fx.rs"),
        include_str!("inspector.rs"),
        include_str!("matrix.rs"),
        include_str!("network.rs"),
        include_str!("patchbay.rs"),
        include_str!("simple.rs"),
        include_str!("strips.rs"),
        include_str!("theme.rs"),
        include_str!("toolbar.rs"),
        include_str!("view.rs"),
        include_str!("widgets.rs"),
    ];
    let font = egui::FontId::proportional(14.0);
    let missing: std::collections::BTreeSet<char> = sources
        .iter()
        .flat_map(|s| s.lines())
        // Comments are not drawn.
        .flat_map(|l| l.split("//").next().unwrap_or("").chars())
        .filter(|&c| !c.is_ascii() && !ctx.fonts(|f| f.has_glyph(&font, c)))
        .collect();
    assert!(missing.is_empty(), "no glyph for {missing:?}");
}

#[test]
fn a_refused_command_shows_in_the_status_line() {
    let (fake, mut h) = expert();
    fake.refuse_commands("no such strip");
    h.get_by_label("Mute strip 1").click();
    h.run_steps(4);
    assert!(h.query_by_label_contains("no such strip").is_some());
    // The optimistic mute was taken back.
    advance(&mut h, 5.0);
    assert!(
        !h.state().model.snapshot.as_ref().unwrap().strips[0]
            .config
            .mute
    );
}

#[test]
fn the_toolbar_record_button_waits_for_a_bus_with_an_output() {
    let (fake, mut h) = expert();
    assert!(
        h.get_by_label("Record").accesskit_node().is_disabled(),
        "no bus has an output yet"
    );
    fake.edit(|s| {
        s.buses[0].config.sink = SinkEndpoint::HardwareOutput {
            device_id: FixedStr::from_str_trunc("mock-out-1"),
        };
    });
    advance(&mut h, 1.0);
    let rec = h.get_by_label("Record");
    assert!(!rec.accesskit_node().is_disabled());
    fake.clear_commands();
    rec.click();
    h.run_steps(3);
    assert!(
        fake.commands().contains(&Command::BusRecord {
            bus: 0,
            enabled: true
        }),
        "{:?}",
        fake.commands()
    );
}

#[test]
fn a_running_recording_shows_its_length_and_the_stop_button_stops_it() {
    let (fake, mut h) = expert();
    fake.edit(|s| {
        s.buses[0].config.record = true;
        s.buses[0].recording = Some(app_core::types::RecordingState {
            path: "/tmp/take.wav".into(),
            format: app_core::types::RecordFormat::Wav24,
            frames: 48_000 * 75,
            seconds: 75.0,
            error: None,
        });
    });
    advance(&mut h, 1.0);
    let stop = h.get_by_label_contains("Stop recording 1:15");
    fake.clear_commands();
    stop.click();
    h.run_steps(3);
    assert!(
        fake.commands().contains(&Command::BusRecord {
            bus: 0,
            enabled: false
        }),
        "{:?}",
        fake.commands()
    );
}

#[test]
fn a_bus_has_its_own_record_button_and_shows_why_a_take_failed() {
    let (fake, mut h) = expert();
    h.get_by_label("Record bus 1").click();
    h.run_steps(3);
    assert!(fake.commands().contains(&Command::BusRecord {
        bus: 0,
        enabled: true
    }));
    fake.edit(|s| s.buses[1].record_error = Some("disk full".into()));
    advance(&mut h, 2.0);
    assert!(h.query_by_label_contains("disk full").is_some());
}

#[test]
fn clock_text_is_minutes_and_seconds() {
    use crate::toolbar::clock;
    assert_eq!(clock(0.0), "0:00");
    assert_eq!(clock(75.9), "1:15");
    assert_eq!(clock(3_725.0), "1:02:05");
    assert_eq!(clock(-3.0), "0:00");
}
// !SECTION: Other screens

// SECTION: Patchbay Cards
/// Expert mode, Patchbay layout, a wide window.
fn patchbay() -> (Arc<FakeDaemon>, H) {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        s.ui.layout = LayoutMode::PatchbayCards;
    });
    let h = harness_sized(&fake, 1200.0, 720.0);
    (fake, h)
}

fn secondary_click(h: &mut H, pos: Pos2) {
    pointer(h, Event::PointerMoved(pos));
    for pressed in [true, false] {
        pointer(
            h,
            Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        );
    }
    h.run_steps(2);
}

fn routes(fake: &FakeDaemon) -> Vec<(u8, u8, bool)> {
    fake.commands()
        .into_iter()
        .filter_map(|c| match c {
            Command::Route { strip, bus, send } => Some((strip, bus, send.enabled)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_patchbay_toggle_is_live_and_draws_cards_with_sockets() {
    let (fake, mut h) = expert();
    h.get_by_label("Patchbay").click();
    h.run_steps(3);
    assert_eq!(fake.snapshot_now().ui.layout, LayoutMode::PatchbayCards);
    for name in [
        "Output socket strip 1",
        "Output socket strip 4",
        "Input socket bus 1",
        "Input socket bus 3",
        "Fader strip 1",
        "Mute bus 1",
    ] {
        assert!(h.query_by_label(name).is_some(), "missing {name}");
    }
    // Sources on the left, buses on the right.
    let src = h.get_by_label("Output socket strip 1").rect().center();
    let bus = h.get_by_label("Input socket bus 1").rect().center();
    assert!(src.x < bus.x - 100.0, "{src:?} {bus:?}");
}

#[test]
fn a_card_has_mute_solo_and_a_fader_like_a_strip() {
    let (fake, mut h) = patchbay();
    h.get_by_label("Mute strip 2").click();
    h.get_by_label("Solo strip 2").click();
    h.get_by_label("Mute bus 2").click();
    h.run_steps(2);
    let cmds = fake.commands();
    assert!(
        cmds.contains(&Command::StripMute {
            strip: 1,
            mute: true
        }),
        "{cmds:?}"
    );
    assert!(
        cmds.contains(&Command::StripSolo {
            strip: 1,
            solo: true
        }),
        "{cmds:?}"
    );
    assert!(
        cmds.contains(&Command::BusMute { bus: 1, mute: true }),
        "{cmds:?}"
    );

    // A key press on the focused fader moves it.
    h.get_by_label("Fader strip 1").focus();
    h.key_press(egui::Key::ArrowLeft);
    h.run_steps(2);
    assert!(!strip_gains(&fake, 0).is_empty(), "{:?}", fake.commands());
}

#[test]
fn dragging_from_a_bus_socket_to_a_source_socket_does_the_same() {
    let (fake, mut h) = patchbay();
    let from = h.get_by_label("Input socket bus 3").rect().center();
    let to = h.get_by_label("Output socket strip 2").rect().center();
    drag(&mut h, from, to);
    assert_eq!(routes(&fake), vec![(1, 2, true)], "{:?}", fake.commands());
    assert!(fake.snapshot_now().strips[1].config.sends[2].enabled);
    // Again from the bus removes it, as it does from the source.
    pause(&mut h);
    fake.clear_commands();
    drag(&mut h, from, to);
    assert_eq!(routes(&fake), vec![(1, 2, false)], "{:?}", fake.commands());
    // Dropping on empty space does nothing.
    pause(&mut h);
    fake.clear_commands();
    drag(&mut h, from, from + vec2(-5.0, 300.0));
    assert!(routes(&fake).is_empty());
}

#[test]
fn dragging_from_a_source_socket_to_a_bus_socket_makes_the_send() {
    let (fake, mut h) = patchbay();
    let from = h.get_by_label("Output socket strip 2").rect().center();
    let to = h.get_by_label("Input socket bus 3").rect().center();
    drag(&mut h, from, to);
    assert_eq!(routes(&fake), vec![(1, 2, true)], "{:?}", fake.commands());
    assert!(fake.snapshot_now().strips[1].config.sends[2].enabled);

    // Dropping on empty space does nothing.
    fake.clear_commands();
    drag(&mut h, from, from + vec2(60.0, 200.0));
    assert!(routes(&fake).is_empty());
    assert!(!h.state().view.patch.busy(), "the gesture ended");
}

#[test]
fn a_dropped_wire_keeps_the_sends_gain_and_dragging_it_again_removes_it() {
    let (fake, mut h) = patchbay();
    fake.edit(|s| {
        s.strips[0].config.sends[1].enabled = false;
        s.strips[0].config.sends[1].gain_db = -8.0;
    });
    advance(&mut h, 1.0);
    let from = h.get_by_label("Output socket strip 1").rect().center();
    let to = h.get_by_label("Input socket bus 2").rect().center();
    drag(&mut h, from, to);
    let s = fake.snapshot_now().strips[0].config.sends[1];
    assert!(s.enabled && s.gain_db == -8.0, "{s:?}");
    // Dragging onto a bus it already feeds removes the connection and keeps the level.
    pause(&mut h);
    fake.clear_commands();
    drag(&mut h, from, to);
    assert_eq!(routes(&fake), vec![(0, 1, false)], "{:?}", fake.commands());
    let s = fake.snapshot_now().strips[0].config.sends[1];
    assert!(!s.enabled && s.gain_db == -8.0, "{s:?}");
}

#[test]
fn shift_or_ctrl_click_on_a_wire_removes_it() {
    for modifiers in [Modifiers::SHIFT, Modifiers::CTRL, Modifiers::COMMAND] {
        let (fake, mut h) = patchbay();
        fake.edit(|s| s.strips[0].config.sends[0].enabled = true);
        advance(&mut h, 1.0);
        let a = h.get_by_label("Output socket strip 1").rect().center();
        let b = h.get_by_label("Input socket bus 1").rect().center();
        let middle = crate::motion::bezier_at(&crate::motion::wire(a, b), 0.5);

        // A plain click leaves it connected.
        press(&mut h, middle);
        release(&mut h, middle);
        h.run_steps(2);
        assert!(routes(&fake).is_empty());

        pause(&mut h);
        h.input_mut().modifiers = modifiers;
        press(&mut h, middle);
        release(&mut h, middle);
        h.run_steps(2);
        h.input_mut().modifiers = Modifiers::NONE;
        assert_eq!(routes(&fake), vec![(0, 0, false)], "{modifiers:?}");
    }
}

#[test]
fn sockets_are_clear_of_the_scroll_bars_and_fully_visible() {
    // ? 6.5 is the drawn radius of a socket.
    const R: f32 = 6.5;
    for (w, height) in [(1280.0, 800.0), (900.0, 600.0), (740.0, 500.0)] {
        let fake = FakeDaemon::new();
        fake.edit(|s| {
            s.ui.mode = UiMode::Expert;
            s.ui.layout = LayoutMode::PatchbayCards;
            // Enough cards that both columns need their scroll bar.
            s.strips[13].config.source = SourceEndpoint::VirtualInput { index: 0 };
            s.buses[13].config.sink = SinkEndpoint::VirtualMic { index: 0 };
        });
        let h = harness_sized(&fake, w, height);
        let (left, right) = h.state().view.patch.views.expect("the patchbay was drawn");
        // The scroll bar takes room beside the visible part.
        assert!(left.max.x < right.min.x);
        for n in 1..=4 {
            let at = h
                .get_by_label(&format!("Output socket strip {n}"))
                .rect()
                .center();
            assert!(
                at.x - R >= left.min.x && at.x + R <= left.max.x,
                "{w}: source socket {n} at {at:?} is not inside {left:?}"
            );
            let at = h
                .get_by_label(&format!("Input socket bus {n}"))
                .rect()
                .center();
            assert!(
                at.x - R >= right.min.x && at.x + R <= right.max.x,
                "{w}: bus socket {n} at {at:?} is not inside {right:?}"
            );
        }
    }
}

#[test]
fn right_clicking_a_wire_opens_its_gain_and_disconnect() {
    let (fake, mut h) = patchbay();
    fake.edit(|s| s.strips[0].config.sends[0].enabled = true);
    advance(&mut h, 1.0);
    assert!(h.query_by_label("Wire gain strip 1 bus 1").is_none());

    let a = h.get_by_label("Output socket strip 1").rect().center();
    let b = h.get_by_label("Input socket bus 1").rect().center();
    let middle = crate::motion::bezier_at(&crate::motion::wire(a, b), 0.5);
    secondary_click(&mut h, middle);
    assert!(
        h.query_by_label("Wire gain strip 1 bus 1").is_some(),
        "the wire's gain did not open"
    );

    // A right-click away from every wire leaves the pick as it is.
    let empty = middle + vec2(0.0, 150.0);
    secondary_click(&mut h, empty);
    // A plain click on empty space drops it.
    press(&mut h, empty);
    release(&mut h, empty);
    h.run_steps(2);
    assert!(h.query_by_label("Wire gain strip 1 bus 1").is_none());

    // Pick it again and cut it.
    secondary_click(&mut h, middle);
    fake.clear_commands();
    h.get_by_label("Disconnect strip 1 from bus 1").click();
    h.run_steps(3);
    assert_eq!(routes(&fake), vec![(0, 0, false)]);
    assert!(
        h.query_by_label("Wire gain strip 1 bus 1").is_none(),
        "the bar closes"
    );
}

#[test]
fn the_expand_arrow_opens_the_cards_drawer_in_place() {
    let (fake, mut h) = patchbay();
    assert!(h.query_by_label("Send gain strip 1 bus 1").is_none());
    let y2_before = h.get_by_label("Output socket strip 2").rect().center().y;
    h.get_by_label("Expand card strip 1").click();
    h.run_steps(3);
    assert!(fake.snapshot_now().ui.strips[0].expanded_in_cards);
    h.run_steps(180);
    for name in [
        "Send gain strip 1 bus 1",
        "Send gain strip 1 bus 3",
        "Pan strip 1",
        "Brightness strip 1",
        "Echo strip 1",
        "Mod across strip 1",
        "Mod up strip 1",
    ] {
        assert!(h.query_by_label(name).is_some(), "missing {name}");
    }
    // Strip 2's card moved down to make room.
    let y2 = h.get_by_label("Output socket strip 2").rect().center().y;
    assert!(y2 > y2_before + 100.0, "strip 2 went {y2_before} -> {y2}");

    // The drawer's send switch sends the route.
    fake.clear_commands();
    h.get_by_label("Send strip 1 to bus 2").click();
    h.run_steps(2);
    assert_eq!(routes(&fake), vec![(0, 1, true)]);

    // The inspector opens beside the cards and the cards stay usable.
    h.get_by_label("Open inspector strip 1").click();
    h.run_steps(3);
    assert!(h.query_by_label_contains("Inspector strip 1").is_some());
    assert!(h.query_by_label("Output socket strip 3").is_some());
    h.get_by_label("Expand card strip 1").click();
    h.run_steps(3);
    assert!(!fake.snapshot_now().ui.strips[0].expanded_in_cards);
}

#[test]
fn a_bus_card_has_a_drawer_with_its_output() {
    let (fake, mut h) = patchbay();
    h.get_by_label("Expand card bus 1").click();
    h.run_steps(3);
    assert!(fake.snapshot_now().ui.buses[0].expanded_in_cards);
    assert!(h.query_by_label("Open inspector bus 1").is_some());
}

#[test]
fn double_clicking_a_name_edits_it() {
    let (fake, mut h) = patchbay();
    let name = h.get_by_label("Name of strip 1");
    name.click();
    name.click();
    h.run_steps(3);
    let edit = h.get_by_label("Label of strip 1");
    edit.focus();
    h.run_steps(1);
    // ? kittest 0.32 has no "key with modifiers" helper, so select-all is a raw event.
    h.input_mut().events.push(Event::Key {
        key: egui::Key::A,
        physical_key: Some(egui::Key::A),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    });
    h.run_steps(1);
    h.get_by_label("Label of strip 1").type_text("Guitar");
    h.run_steps(1);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    let sent = fake.commands().into_iter().find_map(|c| match c {
        Command::StripLabel { strip: 0, label } => Some(label),
        _ => None,
    });
    assert_eq!(sent.as_deref(), Some("Guitar"), "{:?}", fake.commands());
    assert!(
        h.query_by_label("Label of strip 1").is_none(),
        "the box closed"
    );
}

#[test]
fn dragging_a_card_by_its_handle_reorders_the_cards() {
    let (fake, mut h) = patchbay();
    let handle = h.get_by_label("Move card strip 1").rect().center();
    // Cards are 58 px apart; drag the first one below the second one's centre.
    drag(&mut h, handle, handle + vec2(0.0, 80.0));
    let layout = fake.snapshot_now().ui;
    let orders: Vec<u8> = layout.strips.iter().map(|s| s.card_order).collect();
    assert!(
        orders[0] > orders[1],
        "strip 1 should now come after strip 2: {orders:?}"
    );
    assert_eq!(orders[1], 0);
    assert!(!h.state().view.patch.busy());
    // Settled, strip 2 is above strip 1.
    advance(&mut h, 3.0);
    h.run_steps(180);
    let y = |h: &H, n: u8| {
        h.get_by_label(&format!("Output socket strip {n}"))
            .rect()
            .center()
            .y
    };
    assert!(
        y(&h, 2) < y(&h, 1),
        "strip 2 {} above strip 1 {}",
        y(&h, 2),
        y(&h, 1)
    );
}

#[test]
fn rich_motion_springs_cards_to_their_new_place_and_eco_snaps() {
    for (profile, animated) in [
        (GraphicsSettings::RICH, true),
        (GraphicsSettings::ECO, false),
    ] {
        let (fake, mut h) = patchbay();
        fake.edit(|s| s.ui.graphics = Some(profile));
        advance(&mut h, 1.0);
        let y = |h: &H| h.get_by_label("Output socket strip 1").rect().center().y;
        let before = y(&h);
        // Another UI moved strip 1 to the bottom.
        fake.edit(|s| {
            s.ui.strips[0].card_order = 9;
        });
        h.state_mut().clock_override_s = Some(2.0);
        h.step();
        h.step();
        let after_two_frames = y(&h);
        h.run_steps(240);
        let settled = y(&h);
        assert!(
            settled > before + 100.0,
            "{profile:?}: strip 1 should be lower: {before} -> {settled}"
        );
        if animated {
            assert!(
                after_two_frames < settled - 20.0,
                "Rich: still on its way: {after_two_frames} vs {settled}"
            );
        } else {
            assert!(
                (after_two_frames - settled).abs() < 1.0,
                "Eco: already there: {after_two_frames} vs {settled}"
            );
        }
    }
}

#[test]
fn a_window_too_narrow_for_two_columns_shows_the_matrix() {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        s.ui.layout = LayoutMode::PatchbayCards;
    });
    let h = harness_sized(&fake, 640.0, 600.0);
    assert!(h.query_by_label_contains("showing the matrix").is_some());
    assert!(h.query_by_label("Route strip 1 to bus 1").is_some());
    assert!(h.query_by_label("Output socket strip 1").is_none());
}

#[test]
fn the_patchbay_goes_quiet_when_minimized_like_every_other_view() {
    let (_fake, mut h) = patchbay();
    h.input_mut().viewports.insert(
        ViewportId::ROOT,
        ViewportInfo {
            minimized: Some(true),
            focused: Some(false),
            ..Default::default()
        },
    );
    h.step();
    assert_eq!(h.state().last_decision.1, Repaint::None);
}
// !SECTION: Patchbay Cards

// SECTION: General control behaviour and the console strips
fn dsp_of(fake: &FakeDaemon, strip: usize) -> audio_types::StripDsp {
    fake.snapshot_now().strips[strip].config.dsp
}

#[test]
fn a_plain_click_never_moves_a_level() {
    let (fake, mut h) = expert();
    fake.edit(|s| {
        s.strips[0].config.gain_db = -20.0;
        s.strips[0].config.pan = 0.3;
    });
    advance(&mut h, 1.0);
    for name in [
        "Fader strip 1",
        "Fader bus 1",
        "Pan strip 1",
        "Gate strip 1",
        "Comp strip 1",
        "Bass strip 1",
    ] {
        let r = h.get_by_label(name).rect();
        // ? The top middle of a pad is its panel tab, which is meant to answer a click.
        let top = if name.starts_with("Pan") { 22.0 } else { 2.0 };
        for at in [
            r.center_top() + vec2(0.0, top),
            r.center(),
            r.left_bottom() + vec2(2.0, -2.0),
        ] {
            pause(&mut h);
            press(&mut h, at);
            release(&mut h, at);
            h.run_steps(2);
        }
    }
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());

    // Dragging with the right button does not move anything either.
    let r = h.get_by_label("Fader strip 1").rect();
    pointer(&mut h, Event::PointerMoved(r.center()));
    for (pressed, at) in [(true, r.center()), (false, r.center() + vec2(0.0, 80.0))] {
        pointer(&mut h, Event::PointerMoved(at));
        pointer(
            &mut h,
            Event::PointerButton {
                pos: at,
                button: PointerButton::Secondary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        );
    }
    h.run_steps(2);
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
}

#[test]
fn a_drag_moves_a_fader_from_where_it_was() {
    let (fake, mut h) = expert();
    fake.edit(|s| s.strips[0].config.gain_db = -30.0);
    advance(&mut h, 1.0);
    let r = h.get_by_label("Fader strip 1").rect();
    // Grab it near the bottom, far from the handle, and pull up a little.
    let from = r.center_bottom() + vec2(0.0, -15.0);
    drag(&mut h, from, from + vec2(0.0, -30.0));
    let expected = -30.0 + 30.0 / (r.height() - 22.0) * 72.0;
    let got = fake.snapshot_now().strips[0].config.gain_db;
    assert!((got - expected).abs() < 0.2, "{got} vs {expected}");
}

#[test]
fn double_click_returns_the_pad_knobs_and_card_faders_to_their_default() {
    let (fake, mut h) = expert();
    fake.edit(|s| {
        let c = &mut s.strips[0].config;
        c.pan = 0.5;
        c.depth = 0.7;
        c.dsp.gate.enabled = true;
        c.dsp.gate.threshold_db = -40.0;
        c.dsp.comp.enabled = true;
        c.dsp.tone[0].enabled = true;
        c.dsp.tone[0].gain_db = 6.0;
    });
    advance(&mut h, 1.0);
    for name in [
        "Pan strip 1",
        "Gate strip 1",
        "Comp strip 1",
        "Bass strip 1",
    ] {
        let at = h.get_by_label(name).rect().center();
        double_click(&mut h, at);
    }
    let c = fake.snapshot_now().strips[0].config;
    assert_eq!((c.pan, c.depth), (0.0, 0.0));
    assert!(!c.dsp.gate.enabled && !c.dsp.comp.enabled);
    assert!(!c.dsp.tone[0].enabled && c.dsp.tone[0].gain_db == 0.0);

    let (fake, mut h) = patchbay();
    fake.edit(|s| s.strips[0].config.gain_db = -20.0);
    advance(&mut h, 1.0);
    let at = h.get_by_label("Fader strip 1").rect().center();
    double_click(&mut h, at);
    assert_eq!(fake.snapshot_now().strips[0].config.gain_db, 0.0);
}

#[test]
fn right_click_types_a_number_into_a_fader_and_the_pad() {
    let (fake, mut h) = expert();
    let at = h.get_by_label("Fader strip 1").rect().center();
    secondary_click(&mut h, at);
    assert!(h.query_by_label("Value of Fader strip 1").is_some());
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
    type_and_enter(&mut h, "-12.5 dB");
    assert_eq!(strip_gains(&fake, 0), vec![-12.5]);
    assert!(h.query_by_label("Value of Fader strip 1").is_none());

    // Out of range is limited, and a click elsewhere applies what was typed.
    pause(&mut h);
    secondary_click(&mut h, at);
    h.run_steps(2);
    pointer(&mut h, Event::Text("99".to_owned()));
    let elsewhere = h.get_by_label("Strip 4 column").rect().center_top() + vec2(0.0, 6.0);
    press(&mut h, elsewhere);
    release(&mut h, elsewhere);
    h.run_steps(3);
    assert_eq!(fake.snapshot_now().strips[0].config.gain_db, 12.0);
    assert!(h.query_by_label("Value of Fader strip 1").is_none());

    // Escape drops the typing.
    pause(&mut h);
    fake.clear_commands();
    secondary_click(&mut h, at);
    h.run_steps(2);
    pointer(&mut h, Event::Text("-3".to_owned()));
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
    assert!(h.query_by_label("Value of Fader strip 1").is_none());

    // The pad takes percentages.
    let pad = h.get_by_label("Pan strip 2").rect().center();
    secondary_click(&mut h, pad);
    type_and_enter(&mut h, "-40");
    assert_eq!(
        fake.commands(),
        vec![Command::StripPan {
            strip: 1,
            pan: -0.4
        }]
    );
}

#[test]
fn right_clicking_an_fx_knob_opens_every_setting_with_the_number_first() {
    let (fake, mut h) = expert();
    let at = h.get_by_label("Comp strip 1").rect().center();
    secondary_click(&mut h, at);
    for name in [
        "Value of Comp strip 1",
        "Comp on strip 1",
        "Comp ratio strip 1",
        "Comp attack strip 1",
        "Comp release strip 1",
        "Comp makeup strip 1",
    ] {
        assert!(h.query_by_label(name).is_some(), "missing {name}");
    }
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
    type_and_enter(&mut h, "-22");
    let comp = dsp_of(&fake, 0).comp;
    assert!(comp.enabled && comp.threshold_db == -22.0, "{comp:?}");
    assert!(
        h.query_by_label("Comp ratio strip 1").is_some(),
        "the settings stay open"
    );
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert!(h.query_by_label("Comp ratio strip 1").is_none());

    // A tone knob: the whole band, applied on change.
    pause(&mut h);
    let at = h.get_by_label("Treble strip 1").rect().center();
    secondary_click(&mut h, at);
    assert!(h.query_by_label("Treble frequency strip 1").is_some());
    h.get_by_label("Treble shape Bell strip 1").click();
    h.run_steps(3);
    assert_eq!(dsp_of(&fake, 0).tone[2].kind, audio_types::EqKind::Bell);
}

#[test]
fn the_knobs_map_to_the_gate_the_compressor_and_the_three_tone_bands() {
    let (fake, mut h) = expert();
    // 150 px of drag is a knob's whole range.
    let turn = |h: &mut H, name: &str, up: f32| {
        pause(h);
        let at = h.get_by_label(name).rect().center();
        drag(h, at, at + vec2(0.0, -up));
    };
    turn(&mut h, "Gate strip 1", 75.0);
    let gate = dsp_of(&fake, 0).gate;
    assert!(gate.enabled && gate.threshold_db == -40.0, "{gate:?}");

    turn(&mut h, "Comp strip 1", 75.0);
    let comp = dsp_of(&fake, 0).comp;
    assert!(comp.enabled && comp.threshold_db == -20.0, "{comp:?}");
    // Back to the bottom: off.
    turn(&mut h, "Comp strip 1", -200.0);
    assert!(!dsp_of(&fake, 0).comp.enabled);

    for (slot, name) in ["Bass strip 1", "Mid strip 1", "Treble strip 1"]
        .iter()
        .enumerate()
    {
        turn(&mut h, name, 25.0);
        let band = dsp_of(&fake, 0).tone[slot];
        assert!(band.enabled && band.gain_db == 4.0, "{name}: {band:?}");
    }
    assert!(
        dsp_of(&fake, 0).eq.iter().all(|b| !b.enabled),
        "the 12 bands are untouched; the knobs have their own"
    );

    turn(&mut h, "Mid bus 2", -25.0);
    let band = fake.snapshot_now().buses[1].config.tone[1];
    assert!(band.enabled && band.gain_db == -4.0, "{band:?}");
    assert!(
        matches!(fake.commands().last(), Some(Command::BusEq { bus: 1, .. })),
        "{:?}",
        fake.commands().last()
    );
}

/// Settings no control can show: drawing them must not "correct" them.
fn out_of_range(s: &mut app_core::types::StateSnapshot) {
    let c = &mut s.strips[0].config;
    c.gain_db = -90.0;
    c.depth = 1.0;
    c.dsp.gate.enabled = true;
    c.dsp.gate.threshold_db = -95.0;
    c.dsp.gate.attack_ms = 900.0;
    c.dsp.comp.enabled = true;
    c.dsp.comp.threshold_db = -70.0;
    c.dsp.comp.ratio = 60.0;
    c.dsp.eq[0].enabled = true;
    c.dsp.eq[0].gain_db = 20.0;
    c.dsp.eq[1].q = 17.5;
    c.sends[0].enabled = true;
    c.sends[0].gain_db = -90.0;
    s.buses[0].config.gain_db = 20.0;
}

#[test]
fn drawing_alone_sends_nothing() {
    for (layout, w) in [
        (LayoutMode::ConsoleStrips, 1280.0),
        (LayoutMode::Matrix, 1280.0),
        (LayoutMode::PatchbayCards, 1280.0),
        (LayoutMode::Network, 1280.0),
        (LayoutMode::ConsoleStrips, 480.0),
    ] {
        let fake = FakeDaemon::new();
        fake.edit(|s| {
            s.ui.mode = UiMode::Expert;
            s.ui.layout = layout;
            s.ui.strips[0].expanded_in_cards = true;
            out_of_range(s);
        });
        let mut h = harness_sized(&fake, w, 800.0);
        advance(&mut h, 1.0);
        // With the drawer open too.
        for target in [crate::view::Target::Strip(0), crate::view::Target::Bus(0)] {
            h.state_mut().view.drawer = Some(target);
            h.run_steps(5);
        }
        assert!(
            fake.commands().is_empty(),
            "{layout:?} {w}: {:?}",
            fake.commands()
        );
    }
}

#[test]
fn many_buses_still_leave_every_routing_button_on_the_strip() {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        s.buses[7].config.sink = SinkEndpoint::VirtualMic { index: 0 };
    });
    let h = harness_sized(&fake, 900.0, 600.0);
    let column = h.get_by_label("Strip 1 column").rect();
    for b in 1..=8 {
        let r = h.get_by_label(&format!("Route strip 1 to bus {b}")).rect();
        assert!(column.contains_rect(r), "bus {b}: {r:?} in {column:?}");
    }
    let mute = h.get_by_label("Mute strip 1").rect();
    let last = h.get_by_label("Route strip 1 to bus 4").rect();
    assert!(last.max.y <= mute.min.y, "{last:?} runs into {mute:?}");
}

#[test]
fn the_eq_button_opens_the_eq_view_and_close_goes_back() {
    let (fake, mut h) = expert();
    h.get_by_label("EQ strip 2").click_secondary();
    h.run_steps(3);
    assert_eq!(h.state().view.eq_open, Some(crate::view::Target::Strip(1)));
    assert!(h.query_by_label("Fader strip 1").is_none());
    h.get_by_label("Close EQ view").click();
    h.run_steps(3);
    assert!(h.query_by_label("Fader strip 1").is_some());
    // Picking a layout leaves it too, even the one already chosen.
    h.get_by_label("EQ bus 1").click_secondary();
    h.run_steps(3);
    h.get_by_label("Strips").click();
    h.run_steps(3);
    assert!(h.state().view.eq_open.is_none());
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
}

#[test]
fn a_left_click_on_the_eq_button_switches_the_equaliser_and_keeps_every_band() {
    // The bands are set before the window is drawn, so the UI starts from them.
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        s.strips[0].config.dsp.eq[3].enabled = true;
        s.strips[0].config.dsp.eq[3].gain_db = 5.0;
        // A new setup starts with the equaliser off; these start with it on.
        s.strips[0].config.dsp.eq_on = true;
        s.buses[0].config.eq_on = true;
    });
    let mut h = harness_sized(&fake, 1200.0, 720.0);
    let before = dsp_of(&fake, 0).eq;
    h.get_by_label("EQ strip 1").click();
    h.run_steps(3);
    assert!(
        h.state().view.eq_open.is_none(),
        "a left click does not open the view"
    );
    let off = dsp_of(&fake, 0);
    assert!(!off.eq_on);
    assert_eq!(off.eq, before, "nothing is reset");
    h.get_by_label("EQ strip 1").click();
    h.run_steps(3);
    let on = dsp_of(&fake, 0);
    assert!(on.eq_on);
    assert_eq!(on.eq, before);
    // A bus has its own command.
    h.get_by_label("EQ bus 1").click();
    h.run_steps(3);
    assert!(
        matches!(
            fake.commands().last(),
            Some(Command::BusEqOn { bus: 0, on: false })
        ),
        "{:?}",
        fake.commands().last()
    );
}

#[test]
fn the_master_switch_in_the_eq_view_bypasses_without_touching_the_bands() {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        s.strips[0].config.dsp.eq[2].enabled = true;
        s.strips[0].config.dsp.eq[2].gain_db = -4.0;
        s.strips[0].config.dsp.eq_on = true;
    });
    let mut h = harness_sized(&fake, 1200.0, 720.0);
    let before = dsp_of(&fake, 0).eq;
    h.get_by_label("EQ strip 1").click_secondary();
    h.run_steps(3);
    h.get_by_label("EQ master switch").click();
    h.run_steps(3);
    let d = dsp_of(&fake, 0);
    assert!(!d.eq_on);
    assert_eq!(d.eq, before);
    h.get_by_label("EQ master switch").click();
    h.run_steps(3);
    assert!(dsp_of(&fake, 0).eq_on);
}

#[test]
fn a_new_setup_starts_with_every_equaliser_off() {
    let fake = FakeDaemon::new();
    let snap = fake.snapshot_now();
    assert!(snap.strips.iter().all(|s| !s.config.dsp.eq_on));
    assert!(snap.buses.iter().all(|b| !b.config.eq_on));
}

#[test]
fn turning_a_tone_knob_switches_the_equaliser_on() {
    // A knob turned while the equaliser is off would be silent, so it switches it on.
    let (fake, mut h) = expert();
    assert!(!dsp_of(&fake, 0).eq_on);
    h.get_by_label("Bass strip 1").focus();
    h.key_press(egui::Key::ArrowUp);
    h.run_steps(3);
    assert!(dsp_of(&fake, 0).eq_on, "{:?}", fake.commands());
}

#[test]
fn the_mono_button_goes_mono_then_swapped_then_back_to_stereo() {
    use audio_types::ChannelMode::{Mono, Stereo, Swap};
    let (fake, mut h) = expert();
    let mode = |f: &FakeDaemon| f.snapshot_now().strips[0].config.mode;
    assert_eq!(mode(&fake), Stereo);
    for want in [Mono, Swap, Stereo] {
        h.get_by_label("Mono strip 1").click();
        h.run_steps(3);
        assert_eq!(mode(&fake), want);
    }
    // A bus has the same button and its own command.
    h.get_by_label("Mono bus 1").click();
    h.run_steps(3);
    assert!(matches!(
        fake.commands().last(),
        Some(Command::BusMode { bus: 0, mode: Mono })
    ));
}

#[test]
fn the_buttons_go_mono_then_solo_then_mute_top_to_bottom() {
    let (_fake, h) = expert();
    let (mono, solo, mute) = (
        h.get_by_label("Mono strip 1").rect(),
        h.get_by_label("Solo strip 1").rect(),
        h.get_by_label("Mute strip 1").rect(),
    );
    assert!(mono.bottom() <= solo.top() && solo.bottom() <= mute.top());
    // A bus has no Solo: Record is in its place, so Mono and Mute sit where they do on a strip.
    let (bmono, rec, bmute) = (
        h.get_by_label("Mono bus 1").rect(),
        h.get_by_label("Record bus 1").rect(),
        h.get_by_label("Mute bus 1").rect(),
    );
    assert!(bmono.bottom() <= rec.top() && rec.bottom() <= bmute.top());
    assert_eq!(mute.top(), bmute.top());
}

#[test]
fn a_patchbay_card_has_the_same_buttons_left_to_right_and_the_mono_cycle() {
    use audio_types::ChannelMode::{Mono, Stereo, Swap};
    let (fake, mut h) = patchbay();
    let (mono, solo, mute) = (
        h.get_by_label("Mono strip 1").rect(),
        h.get_by_label("Solo strip 1").rect(),
        h.get_by_label("Mute strip 1").rect(),
    );
    assert!(mono.right() <= solo.left() && solo.right() <= mute.left());
    assert_eq!(mono.center().y, solo.center().y);
    let mode = |f: &FakeDaemon| f.snapshot_now().strips[0].config.mode;
    for want in [Mono, Swap, Stereo] {
        h.get_by_label("Mono strip 1").click();
        h.run_steps(3);
        assert_eq!(mode(&fake), want);
    }
    h.get_by_label("Mono bus 1").click();
    h.run_steps(3);
    assert!(matches!(
        fake.commands().last(),
        Some(Command::BusMode { bus: 0, mode: Mono })
    ));
}

#[test]
fn the_meter_row_is_at_least_as_tall_as_the_pad_and_the_knobs_and_the_column_is_capped() {
    // A very tall window in a single row: the column stops growing.
    let fake = FakeDaemon::new();
    fake.edit(|s| s.ui.mode = UiMode::Expert);
    let h = harness_sized(&fake, 1200.0, 1000.0);
    let col = h.get_by_label("Strip 1 column").rect();
    assert!(col.height() <= crate::strips::MAX_COLUMN_H + 0.5, "{col:?}");
    let level = h.get_by_label("Level strip 1").rect();
    assert!(level.height() <= 360.5, "{level:?}");
    // A short one: the meter keeps its minimum and the column grows to hold it.
    let (_fake, h) = expert();
    let col = h.get_by_label("Strip 1 column").rect();
    let level = h.get_by_label("Level strip 1").rect();
    assert!(col.height() >= crate::strips::MIN_COLUMN_H - 0.5, "{col:?}");
    assert!(level.height() >= 246.0, "{level:?}");
    // The limiter's tag needs room: the meter is wider than before (it was 24 px).
    assert!(level.width() >= 28.0, "{level:?}");
}

#[test]
fn the_network_button_sits_by_record_and_the_menus_at_the_right_edge() {
    let (_fake, h) = expert();
    let net = h.get_by_label("Network").rect();
    let rec = h.get_by_label("Record").rect();
    let strips = h.get_by_label("Strips").rect();
    let graphics = h.get_by_label_contains("Graphics").rect();
    let profile = h.get_by_label_contains("Profile").rect();
    assert!(net.right() <= rec.left() + 30.0, "{net:?} {rec:?}");
    assert!(net.left() > strips.right() + 40.0, "{net:?} {strips:?}");
    assert!(graphics.left() > rec.right(), "{graphics:?}");
    assert!(profile.right() > 1100.0, "{profile:?}");
}

#[test]
fn toolbar_buttons_do_not_move_when_fold_all_comes_and_goes() {
    let (_fake, mut h) = expert();
    let rects = |h: &H| {
        [
            h.get_by_label("Strips").rect(),
            h.get_by_label("Network").rect(),
            h.get_by_label("Record").rect(),
            h.get_by_label_contains("Graphics").rect(),
            h.get_by_label_contains("Profile").rect(),
        ]
    };
    // On the Strips view "Fold all" exists; on Matrix it does not.
    let with = rects(&h);
    let fold = h.get_by_label("Fold all strips and buses").rect();
    assert!(
        fold.left() > with[2].right() && fold.right() <= with[3].left(),
        "Fold all sits right of Record and left of the menus: {fold:?} {with:?}"
    );
    h.get_by_label("Matrix").click();
    h.run_steps(3);
    assert!(h.query_by_label("Fold all strips and buses").is_none());
    assert_eq!(rects(&h), with, "buttons moved when Fold all went away");
}

#[test]
fn the_engine_status_is_in_the_footer_and_not_in_the_toolbar() {
    let (_fake, mut h) = expert();
    h.run_steps(3);
    // The footer is the lowest panel; the toolbar is the highest.
    let load = h.get_by_label_contains("RT load").rect();
    let toolbar_bottom = h.get_by_label("Record").rect().bottom();
    assert!(
        load.top() > toolbar_bottom + 100.0,
        "RT load is not below the toolbar: {load:?}"
    );
    // No dot used as a divider anywhere in it.
    for l in ["Audio", "RT load", "Overruns"] {
        let node = h.get_by_label_contains(l);
        let text = node.accesskit_node().label().unwrap_or_default();
        assert!(!text.contains('·'), "{text}");
    }
}

#[test]
fn a_network_fed_strip_is_shown_and_opens_the_network_view() {
    let (fake, mut h) = expert();
    fake.edit(|s| {
        s.incoming[0].stream = Some(app_core::types::IncomingStream {
            enabled: true,
            config: LanRxConfig {
                source_ipv4: [127, 0, 0, 1],
                stream_name: FixedStr::from_str_trunc("Desk"),
                ..LanRxConfig::default()
            },
            strip: 5,
            channels: 2,
        });
        s.strips[5].network_in = Some(0);
    });
    advance(&mut h, 1.0);
    h.get_by_label("Open network view for strip 6").click();
    h.run_steps(3);
    assert_eq!(fake.snapshot_now().ui.layout, LayoutMode::Network);
    assert!(h.query_by_label("Fader strip 1").is_none());
}
// !SECTION: General control behaviour and the console strips

// SECTION: Equaliser view
/// Expert mode with the equaliser of strip 1 open, band 7 (the 1 kHz bell) on.
fn equaliser() -> (Arc<FakeDaemon>, H) {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        let b = &mut s.strips[0].config.dsp.eq[6];
        assert_eq!(b.freq_hz, 1000.0, "the default layout has 1 kHz in slot 7");
        b.enabled = true;
    });
    let mut h = harness_sized(&fake, 1280.0, 800.0);
    h.get_by_label("EQ strip 1").click_secondary();
    h.run_steps(3);
    (fake, h)
}

fn band(fake: &FakeDaemon, slot: usize) -> audio_types::EqBand {
    fake.snapshot_now().strips[0].config.dsp.eq[slot]
}

fn centre(h: &H, label: &str) -> Pos2 {
    h.get_by_label(label).rect().center()
}

/// The axes of strip 1's graph at the usual scale.
fn graph_axes(h: &H) -> crate::eq_graph::Axes {
    crate::eq_graph::Axes::new(h.get_by_label("EQ graph strip 1").rect(), 12.0)
}

fn wheel(h: &mut H, notches: f32) {
    pointer(
        h,
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0.0, notches),
            modifiers: Modifiers::NONE,
        },
    );
    h.run_steps(2);
}

#[test]
fn dragging_an_eq_node_changes_frequency_and_gain() {
    let (fake, mut h) = equaliser();
    let ax = graph_axes(&h);
    let at = centre(&h, "EQ node 7 strip 1");
    assert!((at.x - ax.x(1000.0)).abs() < 1.0, "{at:?}");
    assert!((at.y - ax.y(0.0)).abs() < 1.0, "{at:?}");

    // A plain click only selects.
    press(&mut h, at);
    release(&mut h, at);
    h.run_steps(2);
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
    assert_eq!(h.state().view.eq.selected, Some(6));

    pause(&mut h);
    let to = at + vec2(80.0, -50.0);
    drag(&mut h, at, to);
    let b = band(&fake, 6);
    let (hz, db) = (ax.hz(to.x), ax.db(to.y));
    assert!((b.freq_hz - hz).abs() < hz * 0.01, "{} vs {hz}", b.freq_hz);
    assert!((b.gain_db - db).abs() < 0.2, "{} vs {db}", b.gain_db);
    assert!(b.enabled && b.q == audio_types::EqBand::DEFAULT_Q);
    // The node went with the mouse.
    assert!(centre(&h, "EQ node 7 strip 1").distance(to) < 2.0);
    assert!(
        matches!(
            fake.commands().last(),
            Some(Command::StripDsp { strip: 0, .. })
        ),
        "{:?}",
        fake.commands().last()
    );
}

#[test]
fn the_wheel_over_an_eq_node_changes_its_q() {
    let (fake, mut h) = equaliser();
    // Over empty graph the wheel does nothing.
    let empty = graph_axes(&h).plot.left_top() + vec2(60.0, 40.0);
    pointer(&mut h, Event::PointerMoved(empty));
    wheel(&mut h, 1.0);
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());

    let at = centre(&h, "EQ node 7 strip 1");
    pointer(&mut h, Event::PointerMoved(at));
    h.run_steps(2);
    wheel(&mut h, 2.0);
    let narrow = band(&fake, 6).q;
    assert!(narrow > 0.9, "{narrow}");
    wheel(&mut h, -4.0);
    let wide = band(&fake, 6).q;
    assert!(wide < 0.6, "{wide}");
    assert_eq!(band(&fake, 6).freq_hz, 1000.0);
}

#[test]
fn double_click_adds_a_band_on_the_graph_and_resets_it_on_its_node() {
    let (fake, mut h) = equaliser();
    let ax = graph_axes(&h);
    let at = Pos2::new(ax.x(150.0), ax.y(6.0));
    double_click(&mut h, at);
    // The unused bell nearest to 150 Hz is slot 3 (160 Hz); it takes the click's frequency and
    // stays between its neighbours, so the sort leaves it where it is.
    let b = band(&fake, 2);
    assert!(b.enabled && b.kind == audio_types::EqKind::Bell, "{b:?}");
    assert!((b.freq_hz - 150.0).abs() < 3.0, "{b:?}");
    assert!((b.gain_db - 6.0).abs() < 0.2, "{b:?}");
    assert!(!band(&fake, 0).enabled, "the 63 Hz shelf is left alone");

    pause(&mut h);
    let node = centre(&h, "EQ node 3 strip 1");
    double_click(&mut h, node);
    assert_eq!(band(&fake, 2), audio_types::EqBand::default_for(2));
    assert!(h.query_by_label("EQ node 3 strip 1").is_none());
}

#[test]
fn two_quick_clicks_on_different_things_are_not_a_double_click() {
    let (fake, mut h) = equaliser();
    let ax = graph_axes(&h);
    let node = centre(&h, "EQ node 7 strip 1");
    let empty = Pos2::new(ax.x(150.0), ax.y(6.0));
    // Empty graph, then at once the node: no reset, no new band.
    pause(&mut h);
    for at in [empty, node] {
        press(&mut h, at);
        release(&mut h, at);
    }
    pause(&mut h);
    // The node, then at once empty graph: no new band either.
    for at in [node, empty] {
        press(&mut h, at);
        release(&mut h, at);
    }
    pause(&mut h);
    // One card value, then at once another: neither goes back to its default.
    fake.edit(|s| s.strips[0].config.dsp.eq[6].q = 3.0);
    advance(&mut h, 60.0);
    let freq = centre(&h, "EQ band 7 frequency strip 1");
    let q = centre(&h, "EQ band 7 Q strip 1");
    for at in [freq, q] {
        press(&mut h, at);
        release(&mut h, at);
    }
    h.run_steps(3);
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
}

#[test]
fn a_double_click_works_when_both_clicks_arrive_in_one_frame() {
    let (fake, mut h) = equaliser();
    let ax = graph_axes(&h);
    let at = Pos2::new(ax.x(150.0), ax.y(6.0));
    pause(&mut h);
    pointer(&mut h, Event::PointerMoved(at));
    for pressed in [true, false, true, false] {
        h.input_mut().events.push(Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        });
    }
    h.run_steps(3);
    assert!(band(&fake, 2).enabled, "{:?}", fake.commands());
}

#[test]
fn bands_can_be_added_one_after_the_other_without_waiting() {
    let (fake, mut h) = equaliser();
    let ax = graph_axes(&h);
    pause(&mut h);
    // Two double-clicks back to back: egui itself would call the second a triple click.
    for hz in [150.0, 5000.0] {
        let at = Pos2::new(ax.x(hz), ax.y(6.0));
        for _ in 0..2 {
            press(&mut h, at);
            release(&mut h, at);
        }
    }
    h.run_steps(2);
    // 150 Hz took the 160 Hz slot, 5 kHz the 4 kHz one (nearer than 6.3 kHz).
    assert!(band(&fake, 2).enabled && band(&fake, 9).enabled);
    assert!(!band(&fake, 5).enabled);

    // A third click on the same spot is a single click: the new node stays.
    pause(&mut h);
    let at = Pos2::new(ax.x(700.0), ax.y(-4.0));
    for _ in 0..3 {
        press(&mut h, at);
        release(&mut h, at);
    }
    h.run_steps(2);
    assert!(band(&fake, 5).enabled, "{:?}", band(&fake, 5));
}

#[test]
fn right_clicking_an_eq_node_types_its_numbers() {
    let (fake, mut h) = equaliser();
    let at = centre(&h, "EQ node 7 strip 1");
    secondary_click(&mut h, at);
    for name in [
        "Value of EQ node 7 strip 1",
        "Gain of EQ node 7 strip 1",
        "Q of EQ node 7 strip 1",
        "Threshold of EQ node 7 strip 1",
        "Range of EQ node 7 strip 1",
    ] {
        assert!(h.query_by_label(name).is_some(), "missing {name}");
    }
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
    // The frequency box has the keyboard.
    type_and_enter(&mut h, "2.5k");
    // 2.5 kHz is past the 1.6 kHz band, so the bands swap places: they stay in frequency order,
    // and the stable sort puts the edited band before the equal one at slot 9 (2.5 kHz default).
    assert_eq!(
        band(&fake, 6).freq_hz,
        1600.0,
        "1.6 kHz moved down to slot 7"
    );
    assert_eq!(band(&fake, 7).freq_hz, 2500.0, "{:?}", band(&fake, 7));
    assert!(band(&fake, 7).enabled && !band(&fake, 8).enabled);
    assert!(h.query_by_label("Gain of EQ node 8 strip 1").is_none());

    pause(&mut h);
    let at = centre(&h, "EQ node 8 strip 1");
    secondary_click(&mut h, at);
    retype(&mut h, "Gain of EQ node 8 strip 1", "-7.5");
    press_key(&mut h, egui::Key::Enter);
    assert_eq!(band(&fake, 7).gain_db, -7.5);

    pause(&mut h);
    let at = centre(&h, "EQ node 8 strip 1");
    secondary_click(&mut h, at);
    h.get_by_label("EQ node 8 shape Notch strip 1").click();
    h.run_steps(3);
    assert_eq!(band(&fake, 7).kind, audio_types::EqKind::Notch);
}

#[test]
fn the_band_cards_edit_dynamics_and_switch_bands() {
    let (fake, mut h) = equaliser();
    let at = centre(&h, "EQ band 7 dynamic threshold strip 1");
    secondary_click(&mut h, at);
    type_and_enter(&mut h, "-36");
    assert_eq!(band(&fake, 6).threshold_db, -36.0);
    pause(&mut h);
    let at = centre(&h, "EQ band 7 dynamic range strip 1");
    secondary_click(&mut h, at);
    type_and_enter(&mut h, "-9");
    let b = band(&fake, 6);
    assert!(b.range_db == -9.0 && b.is_dynamic(), "{b:?}");

    // Dragging works too, and double-click is the default.
    pause(&mut h);
    let at = centre(&h, "EQ band 7 dynamic range strip 1");
    drag(&mut h, at, at + vec2(0.0, -20.0));
    assert!(band(&fake, 6).range_db > -9.0, "{:?}", band(&fake, 6));
    pause(&mut h);
    let at = centre(&h, "EQ band 7 dynamic range strip 1");
    double_click(&mut h, at);
    assert_eq!(band(&fake, 6).range_db, 0.0);

    // Working on a band that is off switches it on.
    assert!(!band(&fake, 5).enabled);
    pause(&mut h);
    let at = centre(&h, "EQ band 6 gain strip 1");
    drag(&mut h, at, at + vec2(0.0, -25.0));
    let b = band(&fake, 5);
    assert!(b.enabled && b.gain_db > 0.0, "{b:?}");
    h.get_by_label("EQ band 6 on strip 1").click();
    h.run_steps(3);
    let off = band(&fake, 5);
    assert!(!off.enabled && off.gain_db == b.gain_db, "{off:?}");
}

#[test]
fn a_dynamic_band_shows_where_it_is_right_now() {
    let (fake, mut h) = equaliser();
    assert!(h.query_by_label("EQ live gain 7 strip 1").is_none());
    let mut gains = [0.0; audio_types::EQ_BANDS];
    gains[6] = -5.0;
    fake.set_spectrum(vec![-30.0; app_core::types::SPECTRUM_BINS], gains);
    fake.edit(|s| s.strips[0].config.dsp.eq[6].range_db = -8.0);
    advance(&mut h, 1.0);
    advance(&mut h, 2.0);
    let ghost = h.get_by_label("EQ live gain 7 strip 1");
    let value = ghost.accesskit_node().numeric_value();
    assert_eq!(value, Some(-5.0));
    let ax = graph_axes(&h);
    assert!((ghost.rect().center().y - ax.y(-5.0)).abs() < 1.0);
}

#[test]
fn the_spectrum_is_polled_only_while_the_equaliser_is_visible() {
    let fake = FakeDaemon::new();
    fake.edit(|s| s.ui.mode = UiMode::Expert);
    let mut h = harness_sized(&fake, 1280.0, 800.0);
    let mut now = 0.0;
    // How many requests ten more frames, 100 ms apart, make.
    let mut ten = |h: &mut H| {
        let before = fake.spectrum_requests().len();
        for _ in 0..10 {
            now += 0.1;
            advance(h, now);
        }
        fake.spectrum_requests().len() - before
    };
    let minimize = |h: &mut H, yes: bool| {
        h.input_mut().viewports.insert(
            ViewportId::ROOT,
            ViewportInfo {
                minimized: Some(yes),
                focused: Some(!yes),
                ..Default::default()
            },
        );
        h.run_steps(2);
    };
    assert_eq!(
        ten(&mut h),
        0,
        "nothing is asked while no equaliser is open"
    );

    h.get_by_label("EQ bus 2").click_secondary();
    h.run_steps(3);
    assert_eq!(ten(&mut h), 10, "one per time step, however many frames");
    assert_eq!(
        fake.spectrum_requests().last(),
        Some(&audio_types::AnalyzerSource::Bus(audio_types::BusId(1)))
    );

    minimize(&mut h, true);
    assert_eq!(ten(&mut h), 0, "minimized");
    assert_eq!(h.state().last_decision.1, Repaint::None);
    minimize(&mut h, false);
    assert_eq!(ten(&mut h), 10, "visible again");

    h.get_by_label("Close EQ view").click();
    h.run_steps(3);
    assert_eq!(ten(&mut h), 0, "closed");

    h.get_by_label("EQ strip 1").click_secondary();
    h.run_steps(3);
    assert_eq!(ten(&mut h), 10);
    h.get_by_label("Simple").click();
    h.run_steps(3);
    assert_eq!(ten(&mut h), 0, "Simple mode does not show it");
}

#[test]
fn drawing_the_equaliser_sends_nothing_even_at_the_limits() {
    for (w, h_px) in [(1280.0, 800.0), (900.0, 600.0), (480.0, 700.0)] {
        let fake = FakeDaemon::new();
        fake.edit(|s| {
            s.ui.mode = UiMode::Expert;
            let eq = &mut s.strips[0].config.dsp.eq;
            for (k, b) in eq.iter_mut().enumerate() {
                b.enabled = true;
                b.kind = audio_types::EqKind::ALL[k % 6];
                b.freq_hz = 24_000.0;
                b.gain_db = 30.0;
                b.q = 40.0;
                b.threshold_db = -95.0;
                b.range_db = -40.0;
            }
        });
        let mut h = harness_sized(&fake, w, h_px);
        h.state_mut().view.eq_open = Some(crate::view::Target::Strip(0));
        h.run_steps(5);
        advance(&mut h, 1.0);
        assert!(h.query_by_label("EQ node 1 strip 1").is_some());
        assert!(fake.commands().is_empty(), "{w}: {:?}", fake.commands());
    }
}

#[test]
fn the_inspector_shows_the_curve_and_leads_to_the_equaliser() {
    let (fake, mut h) = expert_still();
    h.get_by_label("Open inspector bus 1").click();
    h.run_steps(3);
    assert!(h.query_by_label("EQ curve of bus 1").is_some());
    h.get_by_label("All EQ bands of bus 1").click();
    h.run_steps(3);
    assert_eq!(h.state().view.eq_open, Some(crate::view::Target::Bus(0)));
    assert!(h.query_by_label("EQ graph bus 1").is_some());
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
    // A bus sends its own command.
    let g = h.get_by_label("EQ graph bus 1").rect().center();
    double_click(&mut h, g);
    assert!(
        matches!(fake.commands().last(), Some(Command::BusEq { bus: 0, .. })),
        "{:?}",
        fake.commands().last()
    );
}
/// Open a preset drop-down and pick a line of it.
fn pick_preset(h: &mut H, combo: &str, entry: &str) {
    pause(h);
    h.get_by_label(combo).click();
    h.run_steps(3);
    h.get_by_label(entry).click();
    h.run_steps(4);
}

#[test]
fn a_gain_preset_sets_gains_at_each_bands_own_frequency() {
    let (fake, mut h) = equaliser();
    pick_preset(&mut h, "Gain preset list", "Gain preset Bass boost");
    let dsp = dsp_of(&fake, 0);
    // The curve is 5 dB up to 100 Hz and falls to 0 dB at 500 Hz.
    assert!(
        dsp.eq[0].enabled && dsp.eq[0].gain_db == 5.0,
        "{:?}",
        dsp.eq[0]
    );
    assert!(
        dsp.eq[1].enabled && dsp.eq[1].gain_db == 5.0,
        "{:?}",
        dsp.eq[1]
    );
    let (g160, g250) = (dsp.eq[2].gain_db, dsp.eq[3].gain_db);
    assert!(g160 > g250 && g250 > 0.0 && g160 < 5.0, "{g160} {g250}");
    // The 1 kHz band was on at 0 dB: nothing to do, so it goes off. Frequencies stay.
    assert!(
        !dsp.eq[6].enabled && dsp.eq[6].freq_hz == 1000.0,
        "{:?}",
        dsp.eq[6]
    );
    assert!(
        h.query_by_label("Delete Gain preset Bass boost").is_none(),
        "built in"
    );
}

#[test]
fn a_frequency_preset_moves_the_bands_and_parks_the_extra_ones() {
    let (fake, mut h) = equaliser();
    pick_preset(&mut h, "Frequency preset list", "Frequency preset Octave");
    let freqs: Vec<f32> = dsp_of(&fake, 0).eq.iter().map(|b| b.freq_hz).collect();
    assert_eq!(
        freqs,
        [
            31.0, 63.0, 125.0, 250.0, 500.0, 1e3, 2e3, 4e3, 8e3, 16e3, 20e3, 20e3
        ]
    );
    let eq = dsp_of(&fake, 0).eq;
    assert!(!eq[10].enabled && !eq[11].enabled, "no frequency, so off");
    assert!(
        eq[6].enabled && eq[6].freq_hz == 2000.0,
        "the band on keeps working, moved"
    );
}

#[test]
fn a_preset_can_be_saved_picked_and_deleted() {
    let (fake, mut h) = equaliser();
    fake.edit(|s| {
        let b = &mut s.strips[0].config.dsp.eq[6];
        b.gain_db = -3.0;
    });
    advance(&mut h, 1.0);
    // Save needs a name.
    assert!(
        h.get_by_label("Save Gain preset")
            .accesskit_node()
            .is_disabled()
    );
    click_and_type(&mut h, "Gain preset name", "My dip");
    h.get_by_label("Save Gain preset").click();
    h.run_steps(4);
    let saved = fake.snapshot_now().ui.eq_presets;
    assert_eq!(saved.gain.len(), 1);
    assert_eq!(saved.gain[0].name, "My dip");
    let dip = saved.gain[0].points.iter().find(|p| p.0 == 1000.0).unwrap();
    assert_eq!(dip.1, -3.0);

    // The frequencies are kept the same way, with their own name box.
    click_and_type(&mut h, "Frequency preset name", "Mine");
    h.get_by_label("Save Frequency preset").click();
    h.run_steps(4);
    let saved = fake.snapshot_now().ui.eq_presets;
    assert_eq!(saved.freq.len(), 1);
    assert_eq!(saved.freq[0].freqs.len(), 12);
    assert_eq!(saved.freq[0].freqs[0], 63.0);

    // Flatten the band, then load the saved curve back.
    pick_preset(&mut h, "Gain preset list", "Gain preset Flat");
    assert!(!dsp_of(&fake, 0).eq[6].enabled);
    pick_preset(&mut h, "Gain preset list", "Gain preset My dip");
    let b = dsp_of(&fake, 0).eq[6];
    assert!(b.enabled && b.gain_db == -3.0, "{b:?}");

    // A saved one can be deleted; a built-in one cannot.
    h.get_by_label("Delete Gain preset My dip").click();
    h.run_steps(4);
    assert!(fake.snapshot_now().ui.eq_presets.gain.is_empty());
    assert!(h.query_by_label("Delete Gain preset My dip").is_none());
    assert_eq!(
        fake.snapshot_now().ui.eq_presets.freq.len(),
        1,
        "the other kind stays"
    );
}

#[test]
fn the_frequency_presets_show_their_list_next_to_the_name() {
    let (_fake, mut h) = equaliser();
    pause(&mut h);
    h.get_by_label("Frequency preset list").click();
    h.run_steps(3);
    // The entry's visible text is "name  list": a layout job, so the accessible name is ours and
    // the list is checked in the drawn text.
    let shown = h.get_by_label("Frequency preset 2/3 octave");
    assert!(shown.rect().width() > 150.0, "{:?}", shown.rect());
    assert_eq!(
        app_core::eq_presets::freq_list_text(app_core::eq_presets::BUILTIN_FREQ[1].1),
        "31 63 125 250 500 1k 2k 4k 8k 16k"
    );
}

#[test]
fn bands_out_of_order_are_put_in_order_when_the_view_opens() {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        let eq = &mut s.strips[0].config.dsp.eq;
        // The old default order: knob slots first.
        for (b, hz) in eq.iter_mut().zip([100.0, 1000.0, 8000.0, 30.0, 60.0]) {
            b.freq_hz = hz;
        }
    });
    let mut h = harness_sized(&fake, 1280.0, 800.0);
    h.get_by_label("EQ strip 1").click_secondary();
    h.run_steps(4);
    let f: Vec<f32> = dsp_of(&fake, 0).eq.iter().map(|b| b.freq_hz).collect();
    assert!(f.windows(2).all(|w| w[0] <= w[1]), "{f:?}");
    assert_eq!(f[0], 30.0);
}

#[test]
fn the_tone_overlay_covers_the_cards_and_leaves_the_graph_alone() {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        s.strips[0].config.dsp.eq[6].enabled = true;
        s.strips[0].config.dsp.tone[0].enabled = true;
        s.strips[0].config.dsp.tone[0].gain_db = 4.0;
    });
    let mut h = harness_sized(&fake, 1280.0, 800.0);
    h.get_by_label("EQ strip 1").click_secondary();
    h.run_steps(4);
    let graph = h.get_by_label("EQ graph strip 1").rect();
    let knob = h.get_by_label("Bass knob of the equaliser strip 1").rect();
    let back = h.get_by_label("Use the 12 bands strip 1").rect();
    assert!(
        knob.min.y >= graph.max.y,
        "{knob:?} is on the graph {graph:?}"
    );
    assert!(
        back.min.y >= graph.max.y,
        "{back:?} is on the graph {graph:?}"
    );
    // Frozen: the graph shows a picture of what plays, with nothing to grab.
    assert!(h.query_by_label("EQ node 1 strip 1").is_none());
    // The three tone cards fit inside the page.
    let page = h.get_by_label("EQ graph strip 1").rect().union(knob);
    for name in ["Bass", "Mid", "Treble"] {
        let r = h
            .get_by_label(&format!("{name} knob of the equaliser strip 1"))
            .rect();
        assert!(page.contains_rect(r), "{name} {r:?} outside {page:?}");
    }
    // Nothing was sent by drawing it.
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
}
// !SECTION: Equaliser view

// SECTION: Network view
/// A daemon in Expert mode showing the Network view.
fn network(w: f32, height: f32) -> (Arc<FakeDaemon>, H) {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        s.ui.layout = LayoutMode::Network;
    });
    let h = harness_sized(&fake, w, height);
    (fake, h)
}

fn incoming_sent(fake: &FakeDaemon) -> Vec<(u8, Option<IncomingStream>)> {
    fake.commands()
        .into_iter()
        .filter_map(|c| match c {
            Command::SetIncoming { index, stream } => Some((index, stream)),
            _ => None,
        })
        .collect()
}

fn outgoing_sent(fake: &FakeDaemon) -> Vec<(u8, Option<OutgoingStream>)> {
    fake.commands()
        .into_iter()
        .filter_map(|c| match c {
            Command::SetOutgoing { index, stream } => Some((index, stream)),
            _ => None,
        })
        .collect()
}

fn desk_row(strip: u8) -> IncomingStream {
    IncomingStream {
        enabled: true,
        config: LanRxConfig {
            source_ipv4: [127, 0, 0, 1],
            stream_name: FixedStr::from_str_trunc("Desk"),
            ..LanRxConfig::default()
        },
        strip,
        channels: 2,
    }
}

fn mix_row(bus: u8) -> OutgoingStream {
    OutgoingStream {
        enabled: true,
        bus,
        config: LanTxConfig {
            stream_name: FixedStr::from_str_trunc("Mix"),
            ..LanTxConfig::default()
        },
    }
}

fn heard(ip: [u8; 4], name: &str) -> SeenSenderState {
    SeenSenderState {
        ip,
        stream_name: name.into(),
        channels: 2,
        sample_rate: 48_000,
        format: 1,
        packets: 10,
    }
}

#[test]
fn a_stream_box_sends_nothing_until_enter_and_then_one_row() {
    let (fake, mut h) = network(1280.0, 800.0);
    retype(&mut h, "Sender address of incoming 1", "10.0.0.5");
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
    press_key(&mut h, egui::Key::Enter);
    let sent = incoming_sent(&fake);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (index, row) = (sent[0].0, sent[0].1.expect("a row"));
    assert_eq!(index, 0);
    assert_eq!(row.config.source_ipv4, [10, 0, 0, 5]);
    assert_eq!(row.config.stream_name.as_str(), "Stream1");
    assert_eq!(row.config.buffer, NetworkBufferPreset::Fast);
    assert!(!row.enabled, "typing alone switches nothing on");
    assert_eq!(box_text(&h, "Sender address of incoming 1"), "10.0.0.5");
}

#[test]
fn leaving_a_stream_box_applies_it_and_escape_drops_it() {
    let (fake, mut h) = network(1280.0, 800.0);
    retype(&mut h, "Stream name of incoming 2", "Piano");
    // A click on empty space.
    let away = h
        .get_by_label("Show all incoming rows")
        .rect()
        .left_center()
        - vec2(200.0, 0.0);
    press(&mut h, away);
    release(&mut h, away);
    h.run_steps(3);
    let sent = incoming_sent(&fake);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, 1);
    assert_eq!(sent[0].1.unwrap().config.stream_name.as_str(), "Piano");

    retype(&mut h, "Stream name of incoming 2", "Oboe");
    press_key(&mut h, egui::Key::Escape);
    assert_eq!(incoming_sent(&fake).len(), 1);
    assert_eq!(box_text(&h, "Stream name of incoming 2"), "Piano");
}

#[test]
fn two_boxes_in_a_row_keep_both_values() {
    let (fake, mut h) = network(1280.0, 800.0);
    retype(&mut h, "Destination of outgoing 1", "127.0.0.1");
    // Moving straight to the next box applies the first one.
    retype(&mut h, "Port of outgoing 1", "7000");
    press_key(&mut h, egui::Key::Enter);
    let row = fake.snapshot_now().outgoing[0].stream.expect("a row");
    assert_eq!(row.config.peer_ipv4, [127, 0, 0, 1]);
    assert_eq!(row.config.port, 7000);
    assert_eq!(outgoing_sent(&fake).len(), 2);
}

#[test]
fn a_refresh_does_not_wipe_what_is_being_typed_in_a_stream_row() {
    let (fake, mut h) = network(1280.0, 800.0);
    fake.edit(|s| s.incoming[0].stream = Some(desk_row(0)));
    advance(&mut h, 1.0);
    retype(&mut h, "Stream name of incoming 1", "Half typ");
    fake.edit(|s| {
        let row = s.incoming[0].stream.as_mut().unwrap();
        row.config.stream_name = FixedStr::from_str_trunc("Elsewhere");
        row.config.source_ipv4 = [10, 1, 1, 1];
        s.incoming[0].facts.lost = 5;
    });
    advance(&mut h, 5.0);
    assert_eq!(box_text(&h, "Stream name of incoming 1"), "Half typ");
    // The other boxes follow.
    assert_eq!(box_text(&h, "Sender address of incoming 1"), "10.1.1.1");
    press_key(&mut h, egui::Key::Enter);
    let row = fake.snapshot_now().incoming[0].stream.unwrap();
    assert_eq!(row.config.stream_name.as_str(), "Half typ");
    assert_eq!(row.config.source_ipv4, [10, 1, 1, 1]);
}

#[test]
fn switching_on_straight_from_a_typed_address_never_sends_a_half_row() {
    let (fake, mut h) = network(1280.0, 800.0);
    retype(&mut h, "Sender address of incoming 1", "10.0.0.5");
    // A real pointer press and release, which is what takes the keyboard from the box.
    let on = h.get_by_label("Incoming 1 on").rect().center();
    press(&mut h, on);
    release(&mut h, on);
    h.run_steps(4);
    let sent = incoming_sent(&fake);
    // Nothing switched on without the address: the daemon would answer "enter the sender's
    // address" to a row the person had just filled in.
    assert!(
        sent.iter()
            .filter_map(|(_, s)| *s)
            .all(|s| !s.enabled || s.config.source_ipv4 == [10, 0, 0, 5]),
        "{sent:?}"
    );
    let row = fake.snapshot_now().incoming[0].stream.expect("a row");
    assert!(row.enabled);
    assert_eq!(row.config.source_ipv4, [10, 0, 0, 5]);
}

#[test]
fn bad_text_is_explained_and_changes_nothing() {
    let (fake, mut h) = network(1280.0, 800.0);
    retype(&mut h, "Destination of outgoing 1", "nonsense");
    press_key(&mut h, egui::Key::Enter);
    assert!(
        h.query_by_label_contains("is not an IPv4 address")
            .is_some()
    );
    retype(&mut h, "Port of outgoing 1", "0");
    press_key(&mut h, egui::Key::Enter);
    assert!(h.query_by_label_contains("from 1 to 65535").is_some());
    assert!(fake.commands().is_empty(), "{:?}", fake.commands());
    assert_eq!(box_text(&h, "Port of outgoing 1"), "6980");
}

#[test]
fn switching_a_row_on_without_an_address_says_why() {
    let (fake, mut h) = network(1280.0, 800.0);
    h.get_by_label("Incoming 1 on").click();
    h.run_steps(4);
    advance(&mut h, 5.0);
    let row = &fake.snapshot_now().incoming[0];
    assert!(row.stream.is_some_and(|s| s.enabled), "the row is kept");
    assert!(
        h.query_by_label_contains("Incoming 1 status: enter the sender's address")
            .is_some()
    );
}

#[test]
fn adding_a_heard_sender_fills_a_free_row_and_a_free_strip() {
    let (fake, mut h) = network(1280.0, 800.0);
    fake.edit(|s| {
        s.strips[0].config.source = SourceEndpoint::VirtualInput { index: 0 };
        s.seen_senders.push(heard([192, 168, 1, 20], "Stream1"));
    });
    advance(&mut h, 1.0);
    h.get_by_label("Add Stream1 from 192.168.1.20").click();
    h.run_steps(3);
    let sent = incoming_sent(&fake);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let row = sent[0].1.expect("a row");
    assert!(row.enabled);
    assert_eq!(row.strip, 1, "strip 1 has a source of its own");
    assert_eq!(row.channels, 2);
    assert_eq!(row.config.source_ipv4, [192, 168, 1, 20]);
    // Still in the daemon's heard list (the fake keeps it), but received now. The next snapshot
    // says the row runs.
    advance(&mut h, 3.0);
    assert!(h.query_by_label("Add Stream1 from 192.168.1.20").is_none());
    assert!(h.query_by_label_contains("no unassigned sender").is_some());
}

#[test]
fn lists_and_ticks_of_a_row_apply_at_once() {
    let (fake, mut h) = network(1280.0, 800.0);
    fake.edit(|s| s.incoming[0].stream = Some(desk_row(0)));
    advance(&mut h, 1.0);

    h.get_by_label("Buffer of incoming 1").click();
    h.run_steps(3);
    h.get_by_label("Medium (24 ms)").click();
    h.run_steps(3);
    pause(&mut h);
    h.get_by_label("Adaptive incoming 1").click();
    h.run_steps(3);
    pause(&mut h);
    h.get_by_label("Strip of incoming 1").click();
    h.run_steps(3);
    h.get_by_label("Strip 3").click();
    h.run_steps(3);

    let sent = incoming_sent(&fake);
    assert_eq!(sent.len(), 3, "{sent:?}");
    let row = sent[2].1.expect("a row");
    assert_eq!(row.config.buffer, NetworkBufferPreset::Medium);
    assert!(row.config.adaptive);
    assert_eq!(row.strip, 2);
}

#[test]
fn clearing_a_row_removes_it() {
    let (fake, mut h) = network(1280.0, 800.0);
    assert!(
        h.query_by_label("Clear incoming 1").is_none(),
        "an empty row has nothing to clear"
    );
    fake.edit(|s| s.incoming[0].stream = Some(desk_row(0)));
    advance(&mut h, 1.0);
    h.get_by_label("Clear incoming 1").click();
    h.run_steps(3);
    assert_eq!(incoming_sent(&fake), [(0, None)]);
}

#[test]
fn an_outgoing_row_takes_a_found_machine_and_its_settings() {
    let (fake, mut h) = network(1280.0, 800.0);
    fake.edit(|s| {
        s.peers.push(PeerState {
            addr: SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 6981),
            device_name: "Desktop".into(),
            application: "VoiceMeeter".into(),
            host_name: "DESKTOP".into(),
            is_lan_router: false,
            rtt_ms: None,
            age_ms: 0,
        });
    });
    advance(&mut h, 1.0);
    h.get_by_label("Found machines for outgoing 1").click();
    h.run_steps(3);
    h.get_by_label("DESKTOP  (192.168.1.20)").click();
    h.run_steps(3);
    pause(&mut h);
    h.get_by_label("Send twice outgoing 1").click();
    h.run_steps(3);
    pause(&mut h);
    h.get_by_label("Format of outgoing 1").click();
    h.run_steps(3);
    h.get_by_label("Int24").click();
    h.run_steps(3);
    pause(&mut h);
    h.get_by_label("More settings of outgoing 1").click();
    h.run_steps(3);
    h.get_by_label("CS6 48").click();
    h.run_steps(3);
    press_key(&mut h, egui::Key::Escape);
    pause(&mut h);
    h.get_by_label("Outgoing 1 on").click();
    h.run_steps(3);

    let row = fake.snapshot_now().outgoing[0].stream.expect("a row");
    assert!(row.enabled);
    assert_eq!(row.config.peer_ipv4, [192, 168, 1, 20]);
    assert_eq!(row.config.port, 6981);
    assert!(row.config.duplicate);
    assert_eq!(row.config.dscp, 48);
    assert_eq!(
        row.config.codec,
        WireCodec::Pcm {
            data_type: VbanDataType::Int24
        }
    );
    assert_eq!(outgoing_sent(&fake).len(), 5);
}

#[test]
fn eight_rows_show_and_the_others_on_demand() {
    let (fake, mut h) = network(1280.0, 800.0);
    assert!(h.query_by_label("Incoming 8 on").is_some());
    assert!(h.query_by_label("Incoming 9 on").is_none());
    h.get_by_label("Show all incoming rows").click();
    h.run_steps(3);
    assert!(h.query_by_label("Incoming 16 on").is_some());
    assert!(h.query_by_label("Outgoing 9 on").is_none());
    h.get_by_label("Show fewer incoming rows").click();
    h.run_steps(3);
    assert!(h.query_by_label("Incoming 9 on").is_none());
    // A row in use further down is never hidden.
    fake.edit(|s| s.outgoing[11].stream = Some(mix_row(0)));
    advance(&mut h, 1.0);
    assert!(h.query_by_label("Outgoing 12 on").is_some());
    assert!(h.query_by_label("Outgoing 13 on").is_none());
}

#[test]
fn the_status_column_follows_the_counters() {
    let (fake, mut h) = network(1280.0, 800.0);
    fake.edit(|s| {
        s.incoming[0].stream = Some(desk_row(0));
        s.incoming[0].link = LinkState::Running;
        s.incoming[0].facts.channels = 2;
        s.incoming[0].facts.sample_rate = 48_000;
        s.incoming[0].facts.format = 1;
        s.incoming[0].facts.lost = 3;
        s.outgoing[0].stream = Some(mix_row(0));
        s.outgoing[0].link = LinkState::Running;
        s.outgoing[0].tx = Some(TxState {
            packets: 20,
            ..TxState::default()
        });
    });
    let mut meters = sample_meters();
    meters.lan_rx[0].last_packet_ms_ago = 2;
    meters.lan_rx[0].underruns = 1;
    fake.set_meters(meters);
    advance(&mut h, 1.0);
    advance(&mut h, 2.0);
    for label in [
        "Incoming 1 status: Receiving, lost 3, late 0, underruns 1",
        "Rate of incoming 1: 48 kHz",
        "Format of incoming 1: Int16",
        "Outgoing 1 status: Sending, packets 20, errors 0",
    ] {
        assert!(h.query_by_label(label).is_some(), "missing: {label}");
    }
}

#[test]
fn nothing_in_the_network_view_or_inspector_waits_for_an_apply_button() {
    let (fake, mut h) = network(1280.0, 800.0);
    fake.edit(|s| {
        s.incoming[0].stream = Some(desk_row(0));
        s.strips[0].network_in = Some(0);
        // ? Not the slide of the inspector: this test is about what is in it.
        s.ui.graphics = Some(GraphicsSettings {
            card_spring_physics: false,
            ..GraphicsSettings::RICH
        });
    });
    advance(&mut h, 1.0);
    assert!(h.query_all_by_label_contains("Apply").next().is_none());
    h.get_by_label("Strips").click();
    h.run_steps(3);
    h.get_by_label("Open inspector strip 1").click();
    h.run_steps(3);
    assert!(h.query_all_by_label_contains("Apply").next().is_none());
    assert!(h.query_by_label_contains("Sender address").is_none());
    h.get_by_label("Open network view from the inspector")
        .click();
    h.run_steps(3);
    assert_eq!(fake.snapshot_now().ui.layout, LayoutMode::Network);
}

#[test]
fn both_tables_fit_a_900_by_600_window() {
    let (fake, mut h) = network(900.0, 600.0);
    fake.edit(|s| {
        s.incoming[0].stream = Some(desk_row(0));
        s.outgoing[0].stream = Some(mix_row(0));
    });
    advance(&mut h, 1.0);
    for label in [
        "Clear incoming 1",
        "Clear outgoing 1",
        "More settings of outgoing 1",
        "Show all incoming rows",
    ] {
        let r = h.get_by_label(label).rect();
        assert!(r.right() <= 900.0, "{label} is cut off: {r:?}");
    }
}

#[test]
fn collapsed_columns_and_other_layouts_mark_network_streams() {
    let (fake, mut h) = expert_still();
    fake.edit(|s| {
        s.outgoing[0].stream = Some(mix_row(0));
        s.outgoing[0].link = LinkState::Running;
        s.incoming[0].stream = Some(desk_row(1));
        s.strips[1].network_in = Some(0);
    });
    advance(&mut h, 1.0);
    assert!(h.query_by_label("Open network view for bus 1").is_some());
    h.get_by_label("Collapse strip 2").click();
    h.run_steps(3);
    // The pillar keeps the mark.
    assert_eq!(
        h.get_by_label("Strip 2 column").rect().width(),
        PILLAR_W,
        "collapsed"
    );
    assert!(h.query_by_label("Open network view for strip 2").is_some());
    h.get_by_label("Matrix").click();
    h.run_steps(3);
    assert!(h.query_by_label("Bus 1 is sent over the network").is_some());
    h.get_by_label("Patchbay").click();
    h.run_steps(3);
    assert!(h.query_by_label("Bus 1 is sent over the network").is_some());
}

#[test]
fn a_stream_does_not_hide_a_failed_output_device() {
    let (fake, mut h) = expert();
    fake.edit(|s| {
        s.outgoing[0].stream = Some(mix_row(0));
        s.outgoing[0].link = LinkState::Running;
        s.buses[0].link = LinkState::Failed("device is gone".into());
    });
    advance(&mut h, 1.0);
    let failed = h.get_by_label("failed").rect();
    let net = h.get_by_label("Open network view for bus 1").rect();
    let column = h.get_by_label("Bus 1 column").rect();
    assert!(!failed.intersects(net), "{failed:?} {net:?}");
    assert!(
        column.contains_rect(failed) && column.contains_rect(net),
        "{column:?}"
    );
}

#[test]
fn the_receive_card_waits_for_a_sender() {
    let fake = FakeDaemon::new();
    let mut h = harness_sized(&fake, 1000.0, 900.0);
    let waiting = |h: &H| {
        h.get_by_label("Connect receive")
            .accesskit_node()
            .is_disabled()
            && h.query_by_label_contains("Waiting for a sender").is_some()
    };
    assert!(waiting(&h));
    // A sender that a row already receives is not offered, even while it is still listed.
    fake.edit(|s| {
        s.seen_senders.push(heard([127, 0, 0, 1], "Desk"));
        s.incoming[0].stream = Some(desk_row(0));
        s.incoming[0].link = LinkState::Running;
    });
    advance(&mut h, 3.0);
    assert!(waiting(&h));
    // Any other sender is.
    fake.edit(|s| s.seen_senders.push(heard([127, 0, 0, 1], "Laptop")));
    advance(&mut h, 6.0);
    assert!(!waiting(&h));
}

#[test]
fn quick_connect_makes_outgoing_rows_with_names_of_their_own() {
    let (fake, mut h) = expert();
    fake.edit(|s| {
        s.peers.push(PeerState {
            addr: SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 20), 6980),
            device_name: "Desktop".into(),
            application: "VoiceMeeter".into(),
            host_name: "DESKTOP".into(),
            is_lan_router: false,
            rtt_ms: None,
            age_ms: 0,
        });
    });
    advance(&mut h, 1.0);
    for k in 0..2 {
        pause(&mut h);
        h.get_by_label(&format!("Peers {}", crate::theme::icon::CARET_DOWN))
            .click();
        h.run_steps(3);
        h.get_by_label("DESKTOP  (192.168.1.20)").click();
        h.run_steps(3);
        advance(&mut h, 3.0 + f64::from(k));
    }
    let sent = outgoing_sent(&fake);
    assert_eq!(sent.len(), 2, "{sent:?}");
    let names: Vec<String> = sent
        .iter()
        .map(|(_, s)| s.unwrap().config.stream_name.as_str().to_owned())
        .collect();
    assert_eq!(names, ["Stream1", "Stream2"]);
    let buses: Vec<u8> = sent.iter().map(|(_, s)| s.unwrap().bus).collect();
    assert_ne!(buses[0], buses[1]);
}
// !SECTION: Network view

// SECTION: Columns: delete, add, fold, limiter, split
fn resets(fake: &FakeDaemon) -> Vec<Command> {
    fake.commands()
        .into_iter()
        .filter(|c| matches!(c, Command::ResetStrip { .. } | Command::ResetBus { .. }))
        .collect()
}

#[test]
fn deleting_a_free_strip_hides_it_and_plus_brings_back_a_fresh_one() {
    let (fake, mut h) = expert_still();
    h.get_by_label("Open inspector strip 3").click();
    h.run_steps(3);
    h.get_by_label("Delete strip 3").click();
    h.run_steps(4);
    assert!(matches!(
        resets(&fake).as_slice(),
        [Command::ResetStrip { strip: 2 }]
    ));
    assert!(h.query_by_label("Strip 3 column").is_none());
    assert!(h.query_by_label("Strip 4 column").is_some());
    assert!(
        h.state().view.drawer.is_none(),
        "its inspector closed with it"
    );

    h.get_by_label("Show another strip").click();
    h.run_steps(4);
    assert!(
        h.query_by_label("Strip 3 column").is_some(),
        "the hole is refilled"
    );
    assert!(
        h.query_by_label("Strip 5 column").is_none(),
        "no new column while a deleted one waits"
    );
    // One more "+" opens the next column.
    h.get_by_label("Show another strip").click();
    h.run_steps(4);
    assert!(h.query_by_label("Strip 5 column").is_some());
}

#[test]
fn a_strip_with_a_source_the_first_strip_and_the_first_bus_cannot_be_deleted() {
    let (fake, mut h) = expert_still();
    fake.edit(|s| s.strips[2].config.source = SourceEndpoint::LanIn(LanRxConfig::default()));
    advance(&mut h, 1.0);
    for (open, delete) in [
        ("Open inspector strip 1", "Delete strip 1"),
        ("Open inspector strip 3", "Delete strip 3"),
        ("Open inspector bus 1", "Delete bus 1"),
    ] {
        h.get_by_label(open).click();
        h.run_steps(3);
        h.get_by_label(delete).click();
        h.run_steps(4);
        assert!(resets(&fake).is_empty(), "{delete}: {:?}", resets(&fake));
        h.get_by_label(open).click();
        h.run_steps(3);
    }
    assert!(h.query_by_label("Strip 1 column").is_some());
    assert!(h.query_by_label("Strip 3 column").is_some());
    assert!(h.query_by_label("Bus 1 column").is_some());
}

#[test]
fn a_bus_in_use_is_not_deletable_until_its_route_is_off() {
    let (fake, mut h) = expert_still();
    fake.edit(|s| s.strips[0].config.sends[1].enabled = true);
    advance(&mut h, 1.0);
    h.get_by_label("Open inspector bus 2").click();
    h.run_steps(3);
    h.get_by_label("Delete bus 2").click();
    h.run_steps(4);
    assert!(resets(&fake).is_empty());

    fake.edit(|s| s.strips[0].config.sends[1].enabled = false);
    advance(&mut h, 2.0);
    h.get_by_label("Delete bus 2").click();
    h.run_steps(4);
    assert!(matches!(
        resets(&fake).as_slice(),
        [Command::ResetBus { bus: 1 }]
    ));
    assert!(h.query_by_label("Bus 2 column").is_none());
}

#[test]
fn a_hidden_strip_that_gets_a_source_shows_itself_again() {
    let (fake, mut h) = expert_still();
    h.get_by_label("Open inspector strip 3").click();
    h.run_steps(3);
    h.get_by_label("Delete strip 3").click();
    h.run_steps(4);
    assert!(h.query_by_label("Strip 3 column").is_none());
    fake.edit(|s| s.strips[2].config.source = SourceEndpoint::LanIn(LanRxConfig::default()));
    advance(&mut h, 1.0);
    assert!(h.query_by_label("Strip 3 column").is_some());
}

#[test]
fn deleted_columns_leave_the_matrix_too() {
    let (_fake, mut h) = expert_still();
    h.get_by_label("Open inspector strip 3").click();
    h.run_steps(3);
    h.get_by_label("Delete strip 3").click();
    h.run_steps(4);
    h.get_by_label("Matrix").click();
    h.run_steps(3);
    assert!(h.query_by_label("Route strip 2 to bus 1").is_some());
    assert!(h.query_by_label("Route strip 3 to bus 1").is_none());
    assert!(h.query_by_label("Route strip 4 to bus 1").is_some());
}

#[test]
fn fold_all_folds_every_column_and_unfold_all_opens_them() {
    let (_fake, mut h) = expert_still();
    h.get_by_label("Fold all strips and buses").click();
    h.run_steps(4);
    for name in [
        "Strip 1 column",
        "Strip 4 column",
        "Bus 1 column",
        "Bus 3 column",
    ] {
        assert_eq!(h.get_by_label(name).rect().width(), PILLAR_W, "{name}");
    }
    assert!(h.query_by_label("Fold all strips and buses").is_none());
    h.get_by_label("Unfold all strips and buses").click();
    h.run_steps(4);
    for name in [
        "Strip 1 column",
        "Strip 4 column",
        "Bus 1 column",
        "Bus 3 column",
    ] {
        assert_eq!(h.get_by_label(name).rect().width(), STRIP_W, "{name}");
    }
}

#[test]
fn a_tall_window_puts_the_buses_under_the_strips() {
    let fake = FakeDaemon::new();
    fake.edit(|s| s.ui.mode = UiMode::Expert);
    // ? Each row needs SPLIT_MIN_H (the meter row is at least as tall as the pad and the knobs).
    let h = harness_sized(&fake, 1200.0, 1300.0);
    let strip = h.get_by_label("Strip 1 column").rect();
    let bus = h.get_by_label("Bus 1 column").rect();
    assert!(bus.top() >= strip.bottom(), "{strip:?} {bus:?}");
    assert_eq!(bus.left(), strip.left());
    assert!(strip.height() >= crate::strips::SPLIT_MIN_H);

    // A short window keeps one row.
    let (_fake, h) = expert();
    let strip = h.get_by_label("Strip 1 column").rect();
    let bus = h.get_by_label("Bus 1 column").rect();
    assert!(bus.left() > strip.right(), "{strip:?} {bus:?}");
}

#[test]
fn a_deleted_bus_loses_its_routing_button_on_every_strip() {
    let (_fake, mut h) = expert_still();
    assert!(h.query_by_label("Route strip 1 to bus 3").is_some());
    h.get_by_label("Open inspector bus 3").click();
    // ? Long enough for the view to finish scrolling the drawer into reach.
    h.run_steps(20);
    h.get_by_label("Delete bus 3").click();
    h.run_steps(4);
    assert!(h.query_by_label("Bus 3 column").is_none());
    for strip in 1..=4 {
        assert!(
            h.query_by_label(&format!("Route strip {strip} to bus 3"))
                .is_none(),
            "strip {strip} still offers the deleted bus"
        );
        assert!(
            h.query_by_label(&format!("Route strip {strip} to bus 2"))
                .is_some()
        );
    }
}

#[test]
fn nothing_hangs_out_of_a_column_around_the_split_height() {
    // ? The split switches on at a height where each row is only just tall enough, so this is
    // ? where the content would overflow first. Walk the whole range around it.
    for h_px in (840..=1200).step_by(6) {
        let fake = FakeDaemon::new();
        fake.edit(|s| s.ui.mode = UiMode::Expert);
        let h = harness_sized(&fake, 1200.0, h_px as f32);
        for (column, inside) in [
            (
                "Strip 1 column",
                ["Mute strip 1", "Solo strip 1", "Strip 1 column"],
            ),
            (
                "Bus 1 column",
                ["Mute bus 1", "Record bus 1", "Bus 1 column"],
            ),
        ] {
            let col = h.get_by_label(column).rect();
            for label in inside {
                let r = h.get_by_label(label).rect();
                assert!(
                    r.bottom() <= col.bottom() + 0.5 && r.top() >= col.top() - 0.5,
                    "{label} {r:?} sticks out of {column} {col:?} at window height {h_px}"
                );
            }
        }
    }
}

#[test]
fn plus_scrolls_so_the_new_column_shows_and_plus_stays_at_the_right_edge() {
    for (w, h_px) in [(1200.0, 720.0), (1200.0, 1000.0)] {
        let fake = FakeDaemon::new();
        fake.edit(|s| s.ui.mode = UiMode::Expert);
        let mut h = harness_sized(&fake, w, h_px);
        for _ in 0..6 {
            h.get_by_label("Show another strip").click();
            h.run_steps(30);
        }
        let new = h.get_by_label("Strip 10 column").rect();
        let plus = h.get_by_label("Show another strip").rect();
        assert!(
            new.right() <= w && new.left() >= 0.0,
            "{new:?} at {w}x{h_px}"
        );
        assert!(
            plus.right() <= w && plus.right() > w - 60.0,
            "{plus:?} at {w}x{h_px}"
        );
        assert!(new.right() < plus.left(), "the column is left of \"+\"");
    }
}

#[test]
fn dragging_down_the_meter_sets_the_limiter_and_double_click_clears_it() {
    let (fake, mut h) = expert();
    assert_eq!(dsp_of(&fake, 0).limit_db, audio_types::LIMIT_OFF_DB);
    let m = h.get_by_label("Limiter strip 1").rect();
    let pad = 11.0;
    let y = m.top() + pad + 0.5 * (m.height() - 2.0 * pad);
    drag(
        &mut h,
        Pos2::new(m.center().x, m.top() + 2.0),
        Pos2::new(m.center().x, y),
    );
    let lim = dsp_of(&fake, 0).limit_db;
    let expect = crate::widgets::db_at(m, pad, y);
    assert!(
        lim < 0.0 && (lim - expect).abs() <= 3.0,
        "limiter {lim} dB, pointer at {expect} dB"
    );
    // Strip 2 is untouched.
    assert_eq!(dsp_of(&fake, 1).limit_db, audio_types::LIMIT_OFF_DB);

    let m = h.get_by_label("Limiter strip 1").rect();
    double_click(&mut h, m.center());
    assert_eq!(dsp_of(&fake, 0).limit_db, audio_types::LIMIT_OFF_DB);
}

#[test]
fn a_limiter_can_be_typed_with_a_right_click() {
    let (fake, mut h) = expert();
    let at = h.get_by_label("Limiter strip 1").rect().center();
    secondary_click(&mut h, at);
    type_and_enter(&mut h, "-8");
    assert_eq!(dsp_of(&fake, 0).limit_db, -8.0);
    // 12 means off.
    pause(&mut h);
    let at = h.get_by_label("Limiter strip 1").rect().center();
    secondary_click(&mut h, at);
    type_and_enter(&mut h, "12");
    assert_eq!(dsp_of(&fake, 0).limit_db, audio_types::LIMIT_OFF_DB);
}

#[test]
fn the_inspector_limiter_checkbox_switches_it_on_at_minus_six() {
    let (fake, mut h) = expert();
    h.get_by_label("Open inspector strip 1").click();
    h.run_steps(3);
    h.get_by_label("Limiter on strip 1").click();
    h.run_steps(3);
    assert_eq!(dsp_of(&fake, 0).limit_db, -6.0);
    h.get_by_label("Limiter on strip 1").click();
    h.run_steps(3);
    assert_eq!(dsp_of(&fake, 0).limit_db, audio_types::LIMIT_OFF_DB);
}

#[test]
fn the_tone_knobs_cover_the_equaliser_until_they_are_reset() {
    let fake = FakeDaemon::new();
    fake.edit(|s| {
        s.ui.mode = UiMode::Expert;
        s.strips[0].config.dsp.eq[5].enabled = true;
        s.strips[0].config.dsp.tone[0].enabled = true;
        s.strips[0].config.dsp.tone[0].gain_db = 4.0;
    });
    let mut h = harness_sized(&fake, 1280.0, 800.0);
    h.get_by_label("EQ strip 1").click_secondary();
    h.run_steps(3);
    assert!(h.query_by_label("Use the 12 bands strip 1").is_some());
    h.get_by_label("Use the 12 bands strip 1").click();
    h.run_steps(4);
    let dsp = dsp_of(&fake, 0);
    assert!(!audio_types::tone_in_use(&dsp.tone), "{:?}", dsp.tone);
    assert!(dsp.eq[5].enabled, "the 12 bands came back as they were");
    assert!(h.query_by_label("Use the 12 bands strip 1").is_none());
}
// !SECTION: Columns: delete, add, fold, limiter, split

// SECTION: Pixel-exact scrolling
/// Every vertex of the last frame, in device pixels, one list per mesh.
fn device_vertices(h: &H) -> Vec<Vec<Pos2>> {
    let ppp = h.ctx.pixels_per_point();
    h.ctx
        .tessellate(h.output().shapes.clone(), ppp)
        .into_iter()
        .filter_map(|p| match p.primitive {
            egui::epaint::Primitive::Mesh(m) => {
                Some(m.vertices.iter().map(|v| v.pos * ppp).collect())
            }
            _ => None,
        })
        .collect()
}

/// The Network view, with a daemon that has streams, at a window height and display scale, drawn
/// until it settles.
fn network_at(height: f32, ppp: f32) -> H {
    let (fake, mut h) = network(1100.0, height);
    fake.edit(|s| {
        s.incoming[0].stream = Some(desk_row(0));
        s.strips[0].network_in = Some(0);
        s.outgoing[0].stream = Some(mix_row(0));
    });
    h.ctx.set_pixels_per_point(ppp);
    advance(&mut h, 1.0);
    h.run_steps(30);
    h
}

/// Scrolls the console sideways with the wheel and says how many vertices moved by something
/// other than the one whole-pixel shift all the scrolled content shares: (stray, moved, scroll).
fn strays_after_scrolling(ppp: f32, wheel: f32) -> (usize, usize, f32) {
    let fake = FakeDaemon::new();
    fake.edit(|s| s.ui.mode = UiMode::Expert);
    let mut h = harness_sized(&fake, 900.0, 600.0);
    h.ctx.set_pixels_per_point(ppp);
    // Long enough for the layout to settle after the change of scale.
    h.run_steps(30);
    let before = device_vertices(&h);
    pointer(&mut h, Event::PointerMoved(Pos2::new(400.0, 300.0)));
    pointer(
        &mut h,
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(-wheel, 0.0),
            modifiers: Modifiers::NONE,
        },
    );
    h.run_steps(60);
    let after = device_vertices(&h);
    let mut stray = 0;
    let mut shifts = Vec::new();
    for (a, b) in before.iter().zip(&after) {
        if a.len() != b.len() {
            continue;
        }
        for (p, q) in a.iter().zip(b) {
            let d = *q - *p;
            if d.length() > 1e-3 {
                shifts.push(d);
            }
        }
    }
    // The shift most vertices share is the scroll; anything else that moved is a stray.
    let scroll = shifts
        .iter()
        .fold(std::collections::BTreeMap::new(), |mut m, d| {
            *m.entry((d.x * 20.0).round() as i64).or_insert(0usize) += 1;
            m
        })
        .into_iter()
        .max_by_key(|(_, n)| *n)
        .map_or(0.0, |(k, _)| k as f32 / 20.0);
    for d in &shifts {
        if (d.x - scroll).abs() > 0.06 || d.y.abs() > 0.06 {
            stray += 1;
        }
    }
    (stray, shifts.len(), scroll)
}

#[test]
fn scrolling_sideways_moves_everything_by_the_same_whole_number_of_pixels() {
    for ppp in [1.0, 1.25, 1.5] {
        let (stray, moved, scroll) = strays_after_scrolling(ppp, 37.0);
        assert!(
            moved > 100,
            "ppp {ppp}: the content did not scroll ({moved})"
        );
        assert!(
            (scroll - scroll.round()).abs() < 0.05,
            "ppp {ppp}: scrolled by {scroll} device pixels, not a whole number"
        );
        // ? The scroll bar's thumb moves by its own ratio (36 vertices) and a small animated
        // ? widget by a pixel or two; before the bias in `ShowSnapped` a thousand more text
        // ? vertices landed one pixel off at 125 %.
        assert!(
            stray <= 140,
            "ppp {ppp}: {stray} of {moved} vertices moved differently"
        );
    }
}

/// A wide horizontal scroll area at scale `ppp`, and the offset it ended every frame with.
fn scroll_probe(
    ppp: f32,
) -> (
    Harness<'static, ()>,
    std::rc::Rc<std::cell::RefCell<Vec<f32>>>,
) {
    use crate::widgets::ShowSnapped as _;
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = seen.clone();
    let mut h = Harness::builder()
        .with_size(vec2(400.0, 200.0))
        .build_ui(move |ui| {
            let out = egui::ScrollArea::horizontal()
                .auto_shrink(false)
                .show_snapped(ui, |ui| {
                    ui.set_width(1500.0);
                    ui.label("content");
                });
            log.borrow_mut().push(out.state.offset.x);
        });
    h.ctx.set_pixels_per_point(ppp);
    h.run_steps(10);
    (h, seen)
}

#[test]
fn the_far_end_of_a_scroll_area_is_on_a_whole_pixel_too() {
    use crate::widgets::ShowSnapped as _;
    for ppp in [1.0_f32, 1.25, 1.5] {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(0.0_f32));
        let log = seen.clone();
        let mut h = Harness::builder()
            .with_size(vec2(400.0, 200.0))
            .build_ui(move |ui| {
                let out = egui::ScrollArea::horizontal()
                    .auto_shrink(false)
                    .show_snapped(ui, |ui| {
                        // ? A width that is not a whole number of pixels, as real content has.
                        ui.set_width(1500.37);
                        ui.label("content");
                    });
                *log.borrow_mut() = out.state.offset.x;
            });
        h.ctx.set_pixels_per_point(ppp);
        h.run_steps(4);
        let pos = Pos2::new(100.0, 60.0);
        poke(&mut h, Event::PointerMoved(pos));
        for _ in 0..60 {
            poke(
                &mut h,
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(-300.0, 0.0),
                    modifiers: Modifiers::NONE,
                },
            );
        }
        h.run_steps(10);
        let px = *seen.borrow() * ppp;
        let frac = px - px.floor();
        assert!(
            frac < 1e-3 || (frac - 0.25).abs() < 1e-3,
            "at {ppp}x the far end sits at {px} device pixels"
        );
        assert!(px > 100.0, "at {ppp}x the view did not scroll ({px})");
    }
}

/// `pointer` for a harness that has no app in it.
fn poke(h: &mut Harness<'static, ()>, event: Event) {
    h.input_mut().events.push(event);
    h.step();
}

#[test]
fn a_held_scroll_bar_does_not_make_the_view_jump_back_and_forth() {
    for ppp in [1.0, 1.25, 1.5] {
        let (mut h, seen) = scroll_probe(ppp);
        // The bar runs along the bottom edge; its handle starts at the left.
        // ? A bigger scale means fewer points on the same pixels, so the edge is asked for.
        let grab = Pos2::new(30.0, h.ctx.screen_rect().bottom() - 6.0);
        poke(&mut h, Event::PointerMoved(grab));
        poke(
            &mut h,
            Event::PointerButton {
                pos: grab,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        );
        for k in 1..=8 {
            poke(
                &mut h,
                Event::PointerMoved(grab + vec2(11.3 * k as f32, 0.0)),
            );
        }
        seen.borrow_mut().clear();
        // The hand rests: the mouse button stays down and the pointer does not move.
        h.run_steps(30);
        let held = seen.borrow().clone();
        assert!(
            held[0] > 20.0,
            "ppp {ppp}: the bar did not scroll ({held:?})"
        );
        assert!(
            held.iter().all(|v| *v == held[0]),
            "ppp {ppp}: the view moved with the pointer held still: {held:?}"
        );
    }
}

#[test]
fn a_wheel_step_scrolls_one_way_only() {
    for ppp in [1.0, 1.25, 1.5] {
        let (mut h, seen) = scroll_probe(ppp);
        poke(&mut h, Event::PointerMoved(Pos2::new(200.0, 100.0)));
        seen.borrow_mut().clear();
        for _ in 0..3 {
            poke(
                &mut h,
                Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: vec2(-7.3, 0.0),
                    modifiers: Modifiers::NONE,
                },
            );
        }
        h.run_steps(30);
        let offsets = seen.borrow().clone();
        assert!(
            offsets.windows(2).all(|w| w[1] >= w[0]),
            "ppp {ppp}: the view went back: {offsets:?}"
        );
        let end = *offsets.last().unwrap();
        assert!((end - 21.9).abs() < 1.0, "ppp {ppp}: ended at {end}");
    }
}
// !SECTION: Pixel-exact scrolling
