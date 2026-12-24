//! The behaviour every adjustable control shares, so a fader, a knob, a slider, the position pad,
//! a matrix cell (and later an EQ node) all answer the mouse the same way:
//!
//! * a **primary** drag moves the value *from where it was*: pressing or clicking never jumps it;
//! * **double-click** = the default value;
//! * **right-click** = type a number, in a small panel inside the window (never an OS window);
//! * drawing a control never writes a value back, even when it is outside the control's range.
//!
//! Pieces: [`Spec`] (range, default, wording), [`adjust`] (drag, double-click, arrow keys),
//! [`popup`] (the in-window panel), [`text_box`] / [`number_box`] (apply on Enter or when the box
//! is left), and the horizontal slider [`hslider`] / [`param`].

use crate::theme;
use egui::{
    Align, Align2, Area, Button, Color32, Context, CornerRadius, Event, FontId, Frame, Id, Key,
    Layout, Order, PointerButton, Pos2, Rect, Response, RichText, Sense, Stroke, TextEdit, Ui,
    UiBuilder, Vec2, WidgetInfo, WidgetType,
    text::{CCursor, CCursorRange},
    vec2,
};

// SECTION: A double-click on one thing
// ? `Response::double_clicked` is not used for resets. egui counts any two clicks within 0.3 s,
// ? wherever they were, so clicking one control and then quickly another would reset the second.
// ? And after any click in the last 0.6 s it reports a triple click instead, so a real
// ? double-click does nothing. The clicks are therefore counted here.

/// Further than this between press and release is a drag, not a click (egui's own limit).
const CLICK_SLOP: f32 = 6.0;

/// The two clicks of a double-click are at most this far apart.
const DOUBLE_SLOP: f32 = 12.0;

#[derive(Clone, Copy, Debug, Default)]
struct Clicks {
    /// Where the primary button is held down.
    down: Option<Pos2>,
    /// A click that a second one could still pair with.
    first: Option<(Pos2, f64)>,
    /// Set for the one frame in which a double-click completed: where its first click was.
    double: Option<Pos2>,
}

fn clicks_id() -> Id {
    Id::new("primary-clicks")
}

/// Call once per frame, before any control is drawn.
pub fn note_clicks(ctx: &Context) {
    let delay = ctx.options(|o| o.input_options.max_double_click_delay);
    let (now, buttons) = ctx.input(|i| {
        let buttons: Vec<(Pos2, bool)> = i
            .events
            .iter()
            .filter_map(|e| match e {
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    ..
                } => Some((*pos, *pressed)),
                _ => None,
            })
            .collect();
        (i.time, buttons)
    });
    ctx.data_mut(|d| {
        let c = d.get_temp_mut_or_default::<Clicks>(clicks_id());
        c.double = None;
        for (pos, pressed) in buttons {
            if pressed {
                c.down = Some(pos);
                continue;
            }
            if c.down.take().is_none_or(|at| at.distance(pos) > CLICK_SLOP) {
                c.first = None;
                continue;
            }
            match c.first.take() {
                // The pair is used up: a third click starts over.
                Some((at, then)) if now - then <= delay && at.distance(pos) <= DOUBLE_SLOP => {
                    c.double = Some(at);
                }
                _ => c.first = Some((pos, now)),
            }
        }
    });
}

/// True when this widget was just double-clicked, both clicks on it.
pub fn double_clicked(r: &Response) -> bool {
    let first = r.ctx.data(|d| d.get_temp::<Clicks>(clicks_id()));
    r.clicked()
        && first
            .and_then(|c| c.double)
            .is_some_and(|p| r.rect.expand(2.0).contains(p))
}
// !SECTION: A double-click on one thing

// SECTION: Spec
/// Range, default and wording of one adjustable number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spec {
    pub min: f32,
    pub max: f32,
    pub default: f32,
    /// Travel is logarithmic (frequencies, times, ratios). `min` must then be above zero.
    pub log: bool,
    pub unit: &'static str,
    /// Digits after the point; dragged values are rounded to this.
    pub decimals: usize,
}

