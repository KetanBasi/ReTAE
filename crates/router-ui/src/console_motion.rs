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
    /// A column that was deleted a moment ago and is still drawn, sliding shut.
    pub removing: Option<Target>,
    removal: Spring,
}

impl ConsoleMotion {
    /// The shape of a column whose real state is `collapsed`.
    pub fn shape(&self, t: Target, collapsed: bool) -> ColumnShape {
        let w = match t {
            Target::Strip(i) => self.strip_w[usize::from(i)].pos,
            Target::Bus(i) => self.bus_w[usize::from(i)].pos,
        }
        // ? A spring can overshoot a little; the clamp keeps a column from growing past its size.
        // ? It may be narrower than a pillar: a column that was just added grows from nothing.
        .clamp(0.0, STRIP_W);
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

    /// A column that was just added starts with no width and grows to its size.
    pub fn enter(&mut self, t: Target) {
        match t {
            Target::Strip(i) => self.strip_w[usize::from(i)] = Spring::at(0.0),
            Target::Bus(i) => self.bus_w[usize::from(i)] = Spring::at(0.0),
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

/// Delete a column. The delete goes out at once; the column stays on screen as a ghost that
/// slides shut (unless motion is off).
///
/// ? The delete used to wait for the slide. When the slide ended the column was drawn at full
/// ? width for one frame, until the daemon's answer hid it. Now it is hidden already and only
/// ? `ConsoleMotion::ghost` keeps drawing it until it has shrunk to nothing.
pub fn begin_delete(cx: &mut Ctx<'_>, t: Target) {
    let springy = !cx.narrow && cx.gfx.card_spring_physics;
    let from = cx.view.motion.shape(t, false).shown;
    // ? `delete_*` does nothing for a column that may not be deleted: no ghost then.
    let gone = match t {
        Target::Strip(i) => cx.snap.strip_deletable(usize::from(i)),
        Target::Bus(i) => cx.snap.bus_deletable(usize::from(i)),
    };
    match t {
        Target::Strip(i) => cx.delete_strip(usize::from(i)),
        Target::Bus(i) => cx.delete_bus(usize::from(i)),
    }
    if springy && gone {
        let m = &mut cx.view.motion;
        m.removing = Some(t);
        m.removal = Spring::at(from);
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
    let mut strips = cx.visible_strips();
    let mut buses = cx.visible_buses();
    // ? The ghost of a deleted column is still on screen, so its width keeps being followed.
    match cx.view.motion.removing {
        Some(Target::Strip(i)) => strips.push(usize::from(i)),
        Some(Target::Bus(i)) => buses.push(usize::from(i)),
        None => {}
    }
    let drawer = cx.view.drawer;
    let drawer_goal = if drawer.is_some() && !cx.narrow {
        DRAWER_W
    } else {
        0.0
    };

    let pending = cx.view.scroll_to;
    let m = &mut cx.view.motion;
    let jump = !m.ready || !springy;
    m.ready = true;
    let mut moving = false;
    // ? A column that is not on screen jumps, so one that is shown later does not slide in from
    // ? wherever it was when it was last seen.
    // ? ...unless it was just added and is about to appear: it waits at nothing for that.
    for (i, (spring, &goal)) in m.strip_w.iter_mut().zip(&strip_goal).enumerate() {
        if jump {
            spring.snap(goal);
        } else if !strips.contains(&i) {
            spring.snap(if pending == Some(Target::Strip(i as u8)) {
                0.0
            } else {
                goal
            });
        } else {
            spring.step(goal, dt);
            moving |= !spring.settled(goal);
        }
    }
    for (i, (spring, &goal)) in m.bus_w.iter_mut().zip(&bus_goal).enumerate() {
        if jump {
            spring.snap(goal);
        } else if !buses.contains(&i) {
            spring.snap(if pending == Some(Target::Bus(i as u8)) {
                0.0
            } else {
                goal
            });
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

    // ? The ghost is dropped when it has shrunk to nothing (the delete itself went out long ago).
    if m.removing.is_some() {
        m.removal.step(0.0, dt);
        moving = true;
        if m.removal.pos <= 1.0 {
            m.removing = None;
        }
    }
    if moving {
        ui.ctx().request_repaint();
    }
}
