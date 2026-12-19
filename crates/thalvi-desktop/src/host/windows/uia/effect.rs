//! Element-scoped property events and the single read allowed after a silent provider.

use super::{Action, Effect, Error, Handle, Node, Outcome, Session, field, identity};
use crate::host::uia::{
    State,
    worker::{confirm, dispatch},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_BSTR, VT_I4};
use windows::Win32::UI::Accessibility::{
    IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationPropertyChangedEventHandler,
    IUIAutomationPropertyChangedEventHandler_Impl, IUIAutomationScrollItemPattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern,
    TreeScope_Element, UIA_E_ELEMENTNOTENABLED, UIA_HasKeyboardFocusPropertyId,
    UIA_InvokePatternId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
    UIA_IsPasswordPropertyId, UIA_NamePropertyId, UIA_PROPERTY_ID, UIA_ScrollItemPatternId,
    UIA_SelectionItemIsSelectedPropertyId, UIA_SelectionItemPatternId, UIA_TogglePatternId,
    UIA_ToggleToggleStatePropertyId, UIA_ValuePatternId, UIA_ValueValuePropertyId,
};
use windows::core::{BSTR, Ref, implement};

#[derive(PartialEq)]
pub(super) enum Value {
    Text(String),
    Bool(bool),
    Number(i32),
}

impl Value {
    pub(super) fn decode(value: &VARIANT) -> Option<Self> {
        // SAFETY: only access the VARIANT arm identified by its COM type tag.
        unsafe {
            let data = &value.Anonymous.Anonymous;
            match data.vt {
                VT_BSTR => Some(Self::Text(data.Anonymous.bstrVal.to_string())),
                VT_I4 => Some(Self::Number(data.Anonymous.lVal)),
                VT_BOOL => Some(Self::Bool(data.Anonymous.boolVal.0 != 0)),
                _ => None,
            }
        }
    }
}

fn expected(effect: &Effect) -> Option<(Option<&Handle>, UIA_PROPERTY_ID, Value)> {
    Some(match effect {
        Effect::MediaPlayback => return None,
        Effect::WindowName(s) => (None, UIA_NamePropertyId, Value::Text(s.clone())),
        Effect::Name(h, s) => (Some(h), UIA_NamePropertyId, Value::Text(s.clone())),
        Effect::Value(h, s) => (Some(h), UIA_ValueValuePropertyId, Value::Text(s.clone())),
        Effect::State(h, State::Toggled, on) => (
            Some(h),
            UIA_ToggleToggleStatePropertyId,
            Value::Number(i32::from(*on)),
        ),
        Effect::State(h, state, on) => (
            Some(h),
            match state {
                State::Enabled => UIA_IsEnabledPropertyId,
                State::Offscreen => UIA_IsOffscreenPropertyId,
                State::Focused => UIA_HasKeyboardFocusPropertyId,
                State::Password => UIA_IsPasswordPropertyId,
                State::Selected => UIA_SelectionItemIsSelectedPropertyId,
                State::Toggled => UIA_ToggleToggleStatePropertyId,
            },
            Value::Bool(*on),
        ),
    })
}

mod callback {
    #![expect(
        clippy::ref_as_ptr,
        clippy::inline_always,
        reason = "platform: windows #[implement] generates raw pointer conversions and inline COM methods"
    )]
    use super::{
        Arc, AtomicBool, IUIAutomationElement, IUIAutomationPropertyChangedEventHandler,
        IUIAutomationPropertyChangedEventHandler_Impl, Ordering, Ref, UIA_PROPERTY_ID, VARIANT,
        Value, implement, mpsc,
    };
    #[implement(IUIAutomationPropertyChangedEventHandler)]
    pub(super) struct Changed {
        pub(super) property: UIA_PROPERTY_ID,
        pub(super) value: Arc<Value>,
        pub(super) armed: Arc<AtomicBool>,
        pub(super) send: mpsc::SyncSender<std::time::Instant>,
    }

    impl IUIAutomationPropertyChangedEventHandler_Impl for Changed_Impl {
        fn HandlePropertyChangedEvent(
            &self,
            _: Ref<IUIAutomationElement>,
            id: UIA_PROPERTY_ID,
            new: &VARIANT,
        ) -> windows::core::Result<()> {
            if self.armed.load(Ordering::Acquire)
                && self.property == id
                && Value::decode(new).as_ref() == Some(&self.value)
            {
                let _ = self.send.try_send(std::time::Instant::now());
            }
            Ok(())
        }
    }
}

type Primitive<'a> = Box<dyn FnOnce() -> windows::core::Result<()> + 'a>;

fn primitive<'a>(node: &'a Node, action: &Action) -> Option<Primitive<'a>> {
    let raw = &node.raw;
    // SAFETY: each cached pattern is queried for its own interface and held through dispatch.
    unsafe {
        Some(match action {
            Action::Invoke => {
                let p = raw
                    .GetCachedPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .ok()?;
                Box::new(move || p.Invoke())
            }
            Action::SetValue(text) => {
                let p = raw
                    .GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok()?;
                let text = BSTR::from(text.as_str());
                Box::new(move || p.SetValue(&text))
            }
            Action::Focus => Box::new(|| raw.SetFocus()),
            Action::Select => {
                let p = raw
                    .GetCachedPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )
                    .ok()?;
                Box::new(move || p.Select())
            }
            Action::ScrollIntoView => {
                let p = raw
                    .GetCachedPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
                    .ok()?;
                Box::new(move || p.ScrollIntoView())
            }
            Action::Toggle => {
                let p = raw
                    .GetCachedPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .ok()?;
                Box::new(move || p.Toggle())
            }
        })
    }
}

