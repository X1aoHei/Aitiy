use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostMessageW, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_KEYUP, WM_MOUSEMOVE, WM_QUIT,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};
use zui_core::Point;

use crate::window_mgr::{
    is_point_on_elevated_window, is_point_on_own_window, is_point_on_taskbar,
};

pub const AITIY_INJECTED_TAG: usize = 0x4149_5449;
/// Posted directly to the active Long Screenshot panel HWND when the global scroll toggle key is pressed.
pub const WM_AITIY_LONG_TOGGLE: u32 = WM_APP + 211;
/// Posted directly to the active Long Screenshot panel HWND when Esc is pressed globally.
pub const WM_AITIY_LONG_CANCEL: u32 = WM_APP + 212;
/// Posted directly to the active Long Screenshot panel HWND when the toggle key is rebound live.
pub const WM_AITIY_LONG_KEY_REBOUND: u32 = WM_APP + 213;
/// Posted directly to the active Screenshot overlay HWND when Esc is pressed globally,
/// guaranteeing Esc exits screenshot mode even when Windows foreground-lock denied focus.
pub const WM_AITIY_SCREENSHOT_ESC: u32 = WM_APP + 214;

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Shared lock-free flags read by the dedicated low-level hook thread.
pub struct HookSharedFlags {
    pub paused: AtomicBool,
    pub gesture_enabled: AtomicBool,
    pub key_echo_enabled: AtomicBool,
    pub find_mouse_enabled: AtomicBool,
    /// Set to `true` during Screenshot / LongScreenshot so hooks pass everything through.
    pub overlay_busy: AtomicBool,
    /// Set to `true` when right-button gesture capture is active.
    pub right_button_captured: AtomicBool,
    /// Epoch milliseconds until which right-clicks are passed straight through (prevents
    /// right-click closing Screenshot/Pin from leaking into gesture capture).
    pub rclick_cooldown_until_ms: AtomicU64,
    /// `true` while Long Screenshot is active so the toggle key controls start/pause globally.
    pub long_scroll_active: AtomicBool,
    /// Active Long Screenshot panel HWND (raw `isize`, 0 when inactive) for instant direct signaling.
    pub long_scroll_hwnd: AtomicIsize,
    /// Active Screenshot overlay HWND (raw `isize`, 0 when inactive) for reliable global Esc exit.
    pub screenshot_hwnd: AtomicIsize,
    /// Configurable Virtual-Key code for toggling Long Screenshot auto-scroll (default: `VK_SPACE = 0x20`).
    pub long_scroll_toggle_vk: AtomicU32,
    /// Edge-trigger guard so holding the toggle key doesn't spam rapid toggles.
    pub long_scroll_key_held: AtomicBool,
    /// `true` while waiting for the user to press any key to rebind the Long Screenshot toggle key.
    pub rebinding_scroll_key: AtomicBool,
    /// Coalescing flag so high-polling-rate mice (500–8000 Hz) never flood the UI queue and starve `WM_PAINT`.
    pub notify_pending: AtomicBool,
}

impl HookSharedFlags {
    pub fn arm_right_click_cooldown(&self, duration_ms: u64) {
        self.right_button_captured.store(false, Ordering::Relaxed);
        self.rclick_cooldown_until_ms
            .store(now_epoch_ms().saturating_add(duration_ms), Ordering::Release);
    }
}

