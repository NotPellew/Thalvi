//! Bounded control-view traversal and re-binding within one window and scope.

use super::effect::Value;
use super::{Element, Error, Handle, Node, Query, Scope, Session, identity};
use crate::host::uia::{Pattern, State, worker::unique};
use std::time::Instant;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationTreeWalker,
    UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId,
    UIA_DocumentControlTypeId, UIA_HasKeyboardFocusPropertyId, UIA_InvokePatternId,
    UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId,
    UIA_NamePropertyId, UIA_PATTERN_ID, UIA_ScrollItemPatternId,
    UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId, UIA_TogglePatternId,
    UIA_ToggleToggleStatePropertyId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
};

const PATTERNS: [(UIA_PATTERN_ID, Pattern); 5] = [
    (UIA_InvokePatternId, Pattern::Invoke),
    (UIA_ValuePatternId, Pattern::Value),
    (UIA_ScrollItemPatternId, Pattern::ScrollItem),
    (UIA_SelectionItemPatternId, Pattern::SelectionItem),
    (UIA_TogglePatternId, Pattern::Toggle),
];

fn cache(api: &IUIAutomation) -> Result<IUIAutomationCacheRequest, Error> {
    // SAFETY: this worker owns the client and populates an unpublished request.
    unsafe {
        let request = api.CreateCacheRequest()?;
        for property in [
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_AutomationIdPropertyId,
            UIA_IsEnabledPropertyId,
            UIA_HasKeyboardFocusPropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_ValueValuePropertyId,
            UIA_SelectionItemIsSelectedPropertyId,
            UIA_ToggleToggleStatePropertyId,
        ] {
            request.AddProperty(property)?;
        }
        for (id, _) in PATTERNS {
            request.AddPattern(id)?;
        }
        Ok(request)
    }
}

fn describe(raw: &IUIAutomationElement) -> Result<Element, Error> {
    // SAFETY: all properties and patterns were requested on this worker's cache.
    unsafe {
        let property = |id| {
            raw.GetCachedPropertyValueEx(id, true)
                .ok()
                .and_then(|v| Value::decode(&v))
        };
        let password = raw.CachedIsPassword()?.as_bool();
        let bounds = raw.CachedBoundingRectangle()?;
        let states = [
            (State::Enabled, raw.CachedIsEnabled()?.as_bool()),
            (State::Focused, raw.CachedHasKeyboardFocus()?.as_bool()),
            (State::Offscreen, raw.CachedIsOffscreen()?.as_bool()),
            (State::Password, password),
            (
                State::Selected,
                property(UIA_SelectionItemIsSelectedPropertyId) == Some(Value::Bool(true)),
            ),
            (
                State::Toggled,
                property(UIA_ToggleToggleStatePropertyId) == Some(Value::Number(1)),
            ),
        ]
        .into_iter()
        .filter_map(|(state, on)| on.then_some(state))
        .collect();
        Ok(Element {
            handle: Handle(std::sync::Arc::default()),
            role: raw.CachedControlType()?.0,
            name: raw.CachedName()?.to_string(),
            automation_id: raw.CachedAutomationId()?.to_string(),
            value: if password {
                None
            } else if let Some(Value::Text(text)) = property(UIA_ValueValuePropertyId) {
                Some(text)
            } else {
                None
            },
            states,
            bounds: [bounds.left, bounds.top, bounds.right, bounds.bottom],
            patterns: PATTERNS
                .into_iter()
                .filter_map(|(id, pattern)| raw.GetCachedPattern(id).is_ok().then_some(pattern))
                .collect(),
        })
    }
}

fn matches_scope(raw: &IUIAutomationElement, scope: &Scope) -> Result<bool, Error> {
    // SAFETY: these three properties were cached on every visited element.
    unsafe {
        Ok(match scope {
            Scope::Window => true,
            Scope::Document => raw.CachedControlType()? == UIA_DocumentControlTypeId,
            Scope::Container {
                role,
                name,
                automation_id,
            } => {
                (role.is_none() || *role == Some(raw.CachedControlType()?.0))
                    && (name.is_none() || name.as_ref() == Some(&raw.CachedName()?.to_string()))
                    && (automation_id.is_none()
                        || automation_id.as_ref() == Some(&raw.CachedAutomationId()?.to_string()))
            }
        })
    }
}

