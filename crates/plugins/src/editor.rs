//! The windows plugin editors show in. On Windows each editor is embedded in a window of ours,
//! owned by the app's window so that it stays in front of it; elsewhere an editor shows in a
//! window of its own when the plugin can make one.
//!
//! shortcut: editors are embedded on Windows only. A plugin on macOS or Linux that can only be
//! embedded (in an NSView, an X11 window) says it has no editor here; add those windows when a
//! user of either reports one.

use std::ffi::{CStr, c_void};

pub const API: &CStr = if cfg!(windows) {
    clap_sys::ext::gui::CLAP_WINDOW_API_WIN32
} else if cfg!(target_os = "macos") {
    clap_sys::ext::gui::CLAP_WINDOW_API_COCOA
} else {
    clap_sys::ext::gui::CLAP_WINDOW_API_X11
};

/// Whether editors are embedded in windows of ours here.
pub const EMBEDS: bool = cfg!(windows);

#[cfg(windows)]
mod win32 {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{COLOR_WINDOW, GetMonitorInfoW, HBRUSH, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRectEx, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetWindowLongPtrW, IDC_ARROW, LoadCursorW,
        RegisterClassW, SIZE_MINIMIZED, SW_HIDE, SW_SHOWNORMAL, SWP_NOMOVE, SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow,
        WM_CLOSE, WM_SIZE, WNDCLASSW, WS_CAPTION, WS_EX_TOOLWINDOW, WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_THICKFRAME,
    };

    /// The app's own window, which editor windows belong to.
    pub static OWNER: AtomicIsize = AtomicIsize::new(0);

    const CLASS: &[u16] = &[b'L' as u16, b'C' as u16, b'P' as u16, b'l' as u16, b'u' as u16, b'g' as u16, 0];

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct WindowState {
        closed: AtomicBool,
        on_resize: RefCell<Option<Box<dyn FnMut(u32, u32)>>>,
    }

    unsafe extern "system" fn proc(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if message == WM_CLOSE {
            // Hidden now and taken down on the next idle, after the plugin's editor in it.
            // SAFETY: the window's user data is its `WindowState`, alive as long as the window.
            unsafe {
                let state = GetWindowLongPtrW(window, GWLP_USERDATA) as *const WindowState;
                if let Some(state) = state.as_ref() {
                    state.closed.store(true, Ordering::Release);
                }
                ShowWindow(window, SW_HIDE);
            }
            crate::wake();
            return 0;
        }
        if message == WM_SIZE && (w as u32) != SIZE_MINIMIZED {
            let width = (l & 0xffff) as u32;
            let height = ((l >> 16) & 0xffff) as u32;
            if width > 0 && height > 0 {
                // SAFETY: the window's user data is its `WindowState`, alive as long as the window.
                let state = unsafe { (GetWindowLongPtrW(window, GWLP_USERDATA) as *const WindowState).as_ref() };
                if let Some(state) = state
                    && let Ok(mut slot) = state.on_resize.try_borrow_mut()
                    && let Some(cb) = slot.as_mut()
                {
                    cb(width, height);
                }
            }
            return 0;
        }
        // SAFETY: what Windows hands every window procedure.
        unsafe { DefWindowProcW(window, message, w, l) }
    }

    pub struct Window {
        hwnd: HWND,
        state: Box<WindowState>,
        style: u32,
    }

