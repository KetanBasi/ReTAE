//! Desktop UI (egui / eframe, glow renderer). A thin view over `app-core::ControlApi`.
//!
//! * `governor`: when to repaint (PLAN.md §9.9). `link`: the worker that talks to the daemon.
//! * `model`: the newest snapshot/meters plus optimistic commands. `view`: what views draw from.
//! * `strips`, `matrix`, `patchbay`, `network`, `eq_view`, `simple`, `inspector`, `toolbar`: the
//!   screens. `eq_graph`: the equaliser's curve, spectrum and nodes.
//! * `controls`: how every adjustable control answers the mouse, and the in-window popup.
//!   `widgets`: fader, meter, knob, position pad. `fx`: what the effect knobs mean.
//!   `theme`: colours.
//! * `app`: the eframe application that ties them together.

#![forbid(unsafe_code)]

pub mod app;
pub mod console_motion;
pub mod controls;
pub mod daemon;
pub mod eq_graph;
pub mod eq_view;
pub mod fx;
pub mod governor;
pub mod inspector;
pub mod link;
pub mod matrix;
pub mod model;
pub mod motion;
pub mod network;
pub mod patchbay;
pub mod simple;
pub mod strips;
pub mod theme;
pub mod toolbar;
pub mod view;
pub mod widgets;

#[cfg(test)]
pub mod testing;
#[cfg(test)]
mod ui_tests;