impl Spec {
    pub const fn new(
        min: f32,
        max: f32,
        default: f32,
        unit: &'static str,
        decimals: usize,
    ) -> Self {
        Self {
            min,
            max,
            default,
            log: false,
            unit,
            decimals,
        }
    }

    pub const fn logarithmic(self) -> Self {
        Self { log: true, ..self }
    }

    pub fn clamp(&self, v: f32) -> f32 {
        if v.is_nan() {
            self.default
        } else {
            v.clamp(self.min, self.max)
        }
    }

    /// Where `v` sits on the control, 0..=1.
    pub fn to_pos(&self, v: f32) -> f32 {
        let v = self.clamp(v);
        let t = if self.log {
            (v / self.min).ln() / (self.max / self.min).ln()
        } else {
            (v - self.min) / (self.max - self.min)
        };
        t.clamp(0.0, 1.0)
    }

    pub fn to_value(&self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        let v = if self.log {
            self.min * (self.max / self.min).powf(t)
        } else {
            self.min + t * (self.max - self.min)
        };
        self.clamp(v)
    }

    pub fn round(&self, v: f32) -> f32 {
        let k = 10f32.powi(self.decimals as i32);
        // ? `+ 0.0` turns a rounded "-0.0" into "0.0", which would otherwise be printed with a sign.
        self.clamp((v * k).round() / k + 0.0)
    }

    /// The bare number, as the edit box shows it.
    pub fn number(&self, v: f32) -> String {
        format!("{v:.*}", self.decimals)
    }

    /// The number with its unit.
    pub fn text(&self, v: f32) -> String {
        if self.unit.is_empty() {
            self.number(v)
        } else {
            format!("{} {}", self.number(v), self.unit)
        }
    }

    /// Read what a person typed: "-6", "-6.5 dB", "1,5k", "off", "-inf". The result is limited to
    /// the range. `None` for anything that is not a number.
    pub fn parse(&self, text: &str) -> Option<f32> {
        let mut s = text.trim().to_ascii_lowercase().replace(',', ".");
        let unit = self.unit.to_ascii_lowercase();
        if !unit.is_empty() {
            if let Some(head) = s.strip_suffix(&unit) {
                s = head.trim_end().to_owned();
            }
        }
        match s.as_str() {
            "off" | "-inf" => return Some(self.min),
            "inf" | "+inf" => return Some(self.max),
            _ => {}
        }
        let (s, scale) = match s.strip_suffix('k') {
            Some(head) => (head.trim_end(), 1000.0),
            None => (s.as_str(), 1.0),
        };
        let v: f32 = s.parse().ok()?;
        let v = v * scale;
        v.is_finite().then(|| self.clamp(v))
    }
}
// !SECTION: Spec

// SECTION: Dragging, double-click, arrows
/// Which arrow keys move a focused control.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keys {
    All,
    Horizontal,
    Vertical,
}

/// Where a drag started: the value then (as a travel position) and the pointer.
#[derive(Clone, Copy, Debug)]
struct Anchor {
    pos: f32,
    at: Pos2,
    fine: bool,
    moved: bool,
}

