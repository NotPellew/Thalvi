//! Reads which entry an app's open menu selects, through UI Automation, so Thalvi picks only what it saw.

#![expect(
    unsafe_code,
    reason = "platform: UI Automation needs COM FFI; each block states its safety conditions"
)]

use std::ffi::c_void;

use ::windows::Win32::Foundation::HWND;
use ::windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use ::windows::Win32::System::Variant::VARIANT;
use ::windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement,
    IUIAutomationSelectionItemPattern, TreeScope_Descendants, UIA_ListControlTypeId,
    UIA_ListItemControlTypeId, UIA_NamePropertyId, UIA_SelectionItemPatternId,
};
use ::windows::core::{IUnknown, Interface};

use super::Hwnd;

/// No UI Automation call may hang a poll past this many milliseconds.
const TIMEOUT_MS: u32 = 250;

struct Apartment;

impl Apartment {
    fn enter() -> Option<Self> {
        // SAFETY: nothing is reserved, and this thread uses COM outside a window's message loop.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .ok()?;
        Some(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: this undoes the one successful initialisation on this thread, exactly once.
        unsafe { CoUninitialize() };
    }
}

/// The name of the selected list item in `window`'s list named `list`.
pub(super) fn selected(window: Hwnd, list: &str) -> Option<String> {
    let _apartment = Apartment::enter()?;
    // SAFETY: CUIAutomation8 is the documented local client that implements IUIAutomation2; no
    // outer object is aggregated.
    let automation: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation8, None::<&IUnknown>, CLSCTX_ALL) }.ok()?;
    let bounded = automation.cast::<IUIAutomation2>().ok()?;
    // SAFETY: plain timeouts on the client made above; they stop a hung app blocking a poll.
    unsafe {
        bounded
            .SetConnectionTimeout(TIMEOUT_MS)
            .and_then(|()| bounded.SetTransactionTimeout(TIMEOUT_MS))
    }
    .ok()?;
    // SAFETY: the handle is only read; UI Automation fails cleanly for a window that is gone.
    let root = unsafe { automation.ElementFromHandle(HWND(window as *mut c_void)) }.ok()?;
    // SAFETY: the client is live; the VARIANT outlives the call.
    let named =
        unsafe { automation.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(list)) }
            .ok()?;
    // SAFETY: the root and condition are live elements of this client.
    let named = unsafe { root.FindAll(TreeScope_Descendants, &named) }.ok()?;
    // SAFETY: `named` is a live array of this client.
    let count = unsafe { named.Length() }.ok()?;
    // Other controls, such as a sidebar button, can share the menu's name.
    let menu = (0..count).find_map(|index| {
        // SAFETY: `index` is below the array's length; the element is only read.
        let element = unsafe { named.GetElement(index) }.ok()?;
        // SAFETY: as above.
        (unsafe { element.CurrentControlType() }.ok()? == UIA_ListControlTypeId).then_some(element)
    })?;
    // SAFETY: the client is live.
    let all = unsafe { automation.CreateTrueCondition() }.ok()?;
    // SAFETY: the menu and condition are live elements of this client; items sit inside groups.
    let items = unsafe { menu.FindAll(TreeScope_Descendants, &all) }.ok()?;
    // SAFETY: `items` is a live array of this client.
    let count = unsafe { items.Length() }.ok()?;
    (0..count).find_map(|index| {
        // SAFETY: `index` is below the array's length.
        let item = unsafe { items.GetElement(index) }.ok()?;
        is_selected_item(&item).then(|| {
            // SAFETY: `item` is a live element of this client.
            unsafe { item.CurrentName() }
                .ok()
                .map(|name| name.to_string())
        })?
    })
}

fn is_selected_item(item: &IUIAutomationElement) -> bool {
    // SAFETY: `item` is a live element; the pattern is only read.
    unsafe {
        item.CurrentControlType()
            .is_ok_and(|kind| kind == UIA_ListItemControlTypeId)
            && item
                .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(
                    UIA_SelectionItemPatternId,
                )
                .and_then(|pattern| pattern.CurrentIsSelected())
                .is_ok_and(|selected| selected.as_bool())
    }
}
