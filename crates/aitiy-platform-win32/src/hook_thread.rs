use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetCursorPos, GetMessageW, GetWindowRect, PostMessageW,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT,
    MSG, MSLLHOOKSTRUCT, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_CLOSE, WM_KEYDOWN, WM_KEYUP,
    WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};
use zui_core::Point;

use crate::clipboard::clipboard_sequence_number;
use crate::window_mgr::{
    is_point_on_elevated_window, is_point_on_own_window, is_point_on_taskbar,
};

const VK_C_CODE: u32 = 0x43;
const QUICK_FILL_HELD_STALE_MS: u64 = 1500;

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
    /// Set to `true` while the FindMouse spotlight animation is visibly active so the hook thread
    /// forwards throttled cursor updates (~60Hz) only during the 900ms animation.
    pub find_mouse_active: AtomicBool,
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
    /// `true` when Rack hover edge-reveal (`Ctrl + top edge`) is active so the hook thread
    /// detects it event-driven with 0 idle UI timer wakeups.
    pub rack_edge_enabled: AtomicBool,
    pub rack_edge_left_x: AtomicI32,
    pub rack_edge_right_x: AtomicI32,
    pub rack_edge_top_y: AtomicI32,
    pub rack_edge_last_emit_ms: AtomicU64,
    /// `true` when Double-Copy Quick Fill (2x Ctrl+C) is enabled.
    pub quick_fill_enabled: AtomicBool,
    /// Maximum interval (ms) between two Ctrl+C presses to trigger Quick Fill.
    pub quick_fill_window_ms: AtomicU64,
    /// Active Quick Fill picker HWND (raw `isize`, 0 when closed) for reliable global Esc exit.
    pub quick_fill_hwnd: AtomicIsize,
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
            find_mouse_active: AtomicBool::new(false),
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
            rack_edge_enabled: AtomicBool::new(false),
            rack_edge_left_x: AtomicI32::new(0),
            rack_edge_right_x: AtomicI32::new(0),
            rack_edge_top_y: AtomicI32::new(4),
            rack_edge_last_emit_ms: AtomicU64::new(0),
            quick_fill_enabled: AtomicBool::new(true),
            quick_fill_window_ms: AtomicU64::new(450),
            quick_fill_hwnd: AtomicIsize::new(0),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub enum HookInputMessage {
    RightDown(Point),
    MouseMove(Point),
    FindMouseTriggered(Point),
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
    /// Emitted when `Ctrl + cursor at top work-area edge` requests expanding the hidden Rack.
    RackEdgeReveal,
    /// Emitted when the user presses `Ctrl+C` twice within the configured time window.
    /// Carries the clipboard sequence number observed before the first `Ctrl+C` so the UI
    /// thread can verify that the clipboard actually changed (ignoring terminal `Ctrl+C` interrupts).
    DoubleCopy { seq_before: u32 },
}

struct HookThreadContext {
    flags: Arc<HookSharedFlags>,
    tx: mpsc::Sender<HookInputMessage>,
    notify_hwnd: isize,
    notify_msg: u32,
    exclude_check: Box<dyn Fn() -> bool + Send>,
    /// Hook-thread-local state for Double-Copy detection (zero cross-thread atomics / false sharing).
    qf_c_held: Cell<bool>,
    qf_c_held_since_ms: Cell<u64>,
    qf_last_copy_ms: Cell<u64>,
    qf_seq_before_first_copy: Cell<u32>,
}

thread_local! {
    static HOOK_CTX: std::cell::RefCell<Option<HookThreadContext>> = const { std::cell::RefCell::new(None) };
}

/// Runs `WH_MOUSE_LL` and `WH_KEYBOARD_LL` on a dedicated ultra-lightweight Win32 thread.
/// Even if the UI thread performs heavy D2D/PNG/OCR/network work, Windows mouse & keyboard
/// input NEVER freezes!
/// Zero-allocation mouse shake detector running directly on the low-level hook thread so
/// normal desktop/gaming mouse movement never pushes to the UI channel or wakes the UI thread.
struct HookShakeDetector {
    has_last: bool,
    last_x: f32,
    anchor_x: f32,
    last_dir: i8,
    rev_times: [u64; 4],
    rev_len: usize,
    last_active_emit_ms: u64,
}

impl HookShakeDetector {
    const fn new() -> Self {
        Self {
            has_last: false,
            last_x: 0.0,
            anchor_x: 0.0,
            last_dir: 0,
            rev_times: [0; 4],
            rev_len: 0,
            last_active_emit_ms: 0,
        }
    }