/// Handle the shared gestures of `response` for one number. `travel` is how many points of
/// movement cover the whole range: `vec2(200.0, 0.0)` is a horizontal control, `vec2(0.0, 200.0)`
/// a vertical one (up = more). Shift drags ten times finer. Returns true when `value` changed
/// (and marks the response as changed).
pub fn adjust(
    ui: &Ui,
    response: &mut Response,
    value: &mut f32,
    spec: &Spec,
    travel: Vec2,
    keys: Keys,
) -> bool {
    let mut new = None;

    // ? `dragged()` is true for any button; only the primary one may move a level.
    if response.dragged_by(PointerButton::Primary) {
        if let Some(p) = response.interact_pointer_pos() {
            // ? One anchor per axis: the position pad calls this twice for the same widget.
            let id = response.id.with(("drag-anchor", travel.x > 0.0));
            let fine = ui.input(|i| i.modifiers.shift);
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(p);
            let fresh = Anchor {
                pos: spec.to_pos(*value),
                at: origin,
                fine,
                moved: false,
            };
            let mut anchor = if response.drag_started_by(PointerButton::Primary) {
                fresh
            } else {
                ui.data(|d| d.get_temp::<Anchor>(id)).unwrap_or(fresh)
            };
            if anchor.fine != fine {
                // ? Re-anchor where we are, or pressing Shift mid-drag would make the value leap.
                anchor = Anchor { at: p, ..fresh };
            }
            let d = p - anchor.at;
            let mut along = 0.0;
            if travel.x > 0.0 {
                along += d.x / travel.x;
            }
            if travel.y > 0.0 {
                along -= d.y / travel.y;
            }
            anchor.moved |= along != 0.0;
            if anchor.moved {
                let step = if fine { 0.1 } else { 1.0 };
                new = Some(spec.round(spec.to_value(anchor.pos + along * step)));
            }
            ui.data_mut(|d| d.insert_temp(id, anchor));
        }
    }

    if double_clicked(response) {
        new = Some(spec.default);
    }

    if response.has_focus() {
        let (h, v) = (keys != Keys::Vertical, keys != Keys::Horizontal);
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    horizontal_arrows: h,
                    vertical_arrows: v,
                    ..Default::default()
                },
            );
        });
        let steps = ui.input(|i| {
            let n = |k| i.num_presses(k) as i32;
            let mut s = 0;
            if h {
                s += n(Key::ArrowRight) - n(Key::ArrowLeft);
            }
            if v {
                s += n(Key::ArrowUp) - n(Key::ArrowDown);
            }
            s
        });
        if steps != 0 {
            let t = spec.to_pos(*value) + steps as f32 * 0.01;
            new = Some(spec.round(spec.to_value(t)));
        }
    }

    match new {
        Some(n) if n != *value => {
            *value = n;
            response.mark_changed();
            true
        }
        _ => false,
    }
}

/// Reserve `size` and make it a click-and-drag control whose id comes from its accessible name.
// ? Not egui's automatic id: that one depends on how many widgets came before, so a popup or a
// ? drag would be lost whenever something appeared above the control.
pub fn control_area(ui: &mut Ui, name: &str, size: Vec2) -> (Rect, Response) {
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let response = ui.interact(rect, Id::new(("control", name)), Sense::click_and_drag());
    (rect, response)
}
// !SECTION: Dragging, double-click, arrows

// SECTION: The popup
/// The one popup that may be open, remembered by egui between frames.
#[derive(Clone, Copy, Debug)]
struct Open {
    owner: Id,
    /// The newest pass in which the owner was drawn.
    seen: u64,
    opened: u64,
    rect: Rect,
    /// Where the popup was first put.
    // ? Kept: the owner can move while the popup is used (an EQ node follows the frequency typed
    // ? into its own popup), and a popup that follows it would jump away from the pointer.
    at: Option<Pos2>,
}

fn popup_key() -> Id {
    Id::new("retae-popup")
}

/// What the content of a popup is told, and may ask for.
#[derive(Clone, Copy, Debug, Default)]
pub struct PopupState {
    /// First frame: put the cursor in the first box.
    pub just_opened: bool,
    /// The popup closes after this frame because of a click elsewhere: apply what was typed.
    pub closing: bool,
    /// Set by the content to close the popup.
    pub close: bool,
}

impl PopupState {
    /// Options for the first number box of the popup.
    pub fn first_box(&self) -> BoxOpts {
        BoxOpts {
            grab_focus: self.just_opened,
            commit_now: self.closing,
        }
    }

    /// Options for any further box.
    pub fn more_box(&self) -> BoxOpts {
        BoxOpts {
            grab_focus: false,
            commit_now: self.closing,
        }
    }
}

