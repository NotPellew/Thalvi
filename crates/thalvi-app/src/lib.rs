//! Thalvi desktop app: the Tauri tray, overlay and settings window around the capture engine.

mod agent;
mod announcement;
mod app;
#[cfg(target_os = "linux")]
mod appimage;
mod client;
mod commands;
mod control;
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
mod tray;
mod update;
mod updater;
mod watch;

pub use app::run;
pub use overlay::{View, render_rgba};
pub use runner::pr_mutants_timeout_probe;
pub use status::{FailureKind, Status};
