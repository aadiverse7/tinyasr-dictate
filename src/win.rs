use std::ffi::c_void;
use std::ptr::{copy_nonoverlapping, null, null_mut};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicUsize, Ordering};
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, GlobalFree, HANDLE, HGLOBAL, LPARAM, LRESULT,
    WPARAM,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, SendInput, VK_CONTROL, VK_H, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_V,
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

const HK_DOWN: u8 = 1;
const HK_RELEASE: u8 = 2;

/// Lock-free, allocation-free ring buffer for hotkey events so `WH_KEYBOARD_LL` never loses
/// transitions when `PostThreadMessageW` is dropped by Win32 modal loops (e.g. tray menu).
const HK_RING_CAP: usize = 16;
static HK_RING: [AtomicU8; HK_RING_CAP] = [const { AtomicU8::new(0) }; HK_RING_CAP];
static HK_HEAD: AtomicUsize = AtomicUsize::new(0);
static HK_TAIL: AtomicUsize = AtomicUsize::new(0);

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
    /// Installs the hook on the current thread (which must pump Win32 messages via `wait_and_pump_events`).
    pub fn install() -> Result<Self, String> {
        unsafe {
            MAIN_THREAD_ID.store(GetCurrentThreadId(), Ordering::Release);
            HK_HEAD.store(0, Ordering::Release);
            HK_TAIL.store(0, Ordering::Release);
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
        HK_HEAD.store(0, Ordering::Release);
        HK_TAIL.store(0, Ordering::Release);
    }
}