/// Open the popup of `owner` as if it had been right-clicked.
pub fn open_popup(ctx: &egui::Context, owner: Id) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        d.insert_temp(
            popup_key(),
            Open {
                owner,
                seen: pass,
                opened: pass,
                rect: Rect::NOTHING,
                at: None,
            },
        );
    });
}

pub fn close_popup(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<Open>(popup_key()));
}

/// The popup of `owner`: a right-click on `owner` opens it, Escape, its close button or a press
/// outside closes it. `add` draws the content. Call this every frame right after the control.
pub fn popup(
    ui: &Ui,
    owner: &Response,
    title: &str,
    width: f32,
    add: impl FnOnce(&mut Ui, &mut PopupState),
) {
    let ctx = ui.ctx().clone();
    if owner.secondary_clicked() {
        open_popup(&ctx, owner.id);
    }
    let Some(mut open) = ctx.data(|d| d.get_temp::<Open>(popup_key())) else {
        return;
    };
    if open.owner != owner.id {
        return;
    }
    let pass = ctx.cumulative_pass_nr();
    // The owner was away (another view): the popup does not come back by itself.
    if open.seen + 2 < pass {
        close_popup(&ctx);
        return;
    }
    open.seen = pass;
    let just_opened = open.opened == pass;
    let outside = !just_opened
        && ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !open.rect.contains(p))
        });
    let mut state = PopupState {
        just_opened,
        closing: outside,
        close: false,
    };

    // Beside the control: to the right if it fits, otherwise to the left.
    let at = *open.at.get_or_insert_with(|| {
        let anchor = owner.rect;
        let outer = width + 20.0;
        let x = if anchor.right() + 6.0 + outer <= ctx.screen_rect().right() {
            anchor.right() + 6.0
        } else {
            anchor.left() - 6.0 - outer
        };
        Pos2::new(x, anchor.top())
    });
    let shown = Area::new(popup_key().with(owner.id))
        .order(Order::Foreground)
        .fixed_pos(at)
        .constrain(true)
        .show(&ctx, |ui| {
            Frame::popup(ui.style()).inner_margin(9.0).show(ui, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(title).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let x = ui.add(Button::new(crate::theme::close_x()).small().frame(false));
                        crate::widgets::name(&x, WidgetType::Button, "Close popup");
                        state.close |= x.clicked();
                    });
                });
                ui.add_space(2.0);
                add(ui, &mut state);
            });
        });
    open.rect = shown.response.rect;

    if outside || state.close || ctx.input(|i| i.key_pressed(Key::Escape)) {
        close_popup(&ctx);
    } else {
        ctx.data_mut(|d| d.insert_temp(popup_key(), open));
    }
}

/// The plain "type a number" popup of a control: Enter applies and closes.
pub fn type_on_right_click(
    ui: &Ui,
    owner: &mut Response,
    name: &str,
    title: &str,
    value: &mut f32,
    spec: &Spec,
) -> bool {
    let mut typed = None;
    popup(ui, owner, title, 130.0, |ui, p| {
        ui.horizontal(|ui| {
            let r = number_box(ui, &format!("Value of {name}"), *value, spec, p.first_box());
            ui.label(spec.unit);
            typed = r.value;
            p.close |= r.entered;
        });
        crate::widgets::caption(ui, &format!("{} to {}", spec.min, spec.max));
    });
    match typed {
        Some(v) if v != *value => {
            *value = v;
            owner.mark_changed();
            true
        }
        _ => false,
    }
}
// !SECTION: The popup

// SECTION: Boxes
#[derive(Clone, Copy, Debug, Default)]
pub struct BoxOpts {
    /// Take the keyboard (once) with the whole text selected.
    pub grab_focus: bool,
    /// Apply what was typed now, even though the box still has the keyboard.
    pub commit_now: bool,
}

#[derive(Clone, Debug, Default)]
struct BoxState {
    text: String,
    dirty: bool,
    focused: bool,
    /// The box was just entered: its whole text is being selected.
    selecting: bool,
    /// The newest pass in which the box was drawn.
    seen: u64,
}

