//! The paste-last key: a tap pastes the newest dictation, and holding it lists the recent ones to
//! pick from.

use std::cell::RefCell;
use std::convert::Infallible;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use thalvi_desktop::capture::CaptureRoute;
use thalvi_desktop::delivery::{Bound, Delivery};
use thalvi_desktop::draft::Recent;
use thalvi_desktop::engine::FrameSource;
use thalvi_desktop::hold::{Cutoff, ListKey, Refusal};
use thalvi_desktop::host::Host;
use thalvi_desktop::metrics::now_ms;
use tokio::time::{Instant, sleep, sleep_until};

use super::requests::Requests;
use super::rig::{Rig, Session};
use super::run::{Flow, Runner};
use super::settle::{delivered, told, while_delivering};
use super::{Control, report_refusal, stop_watch};
use crate::status::{FailureKind, Mode, PickRow};

/// How long the key is held before the list opens.
const OPEN_AFTER: Duration = Duration::from_millis(200);
/// How long the open list waits for a key, in case the release never arrives.
const CLOSE_AFTER: Duration = Duration::from_secs(10);
/// How often the open list looks which window is in front.
const LOOK_EVERY: Duration = Duration::from_millis(250);

/// What a press of the paste-last key asked for.
enum Picked {
    /// A tap, or a hold with no list to show: the newest dictation.
    Newest,
    Listed(String),
    /// The list closed, or a control or the screen lock ended the press.
    Nothing,
}

impl<S: Rig> Runner<S> {
    /// Pastes a dictation again into the window that was in front at the press: the newest for a
    /// tap, or the one picked from the list that holding the key opens.
    pub(super) async fn paste_last(&mut self, release: Cutoff) -> Flow {
        let opens = Instant::now() + OPEN_AFTER;
        // The engine took the press that asked for this paste; a later one finds the user waiting.
        self.key.skip();
        stop_watch(&mut self.watch_cancel);
        let bound = {
            let Some(session) = self.session.as_ref() else {
                return Flow::Continue;
            };
            let bound = self.delivery.bind(session.engine.recorder()).await;
            bound.until_locked(&self.screen)
        };
        let mut requests = Requests::carrying(
            &mut self.hold_problem,
            &mut self.command_problem,
            &mut self.unshown,
        );
        let picked = self.pick(&bound, &release, opens, &mut requests).await;
        let text = match picked {
            _ if self.screen.borrow().is_locked() => {
                return self.after_capture(requests, Mode::Idle, None);
            }
            Picked::Newest => self.drafts.to_paste(),
            Picked::Listed(text) => Some(text),
            Picked::Nothing => {
                let mut missed = 0;
                // The submap resets at release. A new press can already be waiting while the
                // desktop finishes closing the list. Leave that press for the engine.
                let mut next = self.key.clone();
                while let Some(press) = next.take() {
                    if release.precedes(press.at) {
                        break;
                    }
                    missed += 1 + next.take_lost();
                    self.key.clone_from(&next);
                }
                if let Some(session) = self.session.as_mut() {
                    session.engine.resume_listening(self.key.clone());
                }
                let flow = self.after_capture(requests, Mode::Idle, None);
                if missed > 0 {
                    self.refuse_press(Refusal::Delivering, missed);
                }
                return flow;
            }
        };
        let Some(text) = text else {
            let flow = self.after_capture(requests, Mode::Idle, None);
            self.refuse_press(Refusal::NothingToPaste, 1);
            return flow;
        };
        let Some(session) = self.session.as_ref() else {
            return Flow::Continue;
        };
        let recorder = session.engine.recorder();
        self.publisher.mode(Mode::Delivering(CaptureRoute::Paste));
        self.publisher
            .woke(bound.window(), self.delivery.copies_only());
        let refused = RefCell::new(Vec::new());
        let finished = while_delivering(
            self.delivery.paste_again(recorder, &bound, &text),
            &mut self.key,
            |refusal, count| {
                report_refusal(recorder, refusal, count);
                refused.borrow_mut().push(refusal);
            },
        )
        .await;
        let mode = delivered(
            Some(finished),
            Some(CaptureRoute::Paste),
            FailureKind::Delivery,
        );
        self.after_capture(requests, told(mode, &refused.into_inner()), None)
    }

