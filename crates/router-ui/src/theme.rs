//! Colours and the global egui style. Every screen takes its colours from here, so the console,
//! the patchbay, the popups and the Network and EQ screens look like one program.

use audio_types::EQ_BANDS;
use egui::{Color32, CornerRadius, Stroke, Theme, Vec2};

// SECTION: Surfaces and text
/// Window background behind the panels.
pub const BG: Color32 = Color32::from_rgb(19, 23, 30);
/// An input strip's column.
pub const STRIP_BG: Color32 = Color32::from_rgb(33, 42, 54);
/// A bus column: a touch more violet, so outputs read apart from inputs.
pub const BUS_BG: Color32 = Color32::from_rgb(42, 41, 60);
/// A recessed area inside a column (position pad, meter well, knob dial).
pub const INSET: Color32 = Color32::from_rgb(17, 22, 30);
/// Resting button or control surface.
pub const RAISED: Color32 = Color32::from_rgb(52, 64, 80);
pub const RAISED_HOVER: Color32 = Color32::from_rgb(66, 81, 100);
pub const OUTLINE: Color32 = Color32::from_rgb(70, 86, 106);
pub const GRID: Color32 = Color32::from_rgb(44, 55, 70);
pub const TEXT: Color32 = Color32::from_rgb(222, 230, 238);
pub const TEXT_WEAK: Color32 = Color32::from_rgb(138, 154, 172);
/// Captions, counters and the status line.
pub const SMALL_TEXT: f32 = 10.5;
// !SECTION: Surfaces and text

// SECTION: Meaning
/// Values and selection (knob arcs, the pad's dot).
pub const ACCENT: Color32 = Color32::from_rgb(92, 190, 232);
/// A send that is on.
pub const ROUTE_ON: Color32 = Color32::from_rgb(38, 138, 98);
pub const MUTE: Color32 = Color32::from_rgb(196, 62, 54);
pub const SOLO: Color32 = Color32::from_rgb(222, 176, 40);
pub const RECORD: Color32 = Color32::from_rgb(206, 52, 76);
/// The Mono button while it is on (mono or swapped).
pub const MONO: Color32 = Color32::from_rgb(88, 118, 214);
/// The mark on a meter that shows where the fader is.
pub const GAIN_MARK: Color32 = Color32::from_rgb(250, 190, 70);
/// The limiter's ceiling line on a strip's meter.
pub const LIMIT_MARK: Color32 = Color32::from_rgb(236, 120, 190);
pub const OK: Color32 = Color32::from_rgb(80, 205, 125);
pub const BAD: Color32 = Color32::from_rgb(240, 115, 95);
/// Fader fill up to 0 dB, and above it.
pub const FADER_FILL: Color32 = Color32::from_rgb(78, 170, 140);
pub const FADER_HOT: Color32 = Color32::from_rgb(222, 108, 76);
// !SECTION: Meaning

// SECTION: Equaliser
/// The graph is darker than any other surface, so curves and nodes stand out.
pub const GRAPH_BG: Color32 = Color32::from_rgb(11, 15, 22);
pub const GRAPH_GRID: Color32 = Color32::from_rgb(27, 35, 47);
pub const GRAPH_GRID_MAJOR: Color32 = Color32::from_rgb(45, 57, 73);
pub const GRAPH_ZERO: Color32 = Color32::from_rgb(92, 108, 128);
/// The live spectrum behind the curves.
pub const SPECTRUM: Color32 = Color32::from_rgb(70, 156, 190);
/// The summed response.
pub const CURVE: Color32 = Color32::from_rgb(238, 245, 255);
/// The summed response as dynamic bands are shaping it right now.
pub const CURVE_LIVE: Color32 = Color32::from_rgb(132, 226, 255);
/// One colour per EQ slot, for its node, its curve and its card.
pub const BAND: [Color32; EQ_BANDS] = [
    Color32::from_rgb(255, 138, 101),
    Color32::from_rgb(255, 200, 82),
    Color32::from_rgb(180, 224, 100),
    Color32::from_rgb(88, 220, 156),
    Color32::from_rgb(76, 212, 224),
    Color32::from_rgb(96, 176, 255),
    Color32::from_rgb(142, 154, 255),
    Color32::from_rgb(190, 142, 255),
    Color32::from_rgb(236, 134, 230),
    Color32::from_rgb(255, 126, 172),
    Color32::from_rgb(240, 108, 108),
    Color32::from_rgb(218, 198, 156),
];
// !SECTION: Equaliser