    fn on_move(&mut self, x: f32, now_ms: u64) -> bool {
        if !self.has_last {
            self.has_last = true;
            self.last_x = x;
            self.anchor_x = x;
            return false;
        }
        let dx = x - self.last_x;
        let dir = if dx > 4.0 {
            1
        } else if dx < -4.0 {
            -1
        } else {
            0
        };
        if dir == 0 {
            return false;
        }
        self.last_x = x;
        if self.last_dir == 0 {
            self.anchor_x = x;
            self.last_dir = dir;
            return false;
        }
        if dir == self.last_dir {
            if (dir > 0 && x > self.anchor_x) || (dir < 0 && x < self.anchor_x) {
                self.anchor_x = x;
            }
            return false;
        }
        if (x - self.anchor_x).abs() < 45.0 {
            return false;
        }
        self.last_dir = dir;
        self.anchor_x = x;

        // Prune reversals older than 420ms
        let mut keep = 0usize;
        for i in 0..self.rev_len {
            if now_ms.saturating_sub(self.rev_times[i]) <= 420 {
                self.rev_times[keep] = self.rev_times[i];
                keep += 1;
            }
        }
        self.rev_len = keep;
        if self.rev_len < self.rev_times.len() {
            self.rev_times[self.rev_len] = now_ms;
            self.rev_len += 1;
        } else {
            self.rev_times.copy_within(1.., 0);
            self.rev_times[3] = now_ms;
        }
        if self.rev_len >= 4 {
            self.rev_len = 0;
            self.last_dir = 0;
            self.last_active_emit_ms = now_ms;
            return true;
        }
        false
    }
}

