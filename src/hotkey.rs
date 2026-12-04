use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::Sender;
use std::time::Duration;

use eframe::egui;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM};
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
use windows_sys::Win32::System::Threading::{
    CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForSingleObject,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_SNAPSHOT;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, IsWindowVisible,
    KBDLLHOOKSTRUCT, MSG, SW_HIDE, SW_RESTORE, SW_SHOW, SetForegroundWindow, SetWindowsHookExW,
    ShowWindow, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::capture::{self, ScreenCapture};

const TRIGGER_EVENT_NAME: &str = "Local\\SnipRust_TriggerSnip_v1\0";

static TRIGGER_EVENT_HANDLE: AtomicIsize = AtomicIsize::new(0);
static PRTSCR_HELD: AtomicBool = AtomicBool::new(false);

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// If SnipRust is already running in the background, wake it up to capture immediately and return `true`.
pub fn signal_existing_instance() -> bool {
    let name = to_wide(TRIGGER_EVENT_NAME);
    unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if !h.is_null() {
            SetEvent(h);
            CloseHandle(h);
            return true;
        }
    }
    false
}

/// Create the named auto-reset event owned by this primary instance.
pub fn create_instance_event() -> Option<isize> {
    let name = to_wide(TRIGGER_EVENT_NAME);
    unsafe {
        let h = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
        if h.is_null() { None } else { Some(h as isize) }
    }
}

/// Hide the window cleanly to background (still listens for PrtScr and icon re-launch).
pub fn hide_to_background(hwnd: Option<isize>) {
    if let Some(h) = hwnd {
        unsafe {
            ShowWindow(h as HWND, SW_HIDE);
        }
    }
}

/// Low-level keyboard hook callback: runs in <2 microseconds, intercepts `PrtScr` (`VK_SNAPSHOT`)
/// before Windows 11 Snipping Tool sees it, and signals the capture worker thread.
unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lparam != 0 {
        let kbd = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if kbd.vkCode == VK_SNAPSHOT as u32 {
            let msg = wparam as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                if !PRTSCR_HELD.swap(true, Ordering::SeqCst) {
                    let h = TRIGGER_EVENT_HANDLE.load(Ordering::SeqCst);
                    if h != 0 {
                        unsafe {
                            SetEvent(h as HANDLE);
                        }
                    }
                }
                // Swallow PrintScreen so Windows built-in Snipping Tool does not hijack it
                return 1;
            } else if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                PRTSCR_HELD.store(false, Ordering::SeqCst);
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Start two lightweight background threads:
/// 1) `WH_KEYBOARD_LL` hook thread capturing `PrtScr` with sub-millisecond latency.
/// 2) Worker thread waiting on `trigger_event` (fired by `PrtScr` OR re-clicking the app icon),
///    capturing the screen, and waking/focusing the `eframe` window reliably.
pub fn spawn_global_listener(
    hwnd: isize,
    trigger_event: Option<isize>,
    tx: Sender<Result<ScreenCapture, String>>,
    ctx: egui::Context,
) {
    let Some(ev_handle) = trigger_event else {
        return;
    };
    TRIGGER_EVENT_HANDLE.store(ev_handle, Ordering::SeqCst);

    // Thread 1: Fast Win32 Low-Level Keyboard Hook pump for PrtScr
    std::thread::spawn(move || unsafe {
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), std::ptr::null_mut(), 0);
        if hook.is_null() {
            return;
        }
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        UnhookWindowsHookEx(hook);
    });

    // Thread 2: Capture worker woken by PrtScr OR re-launching the SnipRust icon
    std::thread::spawn(move || unsafe {
        loop {
            let res = WaitForSingleObject(ev_handle as HANDLE, INFINITE);
            if res != WAIT_OBJECT_0 {
                break;
            }

            if IsWindowVisible(hwnd as HWND) != 0 {
                ShowWindow(hwnd as HWND, SW_HIDE);
                std::thread::sleep(Duration::from_millis(190));
            }

            let shot = capture::capture_virtual_screen();
            let _ = tx.send(shot);

            ShowWindow(hwnd as HWND, SW_RESTORE);
            ShowWindow(hwnd as HWND, SW_SHOW);
            BringWindowToTop(hwnd as HWND);
            SetForegroundWindow(hwnd as HWND);
            InvalidateRect(hwnd as HWND, std::ptr::null(), 0);
            ctx.request_repaint();
        }
    });
}

/// Hide window, wait `delay_secs` seconds (e.g. 3s/5s to open a hover menu),
/// capture the virtual screen, send it on `tx`, and bring the window back into overlay mode.
pub fn spawn_delayed_capture(
    hwnd: Option<isize>,
    delay_secs: u64,
    tx: Sender<Result<ScreenCapture, String>>,
    ctx: egui::Context,
) {
    std::thread::spawn(move || unsafe {
        if let Some(h) = hwnd {
            ShowWindow(h as HWND, SW_HIDE);
        }
        std::thread::sleep(Duration::from_secs(delay_secs).max(Duration::from_millis(200)));
        let shot = capture::capture_virtual_screen();
        let _ = tx.send(shot);
        if let Some(h) = hwnd {
            ShowWindow(h as HWND, SW_RESTORE);
            ShowWindow(h as HWND, SW_SHOW);
            BringWindowToTop(h as HWND);
            SetForegroundWindow(h as HWND);
            InvalidateRect(h as HWND, std::ptr::null(), 0);
        }
        ctx.request_repaint();
    });
}