impl Session {
    fn verify_row(&self, button: &Node, until: Instant) -> Result<(), Error> {
        use windows::Win32::UI::Accessibility::{
            UIA_DataGridControlTypeId, UIA_HyperlinkControlTypeId,
        };
        let row_of = |node: &Node| {
            let mut index = node.parent?;
            while let Some(parent) = self.nodes[index].parent {
                if self.nodes[parent].fingerprint.0 == UIA_DataGridControlTypeId.0 {
                    return Some(index);
                }
                index = parent;
            }
            None
        };
        let row = row_of(button).ok_or(Error::Missing)?;
        let links = self
            .nodes
            .iter()
            .filter(|n| n.fingerprint.0 == UIA_HyperlinkControlTypeId.0 && row_of(n) == Some(row));
        // SAFETY: compare the retained row, links and button on the observing MTA before Invoke.
        unsafe {
            let walker = self.api.ControlViewWalker()?;
            for node in links.take(2).chain([button]) {
                if node.raw.CurrentName()? != node.fingerprint.2 {
                    return Err(Error::Missing);
                }
                let mut child = node;
                while let Some(index) = child.parent {
                    if Instant::now() >= until {
                        return Err(Error::Timeout);
                    }
                    let live = walker.GetParentElement(&child.raw)?;
                    let parent = &self.nodes[index];
                    if !self.api.CompareElements(&live, &parent.raw)?.as_bool() {
                        return Err(Error::Missing);
                    }
                    if index == row {
                        break;
                    }
                    child = parent;
                }
            }
        }
        Ok(())
    }

    pub(super) fn act(
        &self,
        target: &Handle,
        action: &Action,
        effect: &Effect,
        stopped: &dyn Fn() -> bool,
        until: Instant,
        claimed: &AtomicBool,
    ) -> Result<Outcome, Error> {
        if stopped() {
            return Ok(Outcome::Cancelled);
        }
        let (window, bound, _) = self.scope.as_ref().ok_or(Error::Missing)?;
        let node = self.resolve(target)?;
        let Some((other, property, value)) = expected(effect) else {
            if !matches!(action, Action::Invoke)
                || field::root_of(&self.api, &node.raw, until) != Some(*window)
                || identity(*window)?.ne(bound)
            {
                return Err(Error::Missing);
            }
            self.verify_row(node, until)?;
            // SAFETY: this is the retained button in the original window on the same MTA.
            unsafe {
                if !node.raw.CurrentIsEnabled()?.as_bool() {
                    return Err(Error::Disabled);
                }
            }
            let perform = primitive(node, action).ok_or(Error::Unsupported)?;
            return dispatch(until, claimed, stopped, || {
                let _ = perform();
                Ok(Outcome::Unknown)
            });
        };
        let window_element;
        let source = if let Some(handle) = other {
            &self.resolve(handle)?.raw
        } else {
            // SAFETY: this is the HWND of the observed scope, checked again before dispatch.
            window_element = unsafe { self.api.ElementFromHandle(HWND(*window as *mut _)) }?;
            &window_element
        };
        let perform = primitive(node, action).ok_or(Error::Unsupported)?;
        let (send, event) = mpsc::sync_channel(1);
        let armed = Arc::new(AtomicBool::new(false));
        let value = Arc::new(value);
        let handler: IUIAutomationPropertyChangedEventHandler = callback::Changed {
            property,
            value: Arc::clone(&value),
            armed: Arc::clone(&armed),
            send,
        }
        .into();
        // SAFETY: TreeScope_Element restricts callbacks to this exact bound target. The handler
        // owns only thread-safe data and remains live through removal, even on a silent provider.
        let listening = unsafe {
            self.api.AddPropertyChangedEventHandlerNativeArray(
                source,
                TreeScope_Element,
                None,
                &handler,
                &[property],
            )
        }
        .is_ok();
        let result = (|| {
            if field::root_of(&self.api, &node.raw, until) != Some(*window)
                || field::root_of(&self.api, source, until) != Some(*window)
                || identity(*window)?.ne(bound)
            {
                return Err(Error::Missing);
            }
            // SAFETY: the target is held by this session and was just checked against its window.
            if !unsafe { node.raw.CurrentIsEnabled() }?.as_bool() {
                return Err(Error::Disabled);
            }
            let read = || {
                // SAFETY: this reads the declared property of the held element, without UIA defaults.
                let current = unsafe { source.GetCurrentPropertyValueEx(property, true) }?;
                Value::decode(&current).ok_or(Error::Unsupported)
            };
            if read()? == *value {
                return Err(Error::AlreadySatisfied);
            }
            dispatch(until, claimed, stopped, || {
                let event_until = Instant::now() + Duration::from_millis(100);
                armed.store(true, Ordering::Release);
                if let Err(e) = perform() {
                    return Ok(if e.code().0.cast_unsigned() == UIA_E_ELEMENTNOTENABLED {
                        Outcome::NotApplied
                    } else {
                        Outcome::Unknown
                    });
                }
                Ok(confirm(&event, event_until, until, || {
                    read().is_ok_and(|v| v == *value)
                }))
            })
        })();
        if listening {
            // SAFETY: remove precisely the subscription installed on this MTA above.
            let _ = unsafe { self.api.RemovePropertyChangedEventHandler(source, &handler) };
        }
        result
    }
}