    impl Window {
        pub fn open(title: &str, width: u32, height: u32, resizable: bool) -> Result<Window, String> {
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | if resizable { WS_THICKFRAME } else { 0 };
            let state = Box::new(WindowState { closed: AtomicBool::new(false), on_resize: RefCell::new(None) });
            // SAFETY: plain Win32 calls with arguments that outlive them; the class is registered
            // once (a second registration fails harmlessly).
            unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let class = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: instance,
                    lpszClassName: CLASS.as_ptr(),
                    hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW),
                    hbrBackground: (COLOR_WINDOW + 1) as usize as HBRUSH,
                    ..std::mem::zeroed()
                };
                RegisterClassW(&class);
                let (w, h) = outer(style, width, height);
                let (x, y) = initial_pos(w, h);
                let title = wide(title);
                let owner = OWNER.load(Ordering::Acquire) as HWND;
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    CLASS.as_ptr(),
                    title.as_ptr(),
                    style,
                    x,
                    y,
                    w,
                    h,
                    owner,
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    return Err("Windows would not make a window for the editor".into());
                }
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&raw const *state) as isize);
                Ok(Window { hwnd, state, style })
            }
        }

        pub fn set_on_resize(&self, cb: impl FnMut(u32, u32) + 'static) {
            *self.state.on_resize.borrow_mut() = Some(Box::new(cb));
        }

        pub fn handle(&self) -> *mut c_void {
            self.hwnd
        }

        pub fn show(&self) {
            // SAFETY: our own window.
            unsafe {
                ShowWindow(self.hwnd, SW_SHOWNORMAL);
                SetForegroundWindow(self.hwnd);
            }
        }

        pub fn raise(&self) {
            self.show();
        }

        /// The editor in it is now `width` × `height`.
        pub fn resize(&mut self, width: u32, height: u32) {
            let (w, h) = outer(self.style, width, height);
            let (x, y) = initial_pos(w, h);
            // SAFETY: our own window.
            unsafe { SetWindowPos(self.hwnd, std::ptr::null_mut(), x, y, w, h, SWP_NOZORDER) };
        }

        pub fn closed(&self) -> bool {
            self.state.closed.load(Ordering::Acquire)
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            // SAFETY: our own window, taken down once; its user data goes with `closed` after it.
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.hwnd);
            }
        }
    }

    /// The window's size for an editor of `width` × `height` in it.
    fn outer(style: u32, width: u32, height: u32) -> (i32, i32) {
        let mut rect = RECT { left: 0, top: 0, right: width.min(16384) as i32, bottom: height.min(16384) as i32 };
        // SAFETY: a plain calculation on our own rectangle.
        unsafe { AdjustWindowRectEx(&mut rect, style, 0, WS_EX_TOOLWINDOW) };
        (rect.right - rect.left, rect.bottom - rect.top)
    }

    /// Makes the window `handle` the size that holds an editor of `width` × `height`.
    pub fn resize_handle(handle: *mut c_void, width: u32, height: u32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongW};
        // SAFETY: a query and a resize of one of our own windows.
        unsafe {
            let style = GetWindowLongW(handle, GWL_STYLE) as u32;
            let (w, h) = outer(style, width, height);
            SetWindowPos(handle, std::ptr::null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER);
        }
    }

    /// Maximum client area `(width, height)` that fits inside the owner monitor's work area.
    pub fn max_client_size(resizable: bool) -> Option<(u32, u32)> {
        let work = work_area()?;
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | if resizable { WS_THICKFRAME } else { 0 };
        let (frame_w, frame_h) = outer(style, 0, 0);
        let max_w = (work.right - work.left - frame_w).max(64) as u32;
        let max_h = (work.bottom - work.top - frame_h).max(64) as u32;
        Some((max_w, max_h))
    }

    fn work_area() -> Option<RECT> {
        let owner = OWNER.load(Ordering::Acquire) as HWND;
        if owner.is_null() {
            return None;
        }
        // SAFETY: querying the monitor of our own owner window.
        unsafe {
            let monitor = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &raw mut info) != 0 { Some(info.rcWork) } else { None }
        }
    }

    fn initial_pos(w: i32, h: i32) -> (i32, i32) {
        let Some(work) = work_area() else { return (CW_USEDEFAULT, CW_USEDEFAULT) };
        let x = work.left + ((work.right - work.left - w) / 2).max(0);
        let y = work.top + ((work.bottom - work.top - h) / 2).max(0);
        (x, y)
    }

    /// The scale the app's window is shown at (1 at 96 DPI).
    pub fn scale() -> f64 {
        let owner = OWNER.load(Ordering::Acquire) as HWND;
        // SAFETY: a query on the app's window, or 0 for none.
        let dpi = if owner.is_null() { 0 } else { unsafe { GetDpiForWindow(owner) } };
        if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 }
    }
}

#[cfg(windows)]
pub use win32::{Window, max_client_size, resize_handle, scale};

/// Names the app's window, which editor windows belong to (a Win32 `HWND`; nothing elsewhere).
pub fn set_owner(window: *mut c_void) {
    #[cfg(windows)]
    win32::OWNER.store(window as isize, std::sync::atomic::Ordering::Release);
    #[cfg(not(windows))]
    let _ = window;
}

#[cfg(not(windows))]
pub struct Window;

#[cfg(not(windows))]
impl Window {
    pub fn open(_title: &str, _width: u32, _height: u32, _resizable: bool) -> Result<Window, String> {
        Err("plugin editors are shown in windows of their own on this system".into())
    }
    pub fn handle(&self) -> *mut c_void {
        std::ptr::null_mut()
    }
    pub fn show(&self) {}
    pub fn raise(&self) {}
    pub fn resize(&mut self, _width: u32, _height: u32) {}
    pub fn set_on_resize(&self, _cb: impl FnMut(u32, u32) + 'static) {}
    pub fn closed(&self) -> bool {
        true
    }
}

#[cfg(not(windows))]
pub fn max_client_size(_resizable: bool) -> Option<(u32, u32)> {
    None
}

#[cfg(not(windows))]
pub fn resize_handle(_handle: *mut c_void, _width: u32, _height: u32) {}

#[cfg(not(windows))]
pub fn scale() -> f64 {
    1.0
}
