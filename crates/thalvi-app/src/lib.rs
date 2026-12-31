//! Thalvi desktop app: the Tauri tray, overlay and settings window around the capture engine.

mod agent;
mod announcement;
mod app;
#[cfg(target_os = "linux")]
mod appimage;
mod build;
mod client;
mod commands;
mod control;
mod exit;
mod key_watch;
mod launch;
mod menu_entry;
mod model_switch;
mod overlay;
mod preview;
mod runner;
mod settings;
mod startup;
mod status;
mod switch;
mod sync;
mod tray;
mod update;
mod updater;
mod watch;

#[cfg(test)]
mod samples;

pub use app::run;
pub use overlay::{View, render_rgba};
pub use status::{FailureKind, Status};