struct Walk {
    walker: IUIAutomationTreeWalker,
    request: IUIAutomationCacheRequest,
    until: Instant,
}

impl Walk {
    fn collect(
        &self,
        root: IUIAutomationElement,
        depth: u8,
        limit: usize,
        scope: &Scope,
    ) -> Result<Vec<IUIAutomationElement>, Error> {
        let mut nodes = vec![(root, 0)];
        let mut index = 0;
        let mut found = None;
        while index < nodes.len() {
            let (node, level) = &nodes[index];
            index += 1;
            if *scope != Scope::Window && matches_scope(node, scope)? {
                if found.replace(index - 1).is_some() {
                    return Err(Error::Ambiguous);
                }
                continue;
            }
            if *level >= depth {
                continue;
            }
            let next = level + 1;
            // SAFETY: navigation stays on this apartment and caches each child individually.
            let mut child = unsafe {
                self.walker
                    .GetFirstChildElementBuildCache(node, &self.request)
            };
            loop {
                let current = match child {
                    Ok(current) => current,
                    // A successful navigation with a null interface means end of siblings.
                    Err(e) if e.code() == windows::core::Error::empty().code() => break,
                    Err(e) => return Err(e.into()),
                };
                if Instant::now() >= self.until {
                    return Err(Error::Timeout);
                }
                if nodes.len() >= limit {
                    return Err(Error::Limit);
                }
                // SAFETY: current and the cache request belong to the same worker.
                child = unsafe {
                    self.walker
                        .GetNextSiblingElementBuildCache(&current, &self.request)
                };
                nodes.push((current, next));
            }
        }
        if *scope == Scope::Window {
            return Ok(nodes.into_iter().map(|(node, _)| node).collect());
        }
        Ok(vec![nodes.swap_remove(found.ok_or(Error::Missing)?).0])
    }
}

impl Session {
    pub(super) fn observe(
        &mut self,
        window: isize,
        query: &Query,
        until: Instant,
    ) -> Result<Vec<Element>, Error> {
        let previous = self.scope.take();
        let old = std::mem::take(&mut self.nodes);
        if query.count == 0 || query.count > 512 || query.depth > 32 {
            return Err(Error::Limit);
        }
        let scope = (window, identity(window)?, query.clone());
        let request = cache(&self.api)?;
        // SAFETY: identity checked the window and both interfaces are local to this MTA.
        let (mut root, walker) = unsafe {
            (
                self.api
                    .ElementFromHandleBuildCache(HWND(window as *mut _), &request)?,
                self.api.ControlViewWalker()?,
            )
        };
        let walk = Walk {
            walker,
            request,
            until,
        };
        if query.scope != Scope::Window {
            root = walk.collect(root, 32, 512, &query.scope)?.remove(0);
        }
        let nodes = walk.collect(root, query.depth, usize::from(query.count), &Scope::Window)?;
        let mut elements = nodes.iter().map(describe).collect::<Result<Vec<_>, _>>()?;
        let fingerprints: Vec<_> = elements
            .iter()
            .map(|e| (e.role, e.automation_id.clone(), e.name.clone()))
            .collect();
        if previous.as_ref() == Some(&scope) {
            for (element, key) in elements.iter_mut().zip(&fingerprints) {
                if unique(fingerprints.iter().filter(|other| *other == key)).is_some()
                    && let Some(bound) = unique(old.iter().filter(|n| &n.fingerprint == key))
                {
                    element.handle = bound.handle.clone();
                }
            }
        }
        self.nodes = nodes
            .into_iter()
            .zip(fingerprints)
            .zip(&elements)
            .map(|((raw, fingerprint), element)| Node {
                raw,
                fingerprint,
                handle: element.handle.clone(),
            })
            .collect();
        self.scope = Some(scope);
        Ok(elements)
    }
}