// SECTION: Meter zones
/// Meter tiles are coloured by their height: blue below this...
pub const METER_GREEN_FROM_DB: f32 = -24.0;
/// ...green up to this, red above.
pub const METER_RED_ABOVE_DB: f32 = -6.0;
pub const METER_BLUE: Color32 = Color32::from_rgb(64, 138, 232);
pub const METER_GREEN: Color32 = Color32::from_rgb(66, 206, 108);
pub const METER_RED: Color32 = Color32::from_rgb(238, 68, 58);

/// The colour of the meter at a height of `db`.
pub fn zone_color(db: f32) -> Color32 {
    if db >= METER_RED_ABOVE_DB {
        METER_RED
    } else if db >= METER_GREEN_FROM_DB {
        METER_GREEN
    } else {
        METER_BLUE
    }
}
// !SECTION: Meter zones

/// Icons: `icon::GEAR` and friends are one-character strings, drawn by the Phosphor font that
/// `apply` adds, so they go into any `Button::new` / `RichText` like text.
pub use egui_phosphor::fill as icon;

const LINE_FAMILY: &str = "phosphor-line";

/// The plain outline X for close and clear buttons (the filled one sits in a square).
pub fn close_x() -> egui::RichText {
    egui::RichText::new(egui_phosphor::regular::X)
        .family(egui::FontFamily::Name(LINE_FAMILY.into()))
}

/// Make the whole application dark, with the palette above.
pub fn apply(ctx: &egui::Context) {
    // ? The built-in fonts plus Phosphor as the first fallback. The icons live in the Private Use
    // ? Area, so no letter of the other fonts is ever drawn from it.
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Fill);
    // ? The Fill weight draws X inside a solid square, which reads as a different button. The
    // ? close buttons use the outline weight instead, as its own named family.
    fonts.font_data.insert(
        LINE_FAMILY.into(),
        egui_phosphor::Variant::Regular.font_data().into(),
    );
    fonts.families.insert(
        egui::FontFamily::Name(LINE_FAMILY.into()),
        vec![LINE_FAMILY.into()],
    );
    ctx.set_fonts(fonts);
    // ? The screens paint their own dark surfaces. Following a light system theme would put dark
    // ? text on them, so the theme is fixed instead of following the system.
    ctx.set_theme(Theme::Dark);
    ctx.style_mut_of(Theme::Dark, |s| {
        s.spacing.item_spacing = Vec2::new(6.0, 4.0);
        // ? Floating bars lie over the content and take no room (`floating_allocated_width` 0). A
        // ? solid bar, which appears only when the content overflows, narrowed or shortened every
        // ? view by its width at that moment, and everything right-aligned, centred or sized by
        // ? a share of the width moved by fractions of a pixel. Now nothing is resized.
        s.spacing.scroll = egui::style::ScrollStyle::floating();
        // egui's 9 pt "small" is hard to read, and captions and counters use it.
        if let Some(font) = s.text_styles.get_mut(&egui::TextStyle::Small) {
            font.size = SMALL_TEXT;
        }
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = Color32::from_rgb(30, 38, 50);
        v.window_stroke = Stroke::new(1.0_f32, OUTLINE);
        v.extreme_bg_color = INSET;
        v.faint_bg_color = STRIP_BG;
        v.selection.bg_fill = Color32::from_rgb(44, 112, 160);
        v.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
        let radius = CornerRadius::same(4);
        let w = &mut v.widgets;
        w.noninteractive.fg_stroke.color = TEXT;
        w.noninteractive.bg_stroke.color = GRID;
        w.inactive.bg_fill = RAISED;
        w.inactive.weak_bg_fill = RAISED;
        w.inactive.fg_stroke.color = TEXT;
        w.hovered.bg_fill = RAISED_HOVER;
        w.hovered.weak_bg_fill = RAISED_HOVER;
        w.hovered.fg_stroke.color = Color32::WHITE;
        w.active.bg_fill = RAISED_HOVER;
        w.active.weak_bg_fill = RAISED_HOVER;
        w.open.weak_bg_fill = RAISED_HOVER;
        for state in [
            &mut w.noninteractive,
            &mut w.inactive,
            &mut w.hovered,
            &mut w.active,
            &mut w.open,
        ] {
            state.corner_radius = radius;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_zones_change_at_minus_24_and_minus_6() {
        assert_eq!(zone_color(-60.0), METER_BLUE);
        assert_eq!(zone_color(-24.1), METER_BLUE);
        assert_eq!(zone_color(-24.0), METER_GREEN);
        assert_eq!(zone_color(-6.1), METER_GREEN);
        assert_eq!(zone_color(-6.0), METER_RED);
        assert_eq!(zone_color(12.0), METER_RED);
    }
}