impl Default for HookSharedFlags {
    fn default() -> Self {
        Self {
            paused: AtomicBool::new(false),
            gesture_enabled: AtomicBool::new(true),
            key_echo_enabled: AtomicBool::new(true),
            find_mouse_enabled: AtomicBool::new(true),
            overlay_busy: AtomicBool::new(false),
            right_button_captured: AtomicBool::new(false),
            rclick_cooldown_until_ms: AtomicU64::new(0),
            long_scroll_active: AtomicBool::new(false),
            long_scroll_hwnd: AtomicIsize::new(0),
            screenshot_hwnd: AtomicIsize::new(0),
            long_scroll_toggle_vk: AtomicU32::new(0x20),
            long_scroll_key_held: AtomicBool::new(false),
            rebinding_scroll_key: AtomicBool::new(false),
            notify_pending: AtomicBool::new(false),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum HookInputMessage {
    RightDown(Point),
    MouseMove(Point),
    RightUp(Point),
    KeyDown {
        vk_code: u32,
        ctrl: bool,
        alt: bool,
        shift: bool,
        win: bool,
    },
    /// Emitted when user finishes (or cancels with `0`) rebinding the Long Screenshot toggle key.
    ScrollKeyRebound(u32),
}

struct HookThreadContext {
    flags: Arc<HookSharedFlags>,
    tx: mpsc::Sender<HookInputMessage>,
    notify_hwnd: isize,
    notify_msg: u32,
    exclude_check: Box<dyn Fn() -> bool + Send>,
}

thread_local! {
    static HOOK_CTX: std::cell::RefCell<Option<HookThreadContext>> = const { std::cell::RefCell::new(None) };
}

/// Runs `WH_MOUSE_LL` and `WH_KEYBOARD_LL` on a dedicated ultra-lightweight Win32 thread.
/// Even if the UI thread performs heavy D2D/PNG/OCR/network work, Windows mouse & keyboard
/// input NEVER freezes!
pub struct DedicatedHookThread {
    thread_id: Arc<AtomicU32>,
}

impl DedicatedHookThread {
    pub fn start<F>(
        flags: Arc<HookSharedFlags>,
        tx: mpsc::Sender<HookInputMessage>,
        notify_hwnd: HWND,
        notify_msg: u32,
        exclude_check: F,
    ) -> Self
    where
        F: Fn() -> bool + Send + 'static,
    {
        let thread_id = Arc::new(AtomicU32::new(0));
        let tid_bg = Arc::clone(&thread_id);
        let hwnd_raw = notify_hwnd.0 as isize;

        thread::spawn(move || {
            let tid = unsafe { GetCurrentThreadId() };
            tid_bg.store(tid, Ordering::Release);

            HOOK_CTX.with(|slot| {
                *slot.borrow_mut() = Some(HookThreadContext {
                    flags,
                    tx,
                    notify_hwnd: hwnd_raw,
                    notify_msg,
                    exclude_check: Box::new(exclude_check),
                });
            });

            let h_mouse = unsafe {
                SetWindowsHookExW(WH_MOUSE_LL, Some(hook_thread_mouse_proc), None, 0).ok()
            };
            let h_kb = unsafe {
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_thread_kb_proc), None, 0).ok()
            };

            unsafe {
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if let Some(h) = h_mouse {
                    let _ = UnhookWindowsHookEx(h);
                }
                if let Some(h) = h_kb {
                    let _ = UnhookWindowsHookEx(h);
                }
            }

            HOOK_CTX.with(|slot| {
                *slot.borrow_mut() = None;
            });
        });

        Self { thread_id }
    }

    pub fn stop(&self) {
        let tid = self.thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
    }
}

impl Drop for DedicatedHookThread {
    fn drop(&mut self) {
        self.stop();
    }
}

fn notify_ui_coalesced(flags: &HookSharedFlags, hwnd_raw: isize, msg: u32) {
    if hwnd_raw != 0 && !flags.notify_pending.swap(true, Ordering::AcqRel) {
        let ok = unsafe {
            PostMessageW(
                Some(HWND(hwnd_raw as *mut std::ffi::c_void)),
                msg,
                WPARAM(0),
                LPARAM(0),
            )
            .is_ok()
        };
        if !ok {
            flags.notify_pending.store(false, Ordering::Release);
        }
    }
}

fn notify_ui(hwnd_raw: isize, msg: u32) {
    if hwnd_raw != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut std::ffi::c_void)),
                msg,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

unsafe extern "system" fn hook_thread_mouse_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if info.dwExtraInfo != AITIY_INJECTED_TAG {
            let msg = wparam.0 as u32;
            let pt = Point::new(info.pt.x as f32, info.pt.y as f32);

            let suppress = HOOK_CTX.with(|slot| {
                let Ok(guard) = slot.try_borrow() else {
                    return false;
                };
                let Some(ctx) = guard.as_ref() else {
                    return false;
                };
                if ctx.flags.paused.load(Ordering::Relaxed)
                    || ctx.flags.overlay_busy.load(Ordering::Relaxed)
                {
                    ctx.flags.right_button_captured.store(false, Ordering::Relaxed);
                    return false;
                }

                match msg {
                    WM_RBUTTONDOWN => {
                        if !ctx.flags.gesture_enabled.load(Ordering::Relaxed)
                            || now_epoch_ms() < ctx.flags.rclick_cooldown_until_ms.load(Ordering::Acquire)
                            || is_point_on_taskbar(pt)
                            || is_point_on_own_window(pt)
                            || is_point_on_elevated_window(pt)
                            || (ctx.exclude_check)()
                        {
                            return false;
                        }
                        ctx.flags.right_button_captured.store(true, Ordering::Relaxed);
                        let _ = ctx.tx.send(HookInputMessage::RightDown(pt));
                        notify_ui(ctx.notify_hwnd, ctx.notify_msg);
                        true
                    }
                    WM_MOUSEMOVE => {
                        let capturing = ctx.flags.right_button_captured.load(Ordering::Relaxed);
                        let find_on = ctx.flags.find_mouse_enabled.load(Ordering::Relaxed);
                        if capturing || find_on {
                            let _ = ctx.tx.send(HookInputMessage::MouseMove(pt));
                            notify_ui_coalesced(&ctx.flags, ctx.notify_hwnd, ctx.notify_msg);
                        }
                        false
                    }
                    WM_RBUTTONUP => {
                        if ctx
                            .flags
                            .right_button_captured
                            .swap(false, Ordering::Relaxed)
                        {
                            let _ = ctx.tx.send(HookInputMessage::RightUp(pt));
                            notify_ui(ctx.notify_hwnd, ctx.notify_msg);
                            true
                        } else {
                            false
                        }
                    }
                    _ => false,
                }
            });

            if suppress {
                return LRESULT(1);
            }
        }
    }

    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn is_vk_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn normalize_vk(vk: u32) -> u32 {
    match vk {
        0xA0 | 0xA1 => 0x10, // LShift / RShift -> Shift
        0xA2 | 0xA3 => 0x11, // LCtrl / RCtrl -> Ctrl
        0xA4 | 0xA5 => 0x12, // LAlt / RAlt -> Alt
        other => other,
    }
}

