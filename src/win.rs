use std::ffi::c_void;
use std::ptr::{copy_nonoverlapping, null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, GlobalFree, HANDLE, HGLOBAL, LPARAM, LRESULT,
    WPARAM,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VK_CONTROL, VK_H, VK_LCONTROL, VK_LMENU, VK_LWIN, VK_RCONTROL,
    VK_RMENU, VK_RWIN, VK_SHIFT, VK_V,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MB_ICONERROR, MB_OK,
    MSG, MessageBoxW, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, PostThreadMessageW,
    QS_ALLINPUT, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_APP,
    WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// Unassigned virtual key code used (like AutoHotkey's `#MenuMaskKey`) to prevent releasing
/// `Left Alt` from focusing the active window's menu bar after `Left Alt + H` is swallowed.
const VK_MENU_MASK: u16 = 0xE8;

const WM_APP_HOTKEY: u32 = WM_APP + 1;
const WM_APP_WORKER_DONE: u32 = WM_APP + 2;

const HK_DOWN: usize = 1;
const HK_RELEASE: usize = 2;

static MAIN_THREAD_ID: AtomicU32 = AtomicU32::new(0);
static H_SWALLOWED: AtomicBool = AtomicBool::new(false);
static CHORD_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Events delivered from the Win32 message loop / low-level keyboard hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppEvent {
    HotkeyDown,
    HotkeyRelease,
    WorkerDone,
    Quit,
}

/// Keeps a named mutex alive for the process lifetime so duplicate instances exit cleanly.
pub struct SingleInstance(HANDLE);

impl SingleInstance {
    pub fn acquire() -> Option<Self> {
        let name = to_wide("Local\\TinyASRDictateSingleton");
        unsafe {
            let handle = CreateMutexW(null(), 0, name.as_ptr());
            if handle.is_null() {
                return None;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                CloseHandle(handle);
                return None;
            }
            Some(Self(handle))
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// RAII guard for the global `WH_KEYBOARD_LL` hook intercepting bare `Left Alt + H`.
pub struct KeyboardHook(HHOOK);

impl KeyboardHook {
    /// Installs the hook on the current thread (which must pump Win32 messages via `next_events`).
    pub fn install() -> Result<Self, String> {
        unsafe {
            MAIN_THREAD_ID.store(GetCurrentThreadId(), Ordering::Release);
            let hhk = SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), null_mut(), 0);
            if hhk.is_null() {
                return Err(format!(
                    "SetWindowsHookExW(WH_KEYBOARD_LL) failed (error {})",
                    GetLastError()
                ));
            }
            Ok(Self(hhk))
        }
    }
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        unsafe {
            UnhookWindowsHookEx(self.0);
        }
        MAIN_THREAD_ID.store(0, Ordering::Release);
        H_SWALLOWED.store(false, Ordering::Release);
        CHORD_ACTIVE.store(false, Ordering::Release);
    }
}

/// Signals the main thread's Win32 message loop immediately when background work finishes.
pub fn wake_worker_done() {
    let tid = MAIN_THREAD_ID.load(Ordering::Acquire);
    if tid != 0 {
        unsafe {
            PostThreadMessageW(tid, WM_APP_WORKER_DONE, 0, 0);
        }
    }
}

/// Waits for Win32 messages (sub-millisecond `WH_KEYBOARD_LL` delivery, ~0% idle CPU)
/// and drains all pending events.
pub fn wait_and_pump_events(out: &mut Vec<AppEvent>, timeout_ms: u32) {
    out.clear();
    if drain_messages(out) {
        return;
    }
    unsafe {
        MsgWaitForMultipleObjects(0, null(), 0, timeout_ms, QS_ALLINPUT);
    }
    drain_messages(out);
}

fn drain_messages(out: &mut Vec<AppEvent>) -> bool {
    let mut got_quit = false;
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
            match msg.message {
                WM_QUIT => {
                    out.push(AppEvent::Quit);
                    got_quit = true;
                }
                WM_APP_HOTKEY => match msg.wParam {
                    HK_DOWN => out.push(AppEvent::HotkeyDown),
                    HK_RELEASE => out.push(AppEvent::HotkeyRelease),
                    _ => {}
                },
                WM_APP_WORKER_DONE => out.push(AppEvent::WorkerDone),
                _ => {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
    got_quit
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let kb = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };

        // Ignore synthetic input (our own `Ctrl+V` and `0xE8` menu mask).
        if (kb.flags & LLKHF_INJECTED) == 0 {
            let msg = wparam as u32;
            let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
            let vk = kb.vkCode as u16;

            if vk == VK_H {
                if is_down {
                    if H_SWALLOWED.load(Ordering::Relaxed) {
                        return 1; // suppress key-repeat cleanly
                    }
                    if is_bare_left_alt_chord() {
                        H_SWALLOWED.store(true, Ordering::Relaxed);
                        CHORD_ACTIVE.store(true, Ordering::Relaxed);
                        // Inject unassigned menu-mask key before Left Alt can be released.
                        send_keys(&[
                            key_event(VK_MENU_MASK, 0),
                            key_event(VK_MENU_MASK, KEYEVENTF_KEYUP),
                        ]);
                        post_hotkey(HK_DOWN);
                        return 1; // swallow `H` so apps never see Alt+H or `h`
                    }
                } else if is_up && H_SWALLOWED.swap(false, Ordering::Relaxed) {
                    if CHORD_ACTIVE.swap(false, Ordering::Relaxed) {
                        post_hotkey(HK_RELEASE);
                    }
                    return 1; // swallow orphan `H` key-up
                }
            } else if vk == VK_LMENU && is_up {
                if CHORD_ACTIVE.swap(false, Ordering::Relaxed) {
                    post_hotkey(HK_RELEASE);
                }
                // Always pass VK_LMENU through so Alt+Tab, Alt+F4, etc. behave normally.
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

/// True only when physical Left Alt is held and no other modifiers (including Right Alt/AltGr,
/// Ctrl, Shift, or Win) are pressed. Guarantees all `AltGr + <letter>` and `Ctrl+Alt+H` shortcuts
/// pass straight through untouched.
fn is_bare_left_alt_chord() -> bool {
    key_down(VK_LMENU)
        && !key_down(VK_RMENU)
        && !key_down(VK_CONTROL)
        && !key_down(VK_LCONTROL)
        && !key_down(VK_RCONTROL)
        && !key_down(VK_SHIFT)
        && !key_down(VK_LWIN)
        && !key_down(VK_RWIN)
}

fn post_hotkey(kind: usize) {
    let tid = MAIN_THREAD_ID.load(Ordering::Acquire);
    if tid != 0 {
        unsafe {
            PostThreadMessageW(tid, WM_APP_HOTKEY, kind, 0);
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn key_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

/// Displays a native error dialog (essential because release builds hide the console window).
pub fn show_error(title: &str, message: &str) {
    let t = to_wide(title);
    let m = to_wide(message);
    unsafe {
        MessageBoxW(null_mut(), m.as_ptr(), t.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

/// Copies `text` to the clipboard, clears lingering modifiers, simulates `Ctrl+V`,
/// calls `on_pasted` immediately (so the tray turns Idle right away), and restores
/// prior Unicode clipboard text after ~150 ms.
pub fn paste_and_restore(text: &str, on_pasted: impl FnOnce()) {
    if text.is_empty() {
        on_pasted();
        return;
    }

    let previous_text = read_clipboard_text();
    if !write_clipboard_text(text) {
        on_pasted();
        return;
    }

    // Explicitly release Alt/Ctrl variants so Windows won't treat Ctrl+V as Ctrl+Alt+V
    // (especially important in Toggle mode if the user hasn't finished lifting Left Alt).
    send_keys(&[
        key_event(VK_LMENU, KEYEVENTF_KEYUP),
        key_event(VK_RMENU, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
        key_event(VK_LCONTROL, KEYEVENTF_KEYUP),
        key_event(VK_RCONTROL, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
        key_event(VK_CONTROL, KEYEVENTF_KEYUP),
    ]);
    thread::sleep(Duration::from_millis(5));

    send_keys(&[
        key_event(VK_CONTROL, 0),
        key_event(VK_V, 0),
        key_event(VK_V, KEYEVENTF_KEYUP),
        key_event(VK_CONTROL, KEYEVENTF_KEYUP),
    ]);

    on_pasted();
    thread::sleep(Duration::from_millis(150));

    if let Some(prev_utf16) = previous_text {
        write_clipboard_utf16(&prev_utf16);
    }
}

fn key_event(vk: u16, flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn send_keys(inputs: &[INPUT]) {
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

fn open_clipboard_retry() -> bool {
    for _ in 0..8 {
        if unsafe { OpenClipboard(null_mut()) } != 0 {
            return true;
        }
        thread::sleep(Duration::from_millis(10));
    }
    false
}

fn read_clipboard_text() -> Option<Vec<u16>> {
    let cf = CF_UNICODETEXT as u32;
    unsafe {
        if IsClipboardFormatAvailable(cf) == 0 {
            return None;
        }
        if !open_clipboard_retry() {
            return None;
        }
        let handle = GetClipboardData(cf) as HGLOBAL;
        if handle.is_null() {
            CloseClipboard();
            return None;
        }
        let size_bytes = GlobalSize(handle);
        let ptr = GlobalLock(handle) as *const u16;
        let result = if ptr.is_null() || size_bytes < 2 {
            None
        } else {
            let max_units = size_bytes / 2;
            let slice = std::slice::from_raw_parts(ptr, max_units);
            let len = slice.iter().position(|&c| c == 0).unwrap_or(max_units);
            let mut out = Vec::with_capacity(len + 1);
            out.extend_from_slice(&slice[..len]);
            out.push(0);
            Some(out)
        };
        if !ptr.is_null() {
            GlobalUnlock(handle);
        }
        CloseClipboard();
        result
    }
}

fn write_clipboard_text(text: &str) -> bool {
    let wide = to_wide(text);
    write_clipboard_utf16(&wide)
}

fn write_clipboard_utf16(wide_nul: &[u16]) -> bool {
    let bytes = wide_nul.len() * std::mem::size_of::<u16>();
    if bytes == 0 {
        return false;
    }
    if !open_clipboard_retry() {
        return false;
    }

    unsafe {
        if EmptyClipboard() == 0 {
            CloseClipboard();
            return false;
        }
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let dst = GlobalLock(hmem) as *mut c_void;
        if dst.is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return false;
        }
        copy_nonoverlapping(wide_nul.as_ptr() as *const c_void, dst, bytes);
        GlobalUnlock(hmem);

        if SetClipboardData(CF_UNICODETEXT as u32, hmem as HANDLE).is_null() {
            GlobalFree(hmem);
            CloseClipboard();
            return false;
        }
        // Ownership of `hmem` transfers to the OS on success.
        CloseClipboard();
        true
    }
}
