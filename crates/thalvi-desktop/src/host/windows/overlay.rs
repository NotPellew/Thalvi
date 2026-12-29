//! The Windows overlay surface: a layered, topmost, non-activating window owned by the overlay's
//! thread, drawn with `UpdateLayeredWindow` from premultiplied pixels.

#![expect(
    unsafe_code,
    reason = "platform: the layered window, DIB and callbacks use Win32 FFI; each block states its safety conditions"
)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::time::Instant;

use ::windows::Win32::Foundation::{
    COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WAIT_TIMEOUT, WPARAM,
};
use ::windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetMonitorInfoW,
    HBITMAP, HDC, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, SelectObject,
};
use ::windows::Win32::System::LibraryLoader::GetModuleHandleW;
use ::windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow,
    MDT_EFFECTIVE_DPI, SetThreadDpiAwarenessContext,
};
use ::windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetCursorPos, HWND_TOPMOST, MA_NOACTIVATE,
    MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostMessageW, QS_ALLINPUT,
    RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE,
    SWP_SHOWWINDOW, SetWindowPos, ShowWindow, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow,
    WM_APP, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use ::windows::core::{HSTRING, w};

use super::Windows;
use crate::host::{HostError, OVERLAY_TITLE, OverlayEvent, OverlayFrame};

/// Posted by an [`OverlayWaker`].
const WM_WAKE: u32 = WM_APP + 1;

thread_local! {
    /// What the window procedure saw, for `wait` to hand on.
    static EVENTS: RefCell<VecDeque<OverlayEvent>> = const { RefCell::new(VecDeque::new()) };
    /// The window's physical pixels per point, for turning a press into points.
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
}

fn failed(cause: impl std::fmt::Display) -> HostError {
    HostError::Unsupported(format!(
        "The status overlay could not open its window: {cause}."
    ))
}

/// Where the overlay goes on Windows: the top of the work area of the monitor under the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OverlayPlan;

impl Windows {
    /// Where the status overlay's window goes.
    ///
    /// # Errors
    /// Never on Windows; the signature matches the Linux desktops'.
    #[expect(
        clippy::unused_self,
        clippy::unnecessary_wraps,
        reason = "one signature for every desktop's host"
    )]
    pub fn overlay_plan(&self) -> Result<OverlayPlan, HostError> {
        Ok(OverlayPlan)
    }
}

impl OverlayPlan {
    /// Opens the hidden window, `width` × `height` points; the calling thread then owns it and
    /// must keep calling [`OverlaySurface::wait`], which runs its messages.
    ///
    /// # Errors
    /// Why Windows gave no window; the overlay then stays off.
    pub fn open(
        self,
        width: f32,
        height: f32,
        takes_clicks: bool,
    ) -> Result<OverlaySurface, HostError> {
        // SAFETY: changes only this thread's awareness, so its window gets real pixels.
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        // SAFETY: the handle of this program's own module.
        let instance = unsafe { GetModuleHandleW(None) }.map_err(failed)?;
        let class = w!("ThalviOverlay");
        let description = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        // SAFETY: `description` outlives the call and names a static class name. A second
        // registration fails harmlessly and the first stays.
        unsafe { RegisterClassW(&raw const description) };
        let mut style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if !takes_clicks {
            style |= WS_EX_TRANSPARENT;
        }
        // SAFETY: a popup of the class registered above, owned by this thread.
        let window = unsafe {
            CreateWindowExW(
                style,
                class,
                &HSTRING::from(OVERLAY_TITLE),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance.into()),
                None,
            )
        }
        .map_err(failed)?;
        // SAFETY: a window this thread just made.
        let dpi = unsafe { GetDpiForWindow(window) };
        let scale = scale_of(dpi);
        SCALE.with(|cell| cell.set(scale));
        let points = (width, height);
        let dib = Dib::new(pixel_size(points, scale))?;
        Ok(OverlaySurface {
            window,
            points,
            scale,
            at: POINT::default(),
            dib,
        })
    }
}

/// Physical pixels per point at `dpi`, never below one.
fn scale_of(dpi: u32) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "an integer DPI; f32 rounds only above 2^24 DPI"
    )]
    let scale = dpi.max(96) as f32 / 96.0;
    scale
}

