//! Spotify desktop search, gated UI Automation, and bounded Windows media reads.

mod media;

use super::{Hwnd, Modifier, Win32, control::Listener, win32};
use crate::control::{Permit, PlayRequest, Playback, Service, Stopped};
use crate::host::spotify::{
    self, Player, Sample,
    rows::{self, Selected, SpotifySearchUri},
};
use crate::host::uia::{
    self, Action, Client, Effect, Error, Handle, Outcome, Query, Scope, worker::Worker,
};
use crate::metrics::{Event, Metrics};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Gate {
    listener: Arc<Listener>,
    paused: Arc<AtomicBool>,
    permit: Permit,
}

impl Gate {
    fn check(&self, window: Hwnd) -> Result<(), Playback> {
        if self.paused.load(Ordering::Acquire) {
            return Err(Playback::Refused(
                super::control::Refusal::Paused.to_string(),
            ));
        }
        self.listener
            .check_target(window)
            .map_err(|why| Playback::Refused(why.to_string()))?;
        if self.permit.stopped() {
            return Err(Playback::Stopped(Stopped { effect: None }));
        }
        Ok(())
    }
}

struct DesktopPlayer<'a, A> {
    api: &'a A,
    gate: Gate,
    window: Hwnd,
    client: Box<dyn Client>,
    media: Worker<()>,
    metrics: &'a Metrics,
}

pub(super) fn run(api: &impl Win32, request: &PlayRequest, permit: &Permit) -> Playback {
    if request.service != Service::Spotify {
        return Playback::Unsupported;
    }
    let Some(window) = api.foreground() else {
        return Playback::NotSent;
    };
    let Ok(key) = u16::try_from(win32::virtual_key(&request.shortcut)) else {
        return Playback::NotSent;
    };
    let modifiers = request
        .shortcut
        .modifiers()
        .iter()
        .map(|m| match m {
            Modifier::Ctrl => 0x11,
            Modifier::Shift => 0x10,
            Modifier::Alt => 0x12,
            Modifier::Logo => 0x5b,
        })
        .collect();
    let paused = Arc::new(AtomicBool::new(false));
    let interrupted = Arc::clone(&paused);
    let listener = match Listener::start(key, modifiers, move || {
        interrupted.store(true, Ordering::Release);
    }) {
        Ok(listener) => listener,
        Err(why) => return Playback::Refused(why.to_string()),
    };
    let gate = Gate {
        listener: Arc::new(listener),
        paused,
        permit: permit.clone(),
    };
    let metrics = request.metrics.clone();
    let Ok(client) = uia::connect(move |call| {
        metrics.metric(
            Event::HostCall,
            call.outcome,
            Some(call.latency),
            serde_json::json!({"method":call.name}),
        );
    }) else {
        return Playback::NotSent;
    };
    let mut player = DesktopPlayer {
        api,
        gate,
        window,
        client,
        media: Worker::new(|| Ok(())),
        metrics: &request.metrics,
    };
    spotify::play(&mut player, &request.query, permit)
}

impl<A: Win32> Player for DesktopPlayer<'_, A> {
    fn gate(&mut self) -> Result<(), Playback> {
        self.gate.check(self.window)
    }

    fn search(&mut self, uri: &SpotifySearchUri) -> Result<(), Playback> {
        let start = Instant::now();
        let opened = self.api.open_url(uri.as_str());
        self.metrics.metric(
            Event::HostCall,
            if opened { "ok" } else { "failed" },
            Some(start.elapsed()),
            serde_json::json!({"method":"spotify.search"}),
        );
        if opened {
            Ok(())
        } else {
            Err(Playback::Unavailable)
        }
    }

    fn results(&mut self, query: &str) -> Result<Option<Selected>, Playback> {
        let Some(window) = self.api.foreground() else {
            return Ok(None);
        };
        if !self
            .api
            .process(window)
            .is_some_and(|p| p.identity.executable.eq_ignore_ascii_case("Spotify.exe"))
        {
            return Ok(None);
        }
        self.window = window;
        let gate = self.gate.clone();
        let scope = Scope::SearchResults(query.to_owned());
        let elements = match self.client.observe(
            window,
            Query {
                count: scope.max_count(),
                scope,
                depth: 8,
            },
            Arc::new(move || gate.check(window).is_err()),
        ) {
            Ok(elements) => elements,
            Err(Error::Disabled) => return self.gate.check(window).and(Err(Playback::Unconfirmed)),
            Err(Error::Missing | Error::Provider | Error::Timeout | Error::Limit) => {
                return Ok(None);
            }
            Err(_) => return Err(Playback::Unconfirmed),
        };
        if !rows::ready(query, &elements)? {
            return Ok(None);
        }
        Ok(rows::select(query, &elements))
    }

    fn sample(&mut self) -> Result<Option<Sample>, Playback> {
        let start = Instant::now();
        let gate = self.gate.clone();
        let window = self.window;
        let result = self.media.call(Duration::from_secs(2), move |(), _| {
            gate.check(window).map_err(|_| Error::Disabled)?;
            media::sample().map_err(Error::from)
        });
        self.metrics.metric(
            Event::HostCall,
            if result.is_ok() { "ok" } else { "failed" },
            Some(start.elapsed()),
            serde_json::json!({"method":"spotify.media"}),
        );
        match result {
            Err(Error::Disabled) => self.gate.check(window).and(Err(Playback::Unconfirmed)),
            other => other.map_err(|_| Playback::Unconfirmed),
        }
    }

    fn invoke(&mut self, target: Handle) -> Result<(), Playback> {
        let gate = self.gate.clone();
        let window = self.window;
        let stopped = Arc::new(move || {
            super::Real.foreground() != Some(window) || gate.check(window).is_err()
        });
        match self
            .client
            .act(target, Action::Invoke, Effect::MediaPlayback, stopped)
        {
            Outcome::Unknown | Outcome::Applied(_) => Ok(()),
            Outcome::Cancelled => self.gate.check(window).and(Err(Playback::Unconfirmed)),
            Outcome::NotDispatched(_) | Outcome::NotApplied => Err(Playback::Unconfirmed),
        }
    }

    fn wait(&self) -> bool {
        std::thread::park_timeout(Duration::from_millis(100));
        true
    }
}
