//! Integration tests for `thalvi-desktop` outside the paused-clock engine suite.

#![cfg(test)]

mod capture_order;
mod control;
mod chosen;
mod headlines;
mod learn;
mod local;
mod models;
#[cfg(target_os = "linux")]
mod native_tls;
mod openai_live;
mod realtime;
mod score_takes;
mod segments;
mod speech_model;
mod tdt_model;
mod wake_parity;