fn pixel_size(points: (f32, f32), scale: f32) -> SIZE {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "Win32 SIZE holds signed 32-bit pixels; ceil rounds outwards and the cast saturates at i32::MAX"
    )]
    let size = SIZE {
        cx: (points.0 * scale).ceil() as i32,
        cy: (points.1 * scale).ceil() as i32,
    };
    size
}

/// The work area and DPI of the monitor under the cursor; the primary monitor's when the cursor
/// is on another desktop, as during a UAC prompt or on the lock screen.
fn pointer_monitor() -> Result<(RECT, u32), HostError> {
    let mut pointer = POINT::default();
    // SAFETY: fills the POINT that `pointer` points to, which outlives the call.
    let _ = unsafe { GetCursorPos(&raw mut pointer) };
    // SAFETY: takes a point by value; NEAREST always names a monitor.
    let monitor = unsafe { MonitorFromPoint(pointer, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).map_err(failed)?,
        ..Default::default()
    };
    // SAFETY: a monitor handle just returned and a MONITORINFO with its size set, outliving the call.
    unsafe { GetMonitorInfoW(monitor, &raw mut info) }
        .ok()
        .map_err(failed)?;
    let (mut dpi, mut unused) = (0, 0);
    // SAFETY: the same monitor; both outputs outlive the call.
    unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi, &raw mut unused) }
        .map_err(failed)?;
    Ok((info.rcWork, dpi))
}

/// The top-left corner that hangs `size` from the top centre of `area`.
fn top_centre(area: RECT, size: SIZE) -> POINT {
    POINT {
        x: area.left + (area.right - area.left - size.cx) / 2,
        y: area.top,
    }
}

/// A memory DC with a top-down 32-bit DIB selected, and the DIB's pixels.
struct Dib {
    size: SIZE,
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u8,
}

impl Drop for Dib {
    fn drop(&mut self) {
        // SAFETY: this DIB's own DC and bitmap, used by nothing else; the DC goes first so the
        // bitmap is no longer selected into it.
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bitmap.into());
        }
    }
}

impl Dib {
    fn new(size: SIZE) -> Result<Self, HostError> {
        let header = BITMAPINFOHEADER {
            biSize: u32::try_from(size_of::<BITMAPINFOHEADER>()).map_err(failed)?,
            biWidth: size.cx,
            biHeight: -size.cy,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let info = BITMAPINFO {
            bmiHeader: header,
            ..Default::default()
        };
        // SAFETY: a memory DC compatible with the screen, deleted with the DIB.
        let dc = unsafe { CreateCompatibleDC(None) };
        let mut bits: *mut c_void = std::ptr::null_mut();
        // SAFETY: `info` describes the DIB and outlives the call; `bits` receives its pixels.
        let bitmap = match unsafe {
            CreateDIBSection(
                Some(dc),
                &raw const info,
                DIB_RGB_COLORS,
                &raw mut bits,
                None,
                0,
            )
        } {
            Ok(bitmap) => bitmap,
            Err(error) => {
                // SAFETY: the DC made above, which nothing else holds.
                let _ = unsafe { DeleteDC(dc) };
                return Err(failed(error));
            }
        };
        // SAFETY: both handles were just made; the bitmap stays selected until the DC is deleted.
        unsafe { SelectObject(dc, bitmap.into()) };
        let dib = Self {
            size,
            dc,
            bitmap,
            bits: bits.cast(),
        };
        if dib.bits.is_null() {
            return Err(failed("no pixels for the window"));
        }
        Ok(dib)
    }
}

/// Wakes the overlay's thread from any thread.
#[derive(Clone, Copy, Debug)]
pub struct OverlayWaker(isize);

impl OverlayWaker {
    pub fn wake(&self) {
        // SAFETY: posting to a window by handle; a closed window just drops the message.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.0 as *mut c_void)),
                WM_WAKE,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }
}

/// The status overlay's window: hidden until shown, never activated.
pub struct OverlaySurface {
    window: HWND,
    /// The overlay's size in points.
    points: (f32, f32),
    scale: f32,
    at: POINT,
    dib: Dib,
}

impl OverlaySurface {
    #[must_use]
    pub fn waker(&self) -> OverlayWaker {
        OverlayWaker(self.window.0 as isize)
    }