thread_local! {
    static HOOK_SHAKE: std::cell::RefCell<HookShakeDetector> =
        const { std::cell::RefCell::new(HookShakeDetector::new()) };
}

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
                    qf_c_held: Cell::new(false),
                    qf_c_held_since_ms: Cell::new(0),
                    qf_last_copy_ms: Cell::new(0),
                    qf_seq_before_first_copy: Cell::new(0),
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

                // Dismiss active Quick Fill picker immediately on any click outside its bounds,
                // even when Windows foreground-lock prevented the popup from gaining focus.
                if matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN) {
                    let qf_raw = ctx.flags.quick_fill_hwnd.load(Ordering::Acquire);
                    if qf_raw != 0 {
                        let qf_hwnd = HWND(qf_raw as *mut std::ffi::c_void);
                        let mut rc = RECT::default();
                        if unsafe { GetWindowRect(qf_hwnd, &mut rc).is_ok() } {
                            let inside = info.pt.x >= rc.left
                                && info.pt.x < rc.right
                                && info.pt.y >= rc.top
                                && info.pt.y < rc.bottom;
                            if !inside {
                                ctx.flags.quick_fill_hwnd.store(0, Ordering::Release);
                                notify_ui(qf_raw, WM_CLOSE);
                            }
                        }
                    }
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
                        if capturing {
                            let _ = ctx.tx.send(HookInputMessage::MouseMove(pt));
                            notify_ui_coalesced(&ctx.flags, ctx.notify_hwnd, ctx.notify_msg);
                        } else {
                            // Zero-syscall fast path: only query Ctrl when cursor is inside the 4px top strip.
                            if ctx.flags.rack_edge_enabled.load(Ordering::Relaxed)
                                && info.pt.y <= ctx.flags.rack_edge_top_y.load(Ordering::Relaxed)
                                && info.pt.x >= ctx.flags.rack_edge_left_x.load(Ordering::Relaxed)
                                && info.pt.x <= ctx.flags.rack_edge_right_x.load(Ordering::Relaxed)
                                && is_vk_down(VK_CONTROL.0)
                            {
                                let now_ms = now_epoch_ms();
                                let prev = ctx.flags.rack_edge_last_emit_ms.load(Ordering::Relaxed);
                                if now_ms.saturating_sub(prev) >= 250 {
                                    ctx.flags.rack_edge_last_emit_ms.store(now_ms, Ordering::Relaxed);
                                    let _ = ctx.tx.send(HookInputMessage::RackEdgeReveal);
                                    notify_ui_coalesced(&ctx.flags, ctx.notify_hwnd, ctx.notify_msg);
                                }
                            }
                            if ctx.flags.find_mouse_enabled.load(Ordering::Relaxed) {
                                let now_ms = now_epoch_ms();
                                let triggered = HOOK_SHAKE.with(|s| s.borrow_mut().on_move(pt.x, now_ms));
                                if triggered {
                                    let _ = ctx.tx.send(HookInputMessage::FindMouseTriggered(pt));
                                    notify_ui_coalesced(&ctx.flags, ctx.notify_hwnd, ctx.notify_msg);
                                } else if ctx.flags.find_mouse_active.load(Ordering::Relaxed) {
                                    let send_pos = HOOK_SHAKE.with(|s| {
                                        let mut d = s.borrow_mut();
                                        if now_ms.saturating_sub(d.last_active_emit_ms) >= 16 {
                                            d.last_active_emit_ms = now_ms;
                                            true
                                        } else {
                                            false
                                        }
                                    });
                                    if send_pos {
                                        let _ = ctx.tx.send(HookInputMessage::MouseMove(pt));
                                        notify_ui_coalesced(&ctx.flags, ctx.notify_hwnd, ctx.notify_msg);
                                    }
                                }
                            }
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

                // 2b. Global Esc cancel while Screenshot overlay or Quick Fill picker is active
                // (works even if Windows foreground-lock prevented SetForegroundWindow from granting focus!)
                let shot_raw = ctx.flags.screenshot_hwnd.load(Ordering::Acquire);
                if shot_raw != 0 && is_down && norm_vk == 0x1B {
                    notify_ui(shot_raw, WM_AITIY_SCREENSHOT_ESC);
                    return true;
                }
                if is_down
                    && norm_vk == 0x1B
                    && ctx.flags.quick_fill_hwnd.load(Ordering::Acquire) != 0
                {
                    let qf_raw = ctx.flags.quick_fill_hwnd.swap(0, Ordering::AcqRel);
                    if qf_raw != 0 {
                        notify_ui(qf_raw, WM_CLOSE);
                        return true;
                    }
                }

                // 2c. Rack edge-reveal when cursor is already parked at top edge and user presses Ctrl
                if is_down
                    && norm_vk == 0x11
                    && !ctx.flags.paused.load(Ordering::Relaxed)
                    && !ctx.flags.overlay_busy.load(Ordering::Relaxed)
                    && ctx.flags.rack_edge_enabled.load(Ordering::Relaxed)
                {
                    let mut pt = POINT::default();
                    if unsafe { GetCursorPos(&mut pt).is_ok() }
                        && pt.y <= ctx.flags.rack_edge_top_y.load(Ordering::Relaxed)
                        && pt.x >= ctx.flags.rack_edge_left_x.load(Ordering::Relaxed)
                        && pt.x <= ctx.flags.rack_edge_right_x.load(Ordering::Relaxed)
                    {
                        let now_ms = now_epoch_ms();
                        let prev = ctx.flags.rack_edge_last_emit_ms.load(Ordering::Relaxed);
                        if now_ms.saturating_sub(prev) >= 250 {
                            ctx.flags.rack_edge_last_emit_ms.store(now_ms, Ordering::Relaxed);
                            let _ = ctx.tx.send(HookInputMessage::RackEdgeReveal);
                            notify_ui_coalesced(&ctx.flags, ctx.notify_hwnd, ctx.notify_msg);
                        }
                    }
                }

                // 2d. Double-Copy Quick Fill detector (2x Ctrl+C within configured time window)
                if raw_vk == VK_C_CODE {
                    if is_up {
                        ctx.qf_c_held.set(false);
                    } else if is_down
                        && !ctx.flags.paused.load(Ordering::Relaxed)
                        && !ctx.flags.overlay_busy.load(Ordering::Relaxed)
                        && ctx.flags.quick_fill_enabled.load(Ordering::Relaxed)
                    {
                        let pure_ctrl_c = is_vk_down(VK_CONTROL.0)
                            && !is_vk_down(VK_MENU.0)
                            && !is_vk_down(VK_SHIFT.0)
                            && !is_vk_down(VK_LWIN.0)
                            && !is_vk_down(VK_RWIN.0);
                        if pure_ctrl_c {
                            let now_ms = now_epoch_ms();
                            // Recover automatically if a prior WM_KEYUP was lost across UAC/lockscreen
                            let stale_held = ctx.qf_c_held.get()
                                && now_ms.saturating_sub(ctx.qf_c_held_since_ms.get())
                                    > QUICK_FILL_HELD_STALE_MS;
                            if !ctx.qf_c_held.get() || stale_held {
                                ctx.qf_c_held.set(true);
                                ctx.qf_c_held_since_ms.set(now_ms);
                                let prev = ctx.qf_last_copy_ms.get();
                                let window_ms = ctx
                                    .flags
                                    .quick_fill_window_ms
                                    .load(Ordering::Relaxed)
                                    .clamp(180, 1500);
                                if prev > 0 && now_ms.saturating_sub(prev) <= window_ms {
                                    ctx.qf_last_copy_ms.set(0);
                                    let seq_before = ctx.qf_seq_before_first_copy.get();
                                    let _ = ctx
                                        .tx
                                        .send(HookInputMessage::DoubleCopy { seq_before });
                                    notify_ui_coalesced(&ctx.flags, ctx.notify_hwnd, ctx.notify_msg);
                                } else {
                                    ctx.qf_last_copy_ms.set(now_ms);
                                    ctx.qf_seq_before_first_copy
                                        .set(clipboard_sequence_number());
                                }
                            }
                        } else if ctx.qf_last_copy_ms.get() != 0 {
                            ctx.qf_last_copy_ms.set(0);
                        }
                    }
                } else if is_down && ctx.qf_last_copy_ms.get() != 0 && !is_pure_modifier_vk(raw_vk)
                {
                    // Any other non-modifier key breaks the double-copy sequence
                    ctx.qf_last_copy_ms.set(0);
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