/// Returns `true` and resets hook state if `CHORD_ACTIVE` is stuck after a missed key-up
/// (for example, when UAC, Lock Screen, or Ctrl+Alt+Del interrupts a Push-to-Talk hold).
pub fn recover_stale_chord() -> bool {
    if CHORD_ACTIVE.load(Ordering::Acquire) && !key_down(VK_LMENU) {
        H_SWALLOWED.store(false, Ordering::Release);
        return CHORD_ACTIVE.swap(false, Ordering::AcqRel);
    }
    false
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
    if !out.is_empty() {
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
                // Hotkey payloads are carried by the lock-free ring buffer below;
                // WM_APP_HOTKEY serves solely as a wake-up signal.
                WM_APP_HOTKEY => {}
                WM_APP_WORKER_DONE => out.push(AppEvent::WorkerDone),
                _ => {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
    drain_hotkey_ring(out);
    got_quit
}

fn push_hotkey(kind: u8) {
    let tail = HK_TAIL.load(Ordering::Relaxed);
    let head = HK_HEAD.load(Ordering::Acquire);
    if tail.wrapping_sub(head) < HK_RING_CAP {
        HK_RING[tail % HK_RING_CAP].store(kind, Ordering::Relaxed);
        HK_TAIL.store(tail.wrapping_add(1), Ordering::Release);
    }

    let tid = MAIN_THREAD_ID.load(Ordering::Acquire);
    if tid != 0 {
        unsafe {
            PostThreadMessageW(tid, WM_APP_HOTKEY, 0, 0);
        }
    }
}

fn drain_hotkey_ring(out: &mut Vec<AppEvent>) {
    let mut head = HK_HEAD.load(Ordering::Relaxed);
    let tail = HK_TAIL.load(Ordering::Acquire);
    while head != tail {
        match HK_RING[head % HK_RING_CAP].load(Ordering::Relaxed) {
            HK_DOWN => out.push(AppEvent::HotkeyDown),
            HK_RELEASE => out.push(AppEvent::HotkeyRelease),
            _ => {}
        }
        head = head.wrapping_add(1);
    }
    HK_HEAD.store(head, Ordering::Release);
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
                        if key_down(VK_LMENU) {
                            return 1; // suppress key-repeat cleanly
                        }
                        // Left Alt is no longer held (missed key-up during UAC/lock screen):
                        // clear stale state so this normal `H` press is not swallowed.
                        H_SWALLOWED.store(false, Ordering::Relaxed);
                        if CHORD_ACTIVE.swap(false, Ordering::Relaxed) {
                            push_hotkey(HK_RELEASE);
                        }
                    }
                    if is_bare_left_alt_chord() {
                        H_SWALLOWED.store(true, Ordering::Relaxed);
                        CHORD_ACTIVE.store(true, Ordering::Relaxed);
                        // Inject unassigned menu-mask key before Left Alt can be released.
                        send_keys(&[
                            key_event(VK_MENU_MASK, 0),
                            key_event(VK_MENU_MASK, KEYEVENTF_KEYUP),
                        ]);
                        push_hotkey(HK_DOWN);
                        return 1; // swallow `H` so apps never see Alt+H or `h`
                    }
                } else if is_up && H_SWALLOWED.swap(false, Ordering::Relaxed) {
                    if CHORD_ACTIVE.swap(false, Ordering::Relaxed) {
                        push_hotkey(HK_RELEASE);
                    }
                    return 1; // swallow orphan `H` key-up
                }
            } else if vk == VK_LMENU && is_up {
                if CHORD_ACTIVE.swap(false, Ordering::Relaxed) {
                    push_hotkey(HK_RELEASE);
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
/// prior Unicode clipboard text after ~150 ms if the clipboard has not changed since.
pub fn paste_and_restore(text: &str, on_pasted: impl FnOnce()) {
    if text.is_empty() {
        on_pasted();
        return;
    }

    let previous_text = read_clipboard_text();
    if !write_clipboard_text(text, true) {
        on_pasted();
        return;
    }
    let seq_after_write = unsafe { GetClipboardSequenceNumber() };

    // Release only currently-held modifiers so Ctrl+V isn't turned into Ctrl+Alt+V,
    // Ctrl+Shift+V, or Win+Ctrl+V, without injecting spurious KEYUPs for unpressed keys.
    let mut release = Vec::with_capacity(10);
    if key_down(VK_LMENU) {
        release.push(key_event(VK_MENU_MASK, 0));
        release.push(key_event(VK_MENU_MASK, KEYEVENTF_KEYUP));
        release.push(key_event(VK_LMENU, KEYEVENTF_KEYUP));
    }
    if key_down(VK_RMENU) {
        release.push(key_event(VK_RMENU, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP));
    }
    if key_down(VK_LCONTROL) {
        release.push(key_event(VK_LCONTROL, KEYEVENTF_KEYUP));
    }
    if key_down(VK_RCONTROL) {
        release.push(key_event(VK_RCONTROL, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP));
    }
    if key_down(VK_LSHIFT) {
        release.push(key_event(VK_LSHIFT, KEYEVENTF_KEYUP));
    }
    if key_down(VK_RSHIFT) {
        release.push(key_event(VK_RSHIFT, KEYEVENTF_KEYUP));
    }
    if key_down(VK_LWIN) {
        release.push(key_event(VK_LWIN, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP));
    }
    if key_down(VK_RWIN) {
        release.push(key_event(VK_RWIN, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP));
    }
    if !release.is_empty() {
        send_keys(&release);
        thread::sleep(Duration::from_millis(5));
    }

    send_keys(&[
        key_event(VK_CONTROL, 0),
        key_event(VK_V, 0),
        key_event(VK_V, KEYEVENTF_KEYUP),
        key_event(VK_CONTROL, KEYEVENTF_KEYUP),
    ]);

    on_pasted();
    thread::sleep(Duration::from_millis(150));

    // Only restore if nothing else modified the clipboard during the 150 ms window.
    if unsafe { GetClipboardSequenceNumber() } == seq_after_write {
        if let Some(prev_utf16) = previous_text {
            write_clipboard_utf16(&prev_utf16, true);
        }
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

fn clipboard_exclude_formats() -> (u32, u32) {
    static FORMATS: OnceLock<(u32, u32)> = OnceLock::new();
    *FORMATS.get_or_init(|| {
        let monitor = to_wide("ExcludeClipboardContentFromMonitorProcessing");
        let history = to_wide("CanIncludeInClipboardHistory");
        unsafe {
            (
                RegisterClipboardFormatW(monitor.as_ptr()),
                RegisterClipboardFormatW(history.as_ptr()),
            )
        }
    })
}

unsafe fn set_clipboard_dword(format: u32, value: u32) {
    if format == 0 {
        return;
    }
    let bytes = value.to_le_bytes();
    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if hmem.is_null() {
            return;
        }
        let dst = GlobalLock(hmem) as *mut c_void;
        if dst.is_null() {
            GlobalFree(hmem);
            return;
        }
        copy_nonoverlapping(bytes.as_ptr() as *const c_void, dst, bytes.len());
        GlobalUnlock(hmem);
        if SetClipboardData(format, hmem as HANDLE).is_null() {
            GlobalFree(hmem);
        }
    }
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

fn write_clipboard_text(text: &str, exclude_from_history: bool) -> bool {
    let wide = to_wide(text);
    write_clipboard_utf16(&wide, exclude_from_history)
}

fn write_clipboard_utf16(wide_nul: &[u16], exclude_from_history: bool) -> bool {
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
        if exclude_from_history {
            let (fmt_monitor, fmt_history) = clipboard_exclude_formats();
            set_clipboard_dword(fmt_monitor, 0);
            set_clipboard_dword(fmt_history, 0);
        }
        CloseClipboard();
        true
    }
}
