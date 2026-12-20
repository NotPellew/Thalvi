//! Window-bound Control previews. Only focus and read, never invoke a proposed action.

use super::{Modifier, Win32, control::Listener, win32};
use crate::control::{Focus, Permit, Scene};
use crate::hold::KeyName;
use crate::host::uia::{self, Pattern, Query, Scope, State};
use crate::metrics::{Event, Metrics};
use windows::Win32::UI::Accessibility::{UIA_ButtonControlTypeId, UIA_TextControlTypeId};

fn listener(shortcut: &KeyName) -> Option<Listener> {
    let key = u16::try_from(win32::virtual_key(shortcut)).ok()?;
    let modifiers = shortcut
        .modifiers()
        .iter()
        .map(|m| match m {
            Modifier::Ctrl => 0x11,
            Modifier::Shift => 0x10,
            Modifier::Alt => 0x12,
            Modifier::Logo => 0x5b,
        })
        .collect();
    Listener::start(key, modifiers, || {}).ok()
}

pub(super) fn observe(
    api: &impl Win32,
    goal: &str,
    shortcut: &KeyName,
    metrics: &Metrics,
    permit: &Permit,
) -> Focus {
    let Some(mut listener) = listener(shortcut) else {
        return Focus::Paused;
    };
    let mut candidates = api.app_windows().into_iter().filter_map(|window| {
        let identity = api.process(window)?.identity;
        let name = std::path::Path::new(&identity.executable)
            .file_stem()?
            .to_str()?;
        (identity.pid != std::process::id() && Scene::named(goal, name))
            .then_some((window, identity))
    });
    let Some((window, identity)) = candidates.next() else {
        return Focus::Unavailable;
    };
    if candidates.next().is_some() {
        return Focus::Unavailable;
    }
    let valid = || api.process(window).is_some_and(|p| p.identity == identity);
    let Ok((request, true)) = listener.observe(window, || Ok(valid())) else {
        return Focus::Paused;
    };
    if api.foreground() != Some(window) {
        for (effect, restore) in [("Restore", true), ("Foreground change", false)] {
            if restore && !api.minimized(window) {
                continue;
            }
            match request.dispatch(window, || {
                valid().then(|| {
                    permit.step(effect, || {
                        if restore {
                            api.restore(window);
                        } else {
                            api.foreground_window(window);
                        }
                    })
                })
            }) {
                Ok(Some(Ok(()))) => {}
                Ok(Some(Err(stop))) => return Focus::Stopped(stop),
                _ => return Focus::Paused,
            }
        }
    }
    let foreground = || valid() && api.foreground() == Some(window) && !permit.stopped();
    if !foreground() {
        return Focus::Unconfirmed;
    }
    let record = metrics.clone();
    let Ok(mut client) = uia::connect(move |call| {
        record.metric(
            Event::HostCall,
            call.outcome,
            Some(call.latency),
            serde_json::json!({"method":call.name}),
        );
    }) else {
        return Focus::Unreadable;
    };
    let query = Query {
        scope: Scope::Window,
        depth: 12,
        count: 512,
    };
    let Ok(result) = request.dispatch(window, || client.observe(window, query)) else {
        return Focus::Paused;
    };
    if !matches!(request.dispatch(window, foreground), Ok(true)) {
        return Focus::Paused;
    }
    let Ok(elements) = result else {
        return Focus::Unreadable;
    };
    let mut buttons = Vec::new();
    let mut outputs = Vec::new();
    for e in elements {
        if e.states.contains(&State::Password) {
            return Focus::Unreadable;
        }
        if e.states.contains(&State::Offscreen)
            || e.name.trim().is_empty()
            || e.name.len() > 64
            || e.name.chars().any(char::is_control)
        {
            continue;
        }
        if e.role == UIA_ButtonControlTypeId.0
            && e.states.contains(&State::Enabled)
            && e.patterns.contains(&Pattern::Invoke)
        {
            buttons.push(e.name);
        } else if e.role == UIA_TextControlTypeId.0 && e.name.chars().any(|c| c.is_ascii_digit()) {
            outputs.push(e.name);
        }
    }
    Scene::new(buttons, outputs).map_or(Focus::Unreadable, Focus::Focused)
}