fn is_pure_modifier_vk(vk: u32) -> bool {
    matches!(normalize_vk(vk), 0x10 | 0x11 | 0x12 | 0x5B | 0x5C)
}

unsafe extern "system" fn hook_thread_kb_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
        let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;
        if is_down || is_up {
            let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            // Immediately bypass our own synthetic keyboard shortcuts (< 50ns, zero deadlock/echo)
            if kb.dwExtraInfo == AITIY_INJECTED_TAG {
                return unsafe { CallNextHookEx(None, code, wparam, lparam) };
            }
            let raw_vk = kb.vkCode;
            let norm_vk = normalize_vk(raw_vk);

            let suppress = HOOK_CTX.with(|slot| {
                let Ok(guard) = slot.try_borrow() else {
                    return false;
                };
                let Some(ctx) = guard.as_ref() else {
                    return false;
                };

                // 1. Live hotkey rebinding capture mode (works even when focus is on another window!)
                if ctx.flags.rebinding_scroll_key.load(Ordering::Acquire) {
                    if is_down {
                        ctx.flags.rebinding_scroll_key.store(false, Ordering::Release);
                        let new_vk = if norm_vk == 0x1B {
                            0 // Esc cancels rebinding
                        } else {
                            ctx.flags
                                .long_scroll_toggle_vk
                                .store(norm_vk, Ordering::Release);
                            ctx.flags.long_scroll_key_held.store(true, Ordering::Release);
                            norm_vk
                        };
                        let _ = ctx.tx.send(HookInputMessage::ScrollKeyRebound(new_vk));
                        notify_ui(ctx.notify_hwnd, ctx.notify_msg);
                        let panel_raw = ctx.flags.long_scroll_hwnd.load(Ordering::Acquire);
                        if panel_raw != 0 {
                            notify_ui(panel_raw, WM_AITIY_LONG_KEY_REBOUND);
                        }
                        // Never swallow pure modifier keys (Shift/Ctrl/Alt) so Windows modifier state stays clean
                        return !is_pure_modifier_vk(raw_vk);
                    }
                    return false;
                }

                // 2. Global start/pause toggle & Esc cancel while Long Screenshot is active
                if ctx.flags.long_scroll_active.load(Ordering::Acquire) {
                    let bound_vk = normalize_vk(ctx.flags.long_scroll_toggle_vk.load(Ordering::Acquire));
                    if is_down && norm_vk == 0x1B {
                        let panel_raw = ctx.flags.long_scroll_hwnd.load(Ordering::Acquire);
                        if panel_raw != 0 {
                            notify_ui(panel_raw, WM_AITIY_LONG_CANCEL);
                        }
                        return true;
                    }
                    if norm_vk == bound_vk {
                        if is_down {
                            if !ctx.flags.long_scroll_key_held.swap(true, Ordering::AcqRel) {
                                let panel_raw = ctx.flags.long_scroll_hwnd.load(Ordering::Acquire);
                                if panel_raw != 0 {
                                    notify_ui(panel_raw, WM_AITIY_LONG_TOGGLE);
                                }
                            }
                        } else if is_up {
                            ctx.flags.long_scroll_key_held.store(false, Ordering::Release);
                        }
                        // Swallow non-modifier toggle keys (e.g. Space) so Chrome doesn't jump PageDown!
                        return !is_pure_modifier_vk(raw_vk);
                    }
                    return false;
                }

                // 2b. Global Esc cancel while Screenshot overlay is active (works even if
                // Windows foreground-lock prevented SetForegroundWindow from granting focus!)
                let shot_raw = ctx.flags.screenshot_hwnd.load(Ordering::Acquire);
                if shot_raw != 0 && is_down && norm_vk == 0x1B {
                    notify_ui(shot_raw, WM_AITIY_SCREENSHOT_ESC);
                    return true;
                }

                // 3. Normal KeyEcho HUD tracking
                if is_down {
                    if ctx.flags.paused.load(Ordering::Relaxed)
                        || !ctx.flags.key_echo_enabled.load(Ordering::Relaxed)
                        || ctx.flags.overlay_busy.load(Ordering::Relaxed)
                    {
                        return false;
                    }
                    let _ = ctx.tx.send(HookInputMessage::KeyDown {
                        vk_code: raw_vk,
                        ctrl: is_vk_down(VK_CONTROL.0),
                        alt: is_vk_down(VK_MENU.0),
                        shift: is_vk_down(VK_SHIFT.0),
                        win: is_vk_down(VK_LWIN.0) || is_vk_down(VK_RWIN.0),
                    });
                    notify_ui_coalesced(&ctx.flags, ctx.notify_hwnd, ctx.notify_msg);
                }
                false
            });

            if suppress {
                return LRESULT(1);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
