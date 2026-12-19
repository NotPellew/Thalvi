//! Bounded control-view traversal and re-binding within one window and scope.

use super::effect::Value;
use super::{Element, Error, Handle, Node, Query, Session, identity};
use crate::host::uia::{Pattern, Scope, State, worker::unique};
use std::time::Instant;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    IUIAutomation, IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationTreeWalker,
    TreeScope_Descendants, UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId,
    UIA_ControlTypePropertyId, UIA_DocumentControlTypeId, UIA_HasKeyboardFocusPropertyId,
    UIA_HelpTextPropertyId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_NamePropertyId, UIA_PATTERN_ID,
    UIA_ScrollItemPatternId, UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId,
    UIA_TogglePatternId, UIA_ToggleToggleStatePropertyId, UIA_ValuePatternId,
    UIA_ValueValuePropertyId,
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
            UIA_HelpTextPropertyId,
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

fn describe(raw: &IUIAutomationElement, parent: Option<usize>) -> Result<Element, Error> {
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
            parent,
            handle: Handle(std::sync::Arc::default()),
            role: raw.CachedControlType()?.0,
            name: raw.CachedName()?.to_string(),
            help: raw.CachedHelpText()?.to_string(),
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

fn scope_root(
    api: &IUIAutomation,
    window: IUIAutomationElement,
    scope: &Scope,
    request: &IUIAutomationCacheRequest,
) -> Result<IUIAutomationElement, Error> {
    let (role, name, id) = match scope {
        Scope::Window | Scope::SearchResults(_) => return Ok(window),
        Scope::Document => (Some(UIA_DocumentControlTypeId.0), None, None),
        Scope::Container {
            role: None,
            name: None,
            automation_id: None,
        } => return Err(Error::Ambiguous),
        Scope::Container {
            role,
            name,
            automation_id,
        } => (*role, name.as_deref(), automation_id.as_deref()),
    };
    // SAFETY: the conditions and window belong to this client. Only the unique match is cached.
    unsafe {
        let mut condition = api.ControlViewCondition()?;
        for (property, value) in [
            (UIA_ControlTypePropertyId, role.map(VARIANT::from)),
            (UIA_NamePropertyId, name.map(VARIANT::from)),
            (UIA_AutomationIdPropertyId, id.map(VARIANT::from)),
        ] {
            if let Some(value) = value {
                let predicate = api.CreatePropertyCondition(property, &value)?;
                condition = api.CreateAndCondition(&condition, &predicate)?;
            }
        }
        let matches = window.FindAll(TreeScope_Descendants, &condition)?;
        match matches.Length()? {
            0 => Err(Error::Missing),
            1 => Ok(matches.GetElement(0)?.BuildUpdatedCache(request)?),
            _ => Err(Error::Ambiguous),
        }
    }
}

struct Walk<'a> {
    api: &'a IUIAutomation,
    walker: IUIAutomationTreeWalker,
    request: IUIAutomationCacheRequest,
    until: Instant,
}

impl Walk<'_> {
    fn result_roots(
        &self,
        root: &IUIAutomationElement,
        query: &str,
        depth: u8,
        limit: usize,
    ) -> Result<Vec<(IUIAutomationElement, u8, Option<usize>)>, Error> {
        use windows::Win32::UI::Accessibility::{
            UIA_ButtonControlTypeId, UIA_ComboBoxControlTypeId, UIA_DataGridControlTypeId,
            UIA_EditControlTypeId, UIA_TextControlTypeId,
        };
        // SAFETY: all conditions, cached children and the root belong to this worker.
        unsafe {
            let role = |id: i32| {
                self.api
                    .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(id))
            };
            let mut condition = role(UIA_DataGridControlTypeId.0)?;
            for id in [
                UIA_ButtonControlTypeId,
                UIA_ComboBoxControlTypeId,
                UIA_TextControlTypeId,
                UIA_EditControlTypeId,
                UIA_DocumentControlTypeId,
            ] {
                condition = self.api.CreateOrCondition(&condition, &role(id.0)?)?;
            }
            let matches =
                root.FindAllBuildCache(TreeScope_Descendants, &condition, &self.request)?;
            let count = matches.Length()?;

            let mut roots = Vec::new();
            for index in 0..count {
                if Instant::now() >= self.until {
                    return Err(Error::Timeout);
                }
                let item = matches.GetElement(index)?;
                let level = if item.CachedControlType()? == UIA_DataGridControlTypeId {
                    0
                } else {
                    if crate::host::spotify::rows::ready(query, &[describe(&item, None)?])
                        == Ok(false)
                    {
                        continue;
                    }
                    depth
                };
                if roots.len() >= limit {
                    return Err(Error::Limit);
                }
                roots.push((item, level, None));
            }
            Ok(roots)
        }
    }

    fn collect(
        &self,
        root: IUIAutomationElement,
        scope: &Scope,
        depth: u8,
        limit: usize,
    ) -> Result<Vec<(IUIAutomationElement, Option<usize>)>, Error> {
        let mut nodes = if let Scope::SearchResults(query) = scope {
            self.result_roots(&root, query, depth, limit)?
        } else {
            vec![(root, 0, None)]
        };
        let mut index = 0;
        while index < nodes.len() {
            let (node, level, _) = &nodes[index];
            index += 1;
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
                nodes.push((current, next, Some(index - 1)));
            }
        }
        Ok(nodes
            .into_iter()
            .map(|(node, _, parent)| (node, parent))
            .collect())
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
        if query.count == 0 || query.count > query.scope.max_count() || query.depth > 32 {
            return Err(Error::Limit);
        }
        let scope = (window, identity(window)?, query.clone());
        let request = cache(&self.api)?;
        // SAFETY: identity checked the window and both interfaces are local to this MTA.
        let (root, walker) = unsafe {
            (
                self.api
                    .ElementFromHandleBuildCache(HWND(window as *mut _), &request)?,
                self.api.ControlViewWalker()?,
            )
        };
        let walk = Walk {
            api: &self.api,
            walker,
            request,
            until,
        };
        let root = scope_root(&self.api, root, &query.scope, &walk.request)?;
        let nodes = walk.collect(root, &query.scope, query.depth, usize::from(query.count))?;
        let mut elements = nodes
            .iter()
            .map(|(node, parent)| describe(node, *parent))
            .collect::<Result<Vec<_>, _>>()?;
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
            .map(|(((raw, parent), fingerprint), element)| Node {
                parent,
                raw,
                fingerprint,
                handle: element.handle.clone(),
            })
            .collect();
        self.scope = Some(scope);
        Ok(elements)
    }
}