/// How a text box looks and what it accepts, beyond its width.
#[derive(Clone, Copy, Debug)]
pub struct BoxLook<'a> {
    /// Quiet text shown while the box is empty.
    pub hint: &'a str,
    pub char_limit: usize,
}

impl Default for BoxLook<'_> {
    fn default() -> Self {
        Self {
            hint: "",
            char_limit: usize::MAX,
        }
    }
}

/// What happened to a box this frame.
#[derive(Clone, Debug, PartialEq)]
pub struct BoxResult<T> {
    /// A new value to apply.
    pub value: Option<T>,
    /// Enter was pressed.
    pub entered: bool,
    /// The box lost the keyboard (Enter, Escape, Tab or a click elsewhere).
    pub left: bool,
}

/// A one-line text box that applies on Enter or when it is left, never per keystroke. Escape
/// drops what was typed. While nobody types, it follows `current`.
pub fn text_box(
    ui: &mut Ui,
    name: &str,
    current: &str,
    width: f32,
    opts: BoxOpts,
) -> BoxResult<String> {
    text_box_with(ui, name, current, width, opts, BoxLook::default())
}

/// [`text_box`] with a hint and a length limit.
pub fn text_box_with(
    ui: &mut Ui,
    name: &str,
    current: &str,
    width: f32,
    opts: BoxOpts,
    look: BoxLook<'_>,
) -> BoxResult<String> {
    let id = Id::new(("text-box", name));
    let pass = ui.ctx().cumulative_pass_nr();
    let mut st = ui.data(|d| d.get_temp::<BoxState>(id)).unwrap_or_default();
    // ? The box was away (another view, another strip): half-typed text from then is forgotten.
    // ? Without this it would come back and hide the real value until clicked again.
    if st.seen + 2 < pass {
        st = BoxState::default();
    }
    st.seen = pass;
    if opts.grab_focus || (!st.dirty && !st.focused) {
        st.text = current.to_owned();
        st.dirty = false;
    }
    let mut out = TextEdit::singleline(&mut st.text)
        .id(id)
        .desired_width(width)
        .char_limit(look.char_limit)
        .hint_text(look.hint)
        .show(ui);
    let r = out.response.clone();
    crate::widgets::name(&r, WidgetType::TextEdit, name);
    if opts.grab_focus {
        r.request_focus();
    }
    // Entering a box selects all of it, so typing replaces the old text instead of adding to it.
    // ? Kept up until the button is released: the click that gave the focus also places a cursor.
    // ? A second click inside the box places the cursor as usual.
    st.selecting |= opts.grab_focus || r.gained_focus();
    if st.selecting {
        let all = CCursorRange::two(CCursor::new(0), CCursor::new(st.text.chars().count()));
        out.state.cursor.set_char_range(Some(all));
        out.state.store(ui.ctx(), id);
        st.selecting = ui.input(|i| i.pointer.any_down());
    }
    st.dirty |= r.changed();
    let escape = ui.input(|i| i.key_pressed(Key::Escape));
    let left = r.lost_focus() || (escape && st.focused);
    let entered = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
    let mut value = None;
    if escape {
        st.dirty = false;
        st.text = current.to_owned();
    } else if (left || opts.commit_now) && st.dirty {
        value = Some(st.text.clone());
        st.dirty = false;
    }
    st.focused = r.has_focus();
    ui.data_mut(|d| d.insert_temp(id, st));
    BoxResult {
        value,
        entered,
        left,
    }
}

/// [`text_box`] for a number. Text that is not a number changes nothing.
pub fn number_box(
    ui: &mut Ui,
    name: &str,
    value: f32,
    spec: &Spec,
    opts: BoxOpts,
) -> BoxResult<f32> {
    let r = text_box(ui, name, &spec.number(value), 62.0, opts);
    BoxResult {
        value: r.value.and_then(|t| spec.parse(&t)),
        entered: r.entered,
        left: r.left,
    }
}
// !SECTION: Boxes