    /// Follows the key from its press to what it picked, with the list open from `opens` on.
    async fn pick(
        &mut self,
        bound: &Bound<<S::Host as Host>::Target>,
        release: &Cutoff,
        opens: Instant,
        requests: &mut Requests,
    ) -> Picked {
        loop {
            tokio::select! {
                biased;
                received = self.control.recv() => {
                    if requests.take(received) {
                        return Picked::Nothing;
                    }
                }
                () = bound.locked() => return Picked::Nothing,
                () = self.key.released(release) => return Picked::Newest,
                () = sleep_until(opens) => break,
            }
        }
        let mut recent = self.recent().await;
        if recent.len() < 2 || !self.list_keys(true).await {
            recent.clear();
        }
        let picked = self.choose(&recent, bound, release, requests).await;
        if !recent.is_empty() {
            self.list_keys(false).await;
        }
        picked
    }

    /// The dictations the list offers; only the draft when History is off or cannot be read.
    async fn recent(&self) -> Vec<Recent> {
        let mut entries = Vec::new();
        if self.config.history.enabled() {
            let history = Arc::clone(&self.history);
            match tokio::task::spawn_blocking(move || history.list()).await {
                Ok(Ok(listed)) => entries = listed,
                Ok(Err(error)) => tracing::warn!(%error, "the history could not be listed"),
                Err(error) => tracing::warn!(%error, "listing the history stopped"),
            }
        }
        self.drafts.recent(&entries)
    }

    /// Switches the list's keys; whether the desktop did.
    async fn list_keys(&self, on: bool) -> bool {
        let Some(session) = self.session.as_ref() else {
            return false;
        };
        let switched = self.delivery.list_keys(session.engine.recorder(), on).await;
        if let Err(error) = &switched {
            tracing::warn!(%error, on, "the list keys could not be switched");
        }
        switched.is_ok()
    }

    /// Shows `recent` with the newest selected and follows the keys until one picks or closes it.
    /// With none to show, only the release picks.
    async fn choose(
        &mut self,
        recent: &[Recent],
        bound: &Bound<<S::Host as Host>::Target>,
        release: &Cutoff,
        requests: &mut Requests,
    ) -> Picked {
        let Some(Session {
            frames: Some(frames),
            ..
        }) = self.session.as_mut()
        else {
            return Picked::Nothing;
        };
        let mut unheard = pin!(discard(frames));
        let mut left = pin!(left(&self.delivery, bound));
        let now = now_ms();
        let rows: Vec<PickRow> = recent.iter().map(|row| PickRow::new(row, now)).collect();
        let mut selected = 0;
        let mut closes = Instant::now() + CLOSE_AFTER;
        loop {
            if !rows.is_empty() {
                self.publisher.mode(Mode::Picking {
                    rows: rows.clone(),
                    selected,
                });
            }
            let key = tokio::select! {
                biased;
                received = self.control.recv() => match received {
                    Some(Control::ListKey(key)) => key,
                    other => {
                        if requests.take(other) {
                            return Picked::Nothing;
                        }
                        continue;
                    }
                },
                () = bound.locked() => return Picked::Nothing,
                // A key can be queued between polling control and observing the release.
                () = self.key.released(release) => {
                    if !self.control.is_empty() {
                        continue;
                    }
                    ListKey::Enter
                },
                () = &mut left => return Picked::Nothing,
                () = sleep_until(closes) => return Picked::Nothing,
                never = &mut unheard => match never {},
            };
            closes = Instant::now() + CLOSE_AFTER;
            match key {
                ListKey::Up => selected = selected.saturating_sub(1),
                ListKey::Down => selected = (selected + 1).min(rows.len().saturating_sub(1)),
                ListKey::Enter => {
                    return recent
                        .get(selected)
                        .map_or(Picked::Newest, |row| Picked::Listed(row.text.clone()));
                }
                ListKey::Escape => return Picked::Nothing,
            }
        }
    }
}

/// Drops what the microphone hears: its queue holds ten seconds and fails when it is full. A
/// microphone that failed is left for the engine to report.
async fn discard(frames: &mut impl FrameSource) -> Infallible {
    while frames.next().await.is_ok() {}
    std::future::pending().await
}

/// Resolves once another window than the `bound` one is in front.
async fn left<H: Host + 'static>(delivery: &Delivery<H>, bound: &Bound<H::Target>) {
    while delivery.in_front(bound).await {
        sleep(LOOK_EVERY).await;
    }
}
