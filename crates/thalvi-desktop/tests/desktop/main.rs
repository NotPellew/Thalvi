//! Integration tests for `thalvi-desktop` outside the paused-clock engine suite.

#![cfg(test)]

mod capture_order;
mod chosen;
mod control;
mod headlines;
mod learn;
mod local;
mod models;
#[cfg(target_os = "linux")]
mod native_tls;
mod openai_live;
mod realtime;
#[cfg(target_os = "linux")]
mod reply_memory;
mod score_takes;
mod segments;
mod speech_model;
mod tdt_model;
mod wake_parity;
