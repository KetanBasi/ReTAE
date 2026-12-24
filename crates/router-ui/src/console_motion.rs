//! Motion of the Strips view: a column that folds or unfolds, an inspector drawer that opens or
//! closes, and a column that is deleted all slide instead of jumping, with the same springs the
//! Patchbay cards use (`motion::Spring`). The Eco graphics profile (no spring physics) and the
//! narrow layout skip all of it.
//!
//! Nothing here goes to the daemon; the real state (folded, hidden) changes at once or, for a
//! delete, when the slide is over.

use crate::inspector::DRAWER_W;
use crate::motion::Spring;
use crate::view::{Ctx, PILLAR_W, STRIP_W, Target};
use audio_types::{MAX_BUSES, MAX_STRIPS};
use egui::Ui;

/// Where a column is in its slide, and what to draw in it.
#[derive(Clone, Copy, Debug)]
pub struct ColumnShape {
    /// The room it takes now.
    pub shown: f32,
    /// The width its content is laid out at (the content is cut off at `shown`).
    pub laid: f32,
    /// Draw the folded pillar (only once the fold has finished).
    pub pillar: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ConsoleMotion {
    ready: bool,
    strip_w: [Spring; MAX_STRIPS],
    bus_w: [Spring; MAX_BUSES],
    /// The one drawer's width, and whose it is while it is open or closing.
    drawer: Spring,
    shown: Option<Target>,
    /// A column being deleted: it slides shut, then the real delete happens.
    pub removing: Option<Target>,
    removal: Spring,
    removal_started: bool,
}

impl ConsoleMotion {
    /// The shape of a column whose real state is `collapsed`.
    pub fn shape(&self, t: Target, collapsed: bool) -> ColumnShape {
        let w = match t {
            Target::Strip(i) => self.strip_w[usize::from(i)].pos,
            Target::Bus(i) => self.bus_w[usize::from(i)].pos,
        }
        .clamp(PILLAR_W, STRIP_W);
        // ? A spring can overshoot a little; the clamp keeps a column from growing past its size.
        let shown = if self.removing == Some(t) {
            w.min(self.removal.pos.max(0.0))
        } else {
            w
        };
        let pillar = collapsed && w <= PILLAR_W + 0.5;
        ColumnShape {
            shown,
            laid: if pillar { PILLAR_W } else { STRIP_W },
            pillar,
        }
    }

    /// The width of `t`'s drawer while it is open, opening or closing.
    pub fn drawer_width(&self, t: Target) -> Option<f32> {
        (self.shown == Some(t) && self.drawer.pos > 0.5)
            .then(|| self.drawer.pos.clamp(0.0, DRAWER_W))
    }

    /// Has the drawer of `t` reached its full width?
    pub fn drawer_open(&self, t: Target) -> bool {
        self.shown == Some(t) && self.drawer.pos >= DRAWER_W - 0.5
    }
}

/// Start deleting a column: it slides shut first, unless motion is off.
pub fn begin_delete(cx: &mut Ctx<'_>, t: Target) {
    if cx.narrow || !cx.gfx.card_spring_physics {
        finish_delete(cx, t);
        return;
    }
    cx.view.motion.removing = Some(t);
    cx.view.motion.removal_started = false;
    // The inspector (with the Delete button in it) closes while the column slides.
    cx.view.drawer = None;
}

fn finish_delete(cx: &mut Ctx<'_>, t: Target) {
    match t {
        Target::Strip(i) => cx.delete_strip(usize::from(i)),
        Target::Bus(i) => cx.delete_bus(usize::from(i)),
    }
}

/// Advance every spring of the console by one frame. Call once a frame before drawing it.
pub fn step(ui: &Ui, cx: &mut Ctx<'_>) {
    let springy = cx.gfx.card_spring_physics && !cx.narrow;
    let dt = ui.input(|i| i.stable_dt).min(0.05);
    let strip_goal: Vec<f32> = (0..MAX_STRIPS)
        .map(|i| {
            if cx.strip_collapsed(i) {
                PILLAR_W
            } else {
                STRIP_W
            }
        })
        .collect();
    let bus_goal: Vec<f32> = (0..MAX_BUSES)
        .map(|i| {
            if cx.bus_collapsed(i) {
                PILLAR_W
            } else {
                STRIP_W
            }
        })
        .collect();
    let strips = cx.visible_strips();
    let buses = cx.visible_buses();
    let drawer = cx.view.drawer;
    let drawer_goal = if drawer.is_some() && !cx.narrow {
        DRAWER_W
    } else {
        0.0
    };

    let m = &mut cx.view.motion;
    let jump = !m.ready || !springy;
    m.ready = true;
    let mut moving = false;
    // ? A column that is not on screen jumps, so one that is shown later does not slide in from
    // ? wherever it was when it was last seen.
    for (i, (spring, &goal)) in m.strip_w.iter_mut().zip(&strip_goal).enumerate() {
        if jump || !strips.contains(&i) {
            spring.snap(goal);
        } else {
            spring.step(goal, dt);
            moving |= !spring.settled(goal);
        }
    }
    for (i, (spring, &goal)) in m.bus_w.iter_mut().zip(&bus_goal).enumerate() {
        if jump || !buses.contains(&i) {
            spring.snap(goal);
        } else {
            spring.step(goal, dt);
            moving |= !spring.settled(goal);
        }
    }

    if drawer.is_some() {
        m.shown = drawer;
    }
    if jump {
        m.drawer.snap(drawer_goal);
    } else {
        m.drawer.step(drawer_goal, dt);
        moving |= !m.drawer.settled(drawer_goal);
    }
    if drawer.is_none() && m.drawer.pos <= 0.5 {
        m.shown = None;
        m.drawer.snap(0.0);
    }

    let mut finished = None;
    if let Some(t) = m.removing {
        let own = match t {
            Target::Strip(i) => m.strip_w[usize::from(i)].pos,
            Target::Bus(i) => m.bus_w[usize::from(i)].pos,
        }
        .clamp(PILLAR_W, STRIP_W);
        if !m.removal_started {
            m.removal = Spring::at(own);
            m.removal_started = true;
        }
        m.removal.step(0.0, dt);
        moving = true;
        if m.removal.pos <= 1.0 {
            finished = Some(t);
        }
    }
    if let Some(t) = finished {
        cx.view.motion.removing = None;
        cx.view.motion.removal_started = false;
        finish_delete(cx, t);
    }
    if moving {
        ui.ctx().request_repaint();
    }
}
