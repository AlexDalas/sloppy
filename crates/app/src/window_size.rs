//! Windows: the window's size across monitors with different scaling.
//!
//! Seen on a test laptop (125%) under a monitor (100%), 8 Dec 2026:
//!
//! - Slint 1.19 gives winit the minimum size in physical pixels, worked out
//!   once at the scale of the monitor the window opened on. On the other
//!   monitor that minimum was wrong, and the window ended up smaller than
//!   the app's minimum (huge text boxes). winit keeps a minimum given in
//!   logical units and converts it per monitor, so it is given that way.
//!   Slint sets it again only when the window's size constraints change,
//!   which they do not (they are fixed in `app.slint`).
//! - Dragged across the edge between the monitors, the window flipped
//!   between the two scales, jumped sideways and grew for a moment. Windows
//!   picks the moment to change the scale by where the *resized* window
//!   would be, but winit 0.30 then sized and placed it its own way: a few
//!   pixels off Windows' size, and pushed back towards the monitor it came
//!   from when it straddled the edge. That put most of it back on the old
//!   monitor, and the scale changed back. Now (`native`) Windows is
//!   told beforehand the size winit will give the window, and winit's move
//!   lands on exactly the rectangle Windows suggested, as browsers do: one
//!   scale change per crossing, the window grows or shrinks around the
//!   mouse pointer and keeps its size in app units.

use slint::ComponentHandle;
use slint::winit_030::{WinitWindowAccessor, winit};
use sloppy_ui::{AppWindow, Theme};
use winit::dpi::LogicalSize;

pub fn manage(ui: &AppWindow) {
    let theme = ui.global::<Theme>();
    let min = LogicalSize::new(
        f64::from(theme.get_window_min_width()),
        f64::from(theme.get_window_min_height()),
    );
    // Once the window exists: the minimum, the opening size and place, and
    // the scale changes.
    let weak = ui.as_weak();
    let started = slint::spawn_local(async move {
        let Some(ui) = weak.upgrade() else { return };
        // Waits until the window exists (it is made when the loop starts).
        match ui.window().winit_window().await {
            Ok(w) => {
                w.set_min_inner_size(Some(min));
                match crate::media_keys::window_handle(ui.window()) {
                    Some(hwnd) => {
                        fit_to_screen(&w, hwnd, min);
                        native::install(hwnd);
                    }
                    None => tracing::warn!("no native window to place"),
                }
            }
            Err(e) => tracing::warn!(error = %e, "no window to size"),
        }
    });
    if let Err(e) = started {
        tracing::warn!(error = %e, "window sizing not started");
    }
}

/// The opening size (`Theme.window-*`, 1100 x 720) needs a large screen. On a
/// smaller one (a test 1366 x 768 laptop at 125% has about 1093 x 566 app
/// units above the taskbar) the window would run off it: shrink it to fit,
/// never below the minimum. Then centre it.
///
/// Both use the monitor's work area (the screen less the taskbar, wherever
/// the taskbar is), so the title bar is never under it. Windows' own spot
/// cascades down-right and put the bottom of the window under the taskbar
/// (8 Dec 2026).
fn fit_to_screen(w: &winit::window::Window, hwnd: *mut std::ffi::c_void, min: LogicalSize<f64>) {
    let Some(work) = native::work_area(hwnd) else {
        return;
    };
    let scale = w.scale_factor();
    // Frame and title bar, in pixels.
    let (o, i) = (w.outer_size(), w.inner_size());
    let frame_w = f64::from(o.width.saturating_sub(i.width));
    let frame_h = f64::from(o.height.saturating_sub(i.height));
    let (work_w, work_h) = (
        f64::from(work.right - work.left),
        f64::from(work.bottom - work.top),
    );
    let now = i.to_logical::<f64>(scale);
    let fit = LogicalSize::new(
        now.width.min((work_w - frame_w) / scale).max(min.width),
        now.height.min((work_h - frame_h) / scale).max(min.height),
    );
    if (fit.width - now.width).abs() >= 1.0 || (fit.height - now.height).abs() >= 1.0 {
        tracing::info!(
            width = fit.width,
            height = fit.height,
            "window fitted to a small screen"
        );
        let _ = w.request_inner_size(fit);
    }
    let inner = fit.to_physical::<f64>(scale);
    let (outer_w, outer_h) = (inner.width + frame_w, inner.height + frame_h);
    let x = f64::from(work.left) + ((work_w - outer_w) / 2.0).max(0.0);
    let y = f64::from(work.top) + ((work_h - outer_h) / 2.0).max(0.0);
    w.set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
}