// SECTION: Horizontal slider
/// Width of the number written beside a slider.
const VALUE_W: f32 = 62.0;

/// A horizontal slider. With `show_value` the number is written beside it and a right-click turns
/// that number into a box; without (narrow places) the number is written small above the rail and a
/// right-click opens the number popup.
pub fn hslider(
    ui: &mut Ui,
    name: &str,
    value: &mut f32,
    spec: &Spec,
    width: f32,
    show_value: bool,
) -> Response {
    let height = if show_value { 18.0 } else { 24.0 };
    let (rect, mut response) = control_area(ui, name, vec2(width, height));
    let enabled = ui.is_enabled();
    let value_w = if show_value { VALUE_W } else { 0.0 };
    let track = Rect::from_min_max(rect.min, Pos2::new(rect.max.x - value_w, rect.max.y));
    let r = if show_value { 6.0 } else { 5.0 };
    let travel = (track.width() - 2.0 * r).max(1.0);

    adjust(ui, &mut response, value, spec, vec2(travel, 0.0), Keys::All);

    let edit_id = response.id.with("editing");
    let mut editing = show_value && ui.data(|d| d.get_temp::<bool>(edit_id)).unwrap_or(false);
    let mut start = false;
    if show_value {
        if response.secondary_clicked() {
            editing = true;
            start = true;
        }
    } else {
        type_on_right_click(ui, &mut response, name, name, value, spec);
    }

    response.widget_info(|| WidgetInfo::slider(enabled, f64::from(*value), name));

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let dim = if enabled { 1.0 } else { 0.4 };
        let y = if show_value {
            track.center().y
        } else {
            track.bottom() - r - 1.0
        };
        let x_of = |t: f32| track.left() + r + t * travel;
        let rail = Rect::from_min_max(Pos2::new(x_of(0.0), y - 2.0), Pos2::new(x_of(1.0), y + 2.0));
        // Lighter than any surface a slider sits on, so the rail shows on all of them.
        p.rect_filled(rail, CornerRadius::same(2), theme::RAISED);
        // A range around zero (gain, pan) fills from the middle, others from the left.
        let from = if spec.min < 0.0 && spec.max > 0.0 && !spec.log {
            spec.to_pos(0.0)
        } else {
            0.0
        };
        let at = spec.to_pos(*value);
        let fill = Rect::from_x_y_ranges(
            x_of(from.min(at))..=x_of(from.max(at)),
            (y - 2.0)..=(y + 2.0),
        );
        p.rect_filled(
            fill,
            CornerRadius::same(2),
            theme::ACCENT.gamma_multiply(dim),
        );
        let hot = response.hovered() || response.dragged() || response.has_focus();
        p.circle_filled(
            Pos2::new(x_of(at), y),
            r,
            if hot && enabled {
                Color32::WHITE
            } else {
                theme::TEXT.gamma_multiply(dim)
            },
        );
        if show_value && !editing {
            p.text(
                Pos2::new(rect.right(), y),
                Align2::RIGHT_CENTER,
                spec.text(*value),
                FontId::proportional(11.5),
                theme::TEXT.gamma_multiply(dim),
            );
        }
        if !show_value {
            p.text(
                Pos2::new(rect.center().x, rect.top()),
                Align2::CENTER_TOP,
                spec.text(*value),
                FontId::proportional(10.0),
                theme::TEXT_WEAK.gamma_multiply(dim),
            );
        }
    }

    if editing {
        let slot = Rect::from_min_max(Pos2::new(track.max.x, rect.min.y), rect.max);
        let mut child = ui.new_child(
            UiBuilder::new()
                .id_salt(("slider-box", name))
                .max_rect(slot)
                .layout(Layout::right_to_left(Align::Center)),
        );
        let typed = number_box(
            &mut child,
            &format!("Value of {name}"),
            *value,
            spec,
            BoxOpts {
                grab_focus: start,
                commit_now: false,
            },
        );
        if let Some(v) = typed.value {
            if v != *value {
                *value = v;
                response.mark_changed();
            }
        }
        ui.data_mut(|d| d.insert_temp(edit_id, !typed.left));
    }

    response
}

