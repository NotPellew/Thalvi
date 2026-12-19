//! Windows Control requests, bound to an uninterrupted period of user consent.

mod native;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub use native::{Listener, Request};

/// Why a Control primitive did not start.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("Control needs the active local Windows session.")]
    Session,
    #[error("Control needs an unlocked session.")]
    Locked,
    #[error("Control can't reach the active desktop.")]
    Desktop,
    #[error("Control can't verify that this window is safe to control at normal permissions.")]
    Integrity,
    #[error("Waiting for the Control shortcut to be released.")]
    Shortcut,
    #[error("Control paused because you used the keyboard or mouse.")]
    Paused,
    #[error("Control can't verify that input monitoring is working.")]
    Listener,
    #[error("The target window is no longer in front.")]
    Focus,
    #[error("Windows didn't accept the input.")]
    Input,
}

#[derive(Clone, Copy)]
struct Console {
    session: Option<u32>,
    active: u32,
    protocol: Option<u16>,
    unlocked: Option<bool>,
    input_desktop: bool,
    own: Option<u32>,
    target: Option<u32>,
}

impl Console {
    fn check(self) -> Result<(), Refusal> {
        if self.active == u32::MAX || self.session != Some(self.active) || self.protocol != Some(0)
        {
            return Err(Refusal::Session);
        }
        if !self.unlocked.ok_or(Refusal::Session)? {
            return Err(Refusal::Locked);
        }
        if !self.input_desktop {
            return Err(Refusal::Desktop);
        }
        match (self.own, self.target) {
            (Some(0x2000), Some(0..=0x2000)) => Ok(()),
            _ => Err(Refusal::Integrity),
        }
    }
}

fn key_target(window: isize, foreground: Option<isize>) -> Result<(), Refusal> {
    if foreground == Some(window) {
        Ok(())
    } else {
        Err(Refusal::Focus)
    }
}

fn generic_key(vk: u16) -> u16 {
    match vk {
        0xa0 | 0xa1 => 0x10,
        0xa2 | 0xa3 => 0x11,
        0xa4 | 0xa5 => 0x12,
        0x5c => 0x5b,
        _ => vk,
    }
}

const TAG: u32 = 0x5448_4c56;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Input {
    Key(u16, bool),
    Mouse(u16, u16, i32, i32),
}

struct Watch {
    toggle: u16,
    modifiers: Vec<u16>,
    held: Vec<u16>,
    chord: bool,
    motion: (i32, i32),
    echoes: VecDeque<(Input, Instant)>,
    paused: bool,
}

impl Watch {
    fn new(toggle: u16, modifiers: Vec<u16>, held: Vec<u16>) -> Self {
        Self {
            toggle,
            modifiers,
            chord: !held.is_empty(),
            held,
            motion: (0, 0),
            echoes: VecDeque::new(),
            paused: false,
        }
    }

    fn ready(&self) -> Result<(), Refusal> {
        if self.paused {
            Err(Refusal::Paused)
        } else {
            self.released()
        }
    }

    fn released(&self) -> Result<(), Refusal> {
        if self.held.is_empty() {
            Ok(())
        } else {
            Err(Refusal::Shortcut)
        }
    }

    fn expect_echo(&mut self, input: Input) {
        self.expire();
        self.echoes.push_back((input, Instant::now()));
    }

    fn expire(&mut self) {
        while self
            .echoes
            .front()
            .is_some_and(|(_, time)| time.elapsed() > Duration::from_millis(100))
        {
            self.echoes.pop_front();
        }
    }

    fn receive(&mut self, tag: u32, input: Input) {
        self.expire();
        if tag == TAG && self.echoes.front().is_some_and(|(next, _)| *next == input) {
            self.echoes.pop_front();
            return;
        }
        match input {
            Input::Key(vk, up) if tag == 0 && self.shortcut(vk, up) => return,
            Input::Mouse(0, 0, x, y) if tag == 0 => {
                self.motion.0 = self.motion.0.saturating_add(x);
                self.motion.1 = self.motion.1.saturating_add(y);
                if self
                    .motion
                    .0
                    .unsigned_abs()
                    .max(self.motion.1.unsigned_abs())
                    < 4
                {
                    return;
                }
            }
            _ => {}
        }
        self.paused = true;
        self.echoes.clear();
    }

    fn shortcut(&mut self, vk: u16, up: bool) -> bool {
        if up {
            let was_held = self.held.contains(&vk);
            self.held.retain(|key| *key != vk);
            let ours = was_held && self.chord;
            if self.held.is_empty() {
                self.chord = false;
            }
            return ours;
        }
        if vk == self.toggle && self.modifiers.iter().all(|key| self.held.contains(key)) {
            self.chord = true;
        } else if !self.modifiers.contains(&vk) {
            return false;
        }
        if !self.held.contains(&vk) {
            self.held.push(vk);
        }
        true
    }
}