    /// Physical pixels per point; frames are drawn at this scale.
    #[must_use]
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Moves the hidden window to the top of the work area of the monitor under the cursor, and
    /// returns that monitor's physical pixels per point, at which the next frame must be drawn.
    ///
    /// # Errors
    /// Why Windows named no monitor or no pixels for it.
    pub fn place(&mut self) -> Result<f32, HostError> {
        let (area, dpi) = pointer_monitor()?;
        let scale = scale_of(dpi);
        if scale.to_bits() != self.scale.to_bits() {
            self.dib = Dib::new(pixel_size(self.points, scale))?;
            self.scale = scale;
            SCALE.with(|cell| cell.set(scale));
        }
        self.at = top_centre(area, self.dib.size);
        Ok(self.scale)
    }

    /// Shows `frame` on a window that was hidden, re-asserting topmost Z-order without taking
    /// focus.
    ///
    /// # Errors
    /// Why Windows did not take the frame or show the window.
    pub fn show(&mut self, frame: &OverlayFrame) -> Result<(), HostError> {
        self.present(frame)?;
        // Windows can leave a hidden WS_EX_TOPMOST window behind normal windows after lock, sleep
        // or display changes; SWP_NOOWNERZORDER lets SetWindowPos promote it without taking focus.
        // SAFETY: this thread's own window; SWP_NOACTIVATE leaves the focus where it is.
        unsafe {
            SetWindowPos(
                self.window,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            )
        }
        .map_err(failed)
    }

    /// Replaces what the window shows.
    ///
    /// # Errors
    /// Why Windows did not take the frame.
    pub fn present(&mut self, frame: &OverlayFrame) -> Result<(), HostError> {
        let fits = i32::try_from(frame.width) == Ok(self.dib.size.cx)
            && i32::try_from(frame.height) == Ok(self.dib.size.cy);
        if !fits {
            return Err(failed("a frame of the wrong size"));
        }
        // SAFETY: `bits` holds the DIB's width × height × 4 bytes while it lives, and the frame
        // has exactly that many.
        unsafe {
            std::ptr::copy_nonoverlapping(frame.bgra.as_ptr(), self.dib.bits, frame.bgra.len());
        }
        let blend = BLENDFUNCTION {
            BlendOp: u8::try_from(AC_SRC_OVER).unwrap_or(0),
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: u8::try_from(AC_SRC_ALPHA).unwrap_or(1),
        };
        let origin = POINT::default();
        // SAFETY: this thread's window and memory DC; every pointer outlives the call.
        unsafe {
            UpdateLayeredWindow(
                self.window,
                None,
                Some(&raw const self.at),
                Some(&raw const self.dib.size),
                Some(self.dib.dc),
                Some(&raw const origin),
                COLORREF(0),
                Some(&raw const blend),
                ULW_ALPHA,
            )
        }
        .map_err(failed)
    }

    pub fn hide(&mut self) {
        // SAFETY: this thread's own window.
        let _ = unsafe { ShowWindow(self.window, SW_HIDE) };
    }