/// A captioned slider on one line, for parameter panels. Returns true when it changed.
pub fn param(
    ui: &mut Ui,
    caption: &str,
    name: &str,
    value: &mut f32,
    spec: &Spec,
    width: f32,
) -> bool {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(58.0, 18.0), Sense::hover());
        let color = if ui.is_enabled() {
            theme::TEXT_WEAK
        } else {
            theme::TEXT_WEAK.gamma_multiply(0.4)
        };
        ui.painter().text(
            rect.left_center(),
            Align2::LEFT_CENTER,
            caption,
            FontId::proportional(11.5),
            color,
        );
        hslider(ui, name, value, spec, (width - 64.0).max(100.0), true).changed()
    })
    .inner
}

/// A flat toggle that is filled with `on` when set. Used for Mute, Solo, Record and routing.
pub fn toggle_button(text: &str, on: bool, color: Color32, size: Vec2) -> Button<'_> {
    let dark = color == theme::SOLO;
    let text = RichText::new(text).size(12.0).color(match (on, dark) {
        (true, true) => Color32::BLACK,
        (true, false) => Color32::WHITE,
        (false, _) => theme::TEXT,
    });
    let b = Button::new(text).min_size(size).corner_radius(4.0);
    if on {
        b.fill(color)
    } else {
        b.fill(theme::RAISED)
            .stroke(Stroke::new(1.0_f32, theme::OUTLINE))
    }
}
// !SECTION: Horizontal slider

#[cfg(test)]
mod tests {
    use super::*;

    const GAIN: Spec = Spec::new(-60.0, 12.0, 0.0, "dB", 1);
    const FREQ: Spec = Spec::new(20.0, 20_000.0, 1000.0, "Hz", 0).logarithmic();

    #[test]
    fn typed_text_is_read_forgivingly_and_limited_to_the_range() {
        assert_eq!(GAIN.parse(" -6 "), Some(-6.0));
        assert_eq!(GAIN.parse("-6.5 dB"), Some(-6.5));
        assert_eq!(GAIN.parse("+3,5db"), Some(3.5));
        assert_eq!(GAIN.parse("99"), Some(12.0));
        assert_eq!(GAIN.parse("-inf"), Some(-60.0));
        assert_eq!(GAIN.parse("off"), Some(-60.0));
        assert_eq!(FREQ.parse("1.5k"), Some(1500.0));
        assert_eq!(FREQ.parse("2 kHz"), Some(2000.0));
        for junk in ["", "loud", "nan", "--3", "k"] {
            assert_eq!(GAIN.parse(junk), None, "{junk:?}");
        }
    }

    #[test]
    fn positions_round_trip_linear_and_logarithmic() {
        for v in [-60.0, -24.0, 0.0, 12.0] {
            assert!((GAIN.to_value(GAIN.to_pos(v)) - v).abs() < 1e-3);
        }
        for v in [20.0, 100.0, 1000.0, 20_000.0] {
            assert!((FREQ.to_value(FREQ.to_pos(v)) - v).abs() < v * 1e-4);
        }
        // A third of the way up a 3-decade scale is one decade.
        assert!((FREQ.to_value(1.0 / 3.0) - 200.0).abs() < 0.1);
        assert_eq!(GAIN.to_pos(-200.0), 0.0);
        assert_eq!(GAIN.to_pos(f32::NAN), GAIN.to_pos(0.0));
    }

    #[test]
    fn numbers_are_written_with_their_unit() {
        assert_eq!(GAIN.text(-6.0), "-6.0 dB");
        assert_eq!(FREQ.number(1234.4), "1234");
        assert_eq!(GAIN.round(-0.04).to_string(), "0");
    }
}