/// The monitor's work area, and scale changes seen ahead of winit (a
/// window subclass):
///
/// - `WM_GETDPISCALEDSIZE`: Windows asks what size the window will take at
///   the new scale, and decides from that when to change it. Answered with
///   winit's size (the same size in app units), not Windows' guess.
/// - `WM_DPICHANGED`: winit handles it. Its move of the window
///   (`WM_WINDOWPOSCHANGING`, while that runs) is set to the rectangle
///   Windows suggested, which is on the new monitor and keeps the mouse
///   pointer at the same spot of the title bar.
///
/// Tied to winit 0.30's handling (pinned through Slint 1.19).
mod native {
    use std::cell::Cell;
    use std::ffi::c_void;

    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, RECT, SIZE, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GWL_STYLE, GetClientRect, GetMenu, GetWindowLongW, IsZoomed, SWP_NOMOVE,
        SWP_NOSIZE, WINDOWPOS, WM_DPICHANGED, WM_GETDPISCALEDSIZE, WM_NCDESTROY,
        WM_WINDOWPOSCHANGING,
    };

    /// Our subclass among any others on the window.
    const SUBCLASS_ID: usize = 0x5C0D;

    thread_local! {
        /// Windows' rectangle for the window while winit handles a scale
        /// change.
        static SUGGESTED: Cell<Option<RECT>> = const { Cell::new(None) };
    }

    /// The work area (screen less taskbar) of the window's monitor, in
    /// pixels.
    pub fn work_area(hwnd: *mut c_void) -> Option<RECT> {
        let empty = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        let mut info = MONITORINFO {
            cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).ok()?,
            rcMonitor: empty,
            rcWork: empty,
            dwFlags: 0,
        };
        // SAFETY: `hwnd` is the app's live window; `info` is a MONITORINFO
        // with its size set.
        let ok = unsafe {
            let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
            GetMonitorInfoW(monitor, &mut info)
        };
        let r = info.rcWork;
        (ok != 0 && r.right > r.left && r.bottom > r.top).then_some(r)
    }

    pub fn install(hwnd: *mut c_void) {
        // SAFETY: `hwnd` is the app's live window, and this is its thread;
        // the subclass removes itself when the window is destroyed.
        let ok = unsafe { SetWindowSubclass(hwnd, Some(proc), SUBCLASS_ID, 0) };
        if ok == 0 {
            tracing::warn!("could not follow the window's scale changes");
        }
    }

    unsafe extern "system" fn proc(
        hwnd: *mut c_void,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        // SAFETY (whole body): Windows calls this with a live window, and
        // `lparam` points to what the message says: a SIZE to fill in, the
        // suggested RECT, a WINDOWPOS that may be changed.
        unsafe {
            match msg {
                WM_GETDPISCALEDSIZE => {
                    // The new DPI in the low word (x and y are the same).
                    if let Some(size) = size_at(hwnd, (wparam & 0xFFFF) as u32) {
                        *(lparam as *mut SIZE) = size;
                        return 1;
                    }
                }
                WM_DPICHANGED => {
                    // Maximised, winit keeps the size; leave it be.
                    let suggested = (IsZoomed(hwnd) == 0).then(|| *(lparam as *const RECT));
                    let outer = SUGGESTED.replace(suggested);
                    let result = DefSubclassProc(hwnd, msg, wparam, lparam);
                    SUGGESTED.set(outer);
                    return result;
                }
                WM_WINDOWPOSCHANGING => {
                    // Only a move and resize in one (winit's); size-only
                    // requests (Slint's) go through as they are.
                    let pos = &mut *(lparam as *mut WINDOWPOS);
                    if let Some(r) = SUGGESTED.get()
                        && pos.flags & (SWP_NOMOVE | SWP_NOSIZE) == 0
                    {
                        pos.x = r.left;
                        pos.y = r.top;
                        pos.cx = r.right - r.left;
                        pos.cy = r.bottom - r.top;
                    }
                }
                WM_NCDESTROY => {
                    RemoveWindowSubclass(hwnd, Some(proc), SUBCLASS_ID);
                }
                _ => {}
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
    }

    /// The window's outer size at `new_dpi` as winit 0.30 makes it on
    /// `WM_DPICHANGED`: the same inner size in app units, plus the frame at
    /// the new DPI. None when maximised (winit keeps the size then, and
    /// Windows' own answer stands).
    ///
    /// # Safety
    /// `hwnd` must be a live window.
    unsafe fn size_at(hwnd: *mut c_void, new_dpi: u32) -> Option<SIZE> {
        unsafe {
            if IsZoomed(hwnd) != 0 {
                return None;
            }
            let old_dpi = GetDpiForWindow(hwnd);
            if old_dpi == 0 || new_dpi == 0 {
                return None;
            }
            let mut client = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetClientRect(hwnd, &mut client) == 0 {
                return None;
            }
            // winit's sums: pixels → app units at the old scale → pixels at
            // the new one, rounded.
            let (old, new) = (f64::from(old_dpi) / 96.0, f64::from(new_dpi) / 96.0);
            let scale = |px: i32| (f64::from(px) / old * new).round() as i32;
            let mut outer = RECT {
                left: 0,
                top: 0,
                right: scale(client.right - client.left),
                bottom: scale(client.bottom - client.top),
            };
            // The frame as winit works it out (decorated window).
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let menu = i32::from(!GetMenu(hwnd).is_null());
            if AdjustWindowRectExForDpi(&mut outer, style, menu, ex_style, new_dpi) == 0 {
                return None;
            }
            Some(SIZE {
                cx: outer.right - outer.left,
                cy: outer.bottom - outer.top,
            })
        }
    }
}