    /// Runs the window's messages until a press, a wake or `deadline`; with no deadline, until
    /// one of the first two.
    pub fn wait(&mut self, deadline: Option<Instant>) -> OverlayEvent {
        loop {
            let mut message = MSG::default();
            // SAFETY: drains this thread's queue into its own window procedure.
            while unsafe { PeekMessageW(&raw mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                // SAFETY: a message just taken from this thread's queue.
                unsafe {
                    let _ = TranslateMessage(&raw const message);
                    DispatchMessageW(&raw const message);
                }
            }
            if let Some(event) = EVENTS.with(|events| events.borrow_mut().pop_front()) {
                return event;
            }
            let timeout = match deadline {
                None => u32::MAX,
                Some(at) => {
                    let left = at.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return OverlayEvent::Due;
                    }
                    u32::try_from(left.as_millis())
                        .unwrap_or(u32::MAX - 1)
                        .max(1)
                }
            };
            // SAFETY: waits on this thread's queue only.
            if unsafe { MsgWaitForMultipleObjects(None, false, timeout, QS_ALLINPUT) }
                == WAIT_TIMEOUT
                && deadline.is_some_and(|at| Instant::now() >= at)
            {
                return OverlayEvent::Due;
            }
        }
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => LRESULT(isize::try_from(MA_NOACTIVATE).unwrap_or_default()),
        WM_LBUTTONDOWN => {
            #[expect(clippy::cast_possible_truncation, reason = "the low and high words")]
            let (x, y) = (lparam.0 as i16, (lparam.0 >> 16) as i16);
            let scale = SCALE.with(Cell::get);
            push(OverlayEvent::Press {
                x: f32::from(x) / scale,
                y: f32::from(y) / scale,
            });
            LRESULT(0)
        }
        WM_WAKE => {
            push(OverlayEvent::Woken);
            LRESULT(0)
        }
        // SAFETY: the default handling of every other message for this window.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

fn push(event: OverlayEvent) {
    EVENTS.with(|events| events.borrow_mut().push_back(event));
}

#[cfg(test)]
mod tests {
    use ::windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use ::windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GW_HWNDNEXT, GWL_EXSTYLE, GetWindow, GetWindowLongW, GetWindowRect,
        HWND_NOTOPMOST, IsWindowVisible, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE,
    };

    use super::*;

    /// Whether `upper` sits ahead of `lower` in Windows' Z-order.
    fn above(upper: HWND, lower: HWND) -> bool {
        let mut cursor = upper;
        // SAFETY: GetWindow walks the live Z-order and returns Err at its end.
        while let Ok(next) = unsafe { GetWindow(cursor, GW_HWNDNEXT) } {
            if next == lower {
                return true;
            }
            cursor = next;
        }
        false
    }

    #[test]
    fn showing_reasserts_topmost_without_activating_after_demotion() {
        let mut surface = OverlayPlan.open(10.0, 10.0, true).expect("overlay opens");
        surface
            .place()
            .expect("the overlay finds the cursor's monitor");
        let width = u32::try_from(surface.dib.size.cx).expect("positive width");
        let height = u32::try_from(surface.dib.size.cy).expect("positive height");
        let bytes = usize::try_from(width * height * 4).expect("frame bytes");
        let frame = OverlayFrame {
            width,
            height,
            bgra: vec![0; bytes],
        };
        // SAFETY: STATIC is a system window class, so no module handle or registration is needed.
        let other = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("Thalvi overlay test"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        }
        .expect("normal test window is created");
        // SAFETY: `other` belongs to this thread.
        let _ = unsafe { ShowWindow(other, SW_SHOWNOACTIVATE) };
        // SAFETY: both windows belong to this thread; demote the hidden overlay behind `other`.
        unsafe {
            SetWindowPos(
                surface.window,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .expect("overlay demotes");
            SetWindowPos(
                surface.window,
                Some(other),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .expect("overlay moves behind normal window");
        }
        assert!(!above(surface.window, other));

        surface.show(&frame).expect("overlay shows");

        // SAFETY: reads state of windows owned by this thread.
        let (visible, active, topmost) = unsafe {
            (
                IsWindowVisible(surface.window).as_bool(),
                GetActiveWindow() == surface.window,
                GetWindowLongW(surface.window, GWL_EXSTYLE).cast_unsigned() & WS_EX_TOPMOST.0 != 0,
            )
        };
        let raised = above(surface.window, other);
        let mut placed = RECT::default();
        // SAFETY: this thread's window and a RECT that outlives the call.
        unsafe { GetWindowRect(surface.window, &raw mut placed) }.expect("the overlay has a rect");
        let (area, _) = pointer_monitor().expect("the cursor's monitor");
        let hangs = top_centre(area, surface.dib.size);

        surface.hide();
        // SAFETY: reads visibility of the window owned by this thread.
        let hidden = unsafe { !IsWindowVisible(surface.window).as_bool() };
        // SAFETY: both windows belong to this thread and are not used afterwards.
        unsafe {
            DestroyWindow(surface.window).expect("overlay window is destroyed");
            DestroyWindow(other).expect("normal window is destroyed");
        }

        assert!(visible, "overlay must be visible after show");
        assert!(!active, "overlay must not take focus on show");
        assert!(topmost, "overlay must regain WS_EX_TOPMOST on show");
        assert!(raised, "overlay must rise above normal windows on show");
        assert!(hidden, "overlay must hide when asked");
        assert_eq!(
            (placed.left, placed.top),
            (hangs.x, hangs.y),
            "overlay must hang from the top centre of the cursor's monitor's work area"
        );
    }
}
