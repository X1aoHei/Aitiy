use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use aitiy_config::QuickFillMode;
use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, CUIAutomation, IUIAutomation, IUIAutomation2,
    IUIAutomationCacheRequest, IUIAutomationElement, IUIAutomationValuePattern,
    TreeScope_Descendants, TreeScope_Element, UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_HasKeyboardFocusPropertyId, UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsValuePatternAvailablePropertyId, UIA_NamePropertyId,
    UIA_ValueIsReadOnlyPropertyId, UIA_ValuePatternId,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, VIRTUAL_KEY,
    VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GetAncestor, GetForegroundWindow, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, PeekMessageW, SetForegroundWindow, ShowWindow,
    ASFW_ANY, GA_ROOT, GA_ROOTOWNER, MSG, PM_NOREMOVE, SW_RESTORE,
};

use crate::clipboard::{clipboard_sequence_number, set_clipboard_text};
use crate::hook_thread::AITIY_INJECTED_TAG;
use crate::window_mgr::{is_pid_higher_privilege, resolve_real_window_pid};

static QUICK_FILL_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct InFlightGuard;

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        QUICK_FILL_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// RAII guard ensuring `CoUninitialize()` always runs AFTER all COM interfaces (such as
/// `IUIAutomation`) declared later in the scope have been released, even on panic.
struct ComMtaGuard(bool);

impl ComMtaGuard {
    fn init() -> Self {
        let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        Self(ok)
    }
}

impl Drop for ComMtaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Reason why a Silent Quick Fill fell back to ForegroundPaste.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickFillFallbackReason {
    /// Target window was minimized to the taskbar and had to be restored first.
    Minimized,
    /// Target input already contained text (or is a rich Document); pasting preserves content & undo.
    HasExistingText,
    /// Target control does not support background UIA `ValuePattern::SetValue`.
    Unsupported,
}

/// Request payload dispatched to the background auto-fill worker.
#[derive(Debug, Clone)]
pub struct QuickFillRequest {
    pub hwnd: isize,
    pub pid: u32,
    pub app_label: String,
    pub text: String,
    /// Clipboard sequence number recorded when `text` was read, for O(1) staleness check.
    pub clip_seq: u32,
    pub mode: QuickFillMode,
    pub fallback_to_paste: bool,
}

/// Outcome reported back to the UI thread after auto-fill finishes.
#[derive(Debug, Clone)]
pub enum QuickFillOutcome {
    SilentSuccess {
        app_label: String,
    },
    PastedSuccess {
        app_label: String,
        fallback: Option<QuickFillFallbackReason>,
    },
    ElevatedDenied {
        app_label: String,
    },
    WindowClosed {
        app_label: String,
    },
    Failed {
        app_label: String,
        reason: String,
    },
}

struct ResolvedEdit {
    elem: IUIAutomationElement,
    ctrl_type: windows::Win32::UI::Accessibility::UIA_CONTROLTYPE_ID,
    /// Already-validated (non-read-only) ValuePattern if retrieved during probing.
    value_pattern: Option<IUIAutomationValuePattern>,
    /// True if `is_read_only` was already verified as `false` via cached/live properties.
    verified_writable: bool,
}

enum SilentAttempt {
    Succeeded,
    Failed {
        reason: QuickFillFallbackReason,
        cached_elem: Option<IUIAutomationElement>,
    },
}

/// Reliably activates `hwnd` even from a background timer or worker thread by ensuring a
/// USER32 message queue exists and briefly attaching to the foreground thread's input queue.
pub fn activate_window_foreground(hwnd: HWND) {
    force_foreground_window(hwnd);
}

/// Grants foreground activation rights to the target window's process while Aitiy's picker
/// window still owns the foreground. Must be called on the UI thread BEFORE closing the picker.
pub fn grant_foreground_to_window(hwnd_raw: isize, pid: u32) {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let hwnd = HWND(hwnd_raw as *mut c_void);
        if !hwnd.0.is_null() {
            let mut host_pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut host_pid));
            if host_pid != 0 && host_pid != pid {
                let _ = AllowSetForegroundWindow(host_pid);
            }
        }
    }
}

/// Executes a Quick Fill request on a detached MTA COM thread so UIA IPC and window
/// activation delays never stall the main UI message loop.
pub fn execute_quick_fill_async<F>(req: QuickFillRequest, on_done: F)
where
    F: FnOnce(QuickFillOutcome) + Send + 'static,
{
    if QUICK_FILL_IN_FLIGHT.swap(true, Ordering::AcqRel) {
        on_done(QuickFillOutcome::Failed {
            app_label: req.app_label,
            reason: "上一次填入正在进行中".into(),
        });
        return;
    }
    thread::spawn(move || {
        let _guard = InFlightGuard;
        let outcome = execute_quick_fill_sync(&req);
        on_done(outcome);
    });
}

fn execute_quick_fill_sync(req: &QuickFillRequest) -> QuickFillOutcome {
    let hwnd = HWND(req.hwnd as *mut c_void);
    if hwnd.0.is_null() || unsafe { !IsWindow(Some(hwnd)).as_bool() } {
        return QuickFillOutcome::WindowClosed {
            app_label: req.app_label.clone(),
        };
    }

    let real_pid = if req.pid != 0 {
        req.pid
    } else {
        let mut host_pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut host_pid));
        }
        resolve_real_window_pid(hwnd, host_pid)
    };
    if is_pid_higher_privilege(real_pid) {
        return QuickFillOutcome::ElevatedDenied {
            app_label: req.app_label.clone(),
        };
    }

    let _com_guard = ComMtaGuard::init();
    let uia = create_uia();

    match req.mode {
        QuickFillMode::Silent => match try_silent_uia_fill(uia.as_ref(), hwnd, real_pid, &req.text) {
            SilentAttempt::Succeeded => QuickFillOutcome::SilentSuccess {
                app_label: req.app_label.clone(),
            },
            SilentAttempt::Failed {
                reason,
                cached_elem,
            } => {
                if req.fallback_to_paste {
                    foreground_paste_fill(
                        req,
                        uia.as_ref(),
                        hwnd,
                        real_pid,
                        Some(reason),
                        cached_elem,
                    )
                } else {
                    let msg = match reason {
                        QuickFillFallbackReason::Minimized => "窗口已最小化，无法后台静默写入",
                        QuickFillFallbackReason::HasExistingText => {
                            "目标输入框为文档或已有内容，为避免覆盖已跳过静默写入"
                        }
                        QuickFillFallbackReason::Unsupported => "未找到支持后台写入的输入框",
                    };
                    QuickFillOutcome::Failed {
                        app_label: req.app_label.clone(),
                        reason: msg.into(),
                    }
                }
            }
        },
        QuickFillMode::ForegroundPaste => {
            foreground_paste_fill(req, uia.as_ref(), hwnd, real_pid, None, None)
        }
    }
}

fn create_uia() -> Option<IUIAutomation> {
    let uia: IUIAutomation =
        unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()? };
    if let Ok(uia2) = uia.cast::<IUIAutomation2>() {
        unsafe {
            let _ = uia2.SetConnectionTimeout(250);
            let _ = uia2.SetTransactionTimeout(500);
        }
    }
    Some(uia)
}

fn build_edit_cache_request(uia: &IUIAutomation) -> Option<IUIAutomationCacheRequest> {
    let req = unsafe { uia.CreateCacheRequest() }.ok()?;
    unsafe {
        let _ = req.SetTreeScope(TreeScope_Element);
        let _ = req.SetAutomationElementMode(AutomationElementMode_Full);
        let _ = req.AddProperty(UIA_ControlTypePropertyId);
        let _ = req.AddProperty(UIA_HasKeyboardFocusPropertyId);
        let _ = req.AddProperty(UIA_BoundingRectanglePropertyId);
        let _ = req.AddProperty(UIA_IsValuePatternAvailablePropertyId);
        let _ = req.AddProperty(UIA_ValueIsReadOnlyPropertyId);
        let _ = req.AddProperty(UIA_NamePropertyId);
        let _ = req.AddProperty(UIA_AutomationIdPropertyId);
    }
    Some(req)
}

fn try_silent_uia_fill(
    uia: Option<&IUIAutomation>,
    hwnd: HWND,
    real_pid: u32,
    text: &str,
) -> SilentAttempt {
    if unsafe { IsIconic(hwnd).as_bool() } {
        return SilentAttempt::Failed {
            reason: QuickFillFallbackReason::Minimized,
            cached_elem: None,
        };
    }
    let Some(uia) = uia else {
        return SilentAttempt::Failed {
            reason: QuickFillFallbackReason::Unsupported,
            cached_elem: None,
        };
    };
    let Some(resolved) = find_editable_element(uia, hwnd, real_pid) else {
        return SilentAttempt::Failed {
            reason: QuickFillFallbackReason::Unsupported,
            cached_elem: None,
        };
    };

    // For `Document` controls (e.g. Notepad / Word / rich editors), calling `CurrentValue()` can
    // copy megabytes of text across COM IPC and `SetValue` would wipe the whole document.
    // Safely fall back to pasting at the caret instead.
    if resolved.ctrl_type == UIA_DocumentControlTypeId {
        return SilentAttempt::Failed {
            reason: QuickFillFallbackReason::HasExistingText,
            cached_elem: Some(resolved.elem),
        };
    }

    let vp = match resolved.value_pattern {
        Some(vp) => vp,
        None => {
            let Ok(unk) = (unsafe { resolved.elem.GetCurrentPattern(UIA_ValuePatternId) }) else {
                return SilentAttempt::Failed {
                    reason: QuickFillFallbackReason::Unsupported,
                    cached_elem: Some(resolved.elem),
                };
            };
            let Ok(vp) = unk.cast::<IUIAutomationValuePattern>() else {
                return SilentAttempt::Failed {
                    reason: QuickFillFallbackReason::Unsupported,
                    cached_elem: Some(resolved.elem),
                };
            };
            vp
        }
    };
    if !resolved.verified_writable
        && unsafe { vp.CurrentIsReadOnly() }
            .map(|b| b.as_bool())
            .unwrap_or(false)
    {
        return SilentAttempt::Failed {
            reason: QuickFillFallbackReason::Unsupported,
            cached_elem: Some(resolved.elem),
        };
    }

    // Protect existing user text in `Edit` fields: `SetValue` replaces the entire field without undo.
    if let Ok(existing) = unsafe { vp.CurrentValue() } {
        if !existing.is_empty() {
            return SilentAttempt::Failed {
                reason: QuickFillFallbackReason::HasExistingText,
                cached_elem: Some(resolved.elem),
            };
        }
    }

    let bstr = BSTR::from(text);
    if unsafe { vp.SetValue(&bstr).is_ok() } {
        SilentAttempt::Succeeded
    } else {
        SilentAttempt::Failed {
            reason: QuickFillFallbackReason::Unsupported,
            cached_elem: Some(resolved.elem),
        }
    }
}

/// Verifies that a focused UIA element actually belongs to `target_hwnd` (preventing
/// cross-window contamination when Chrome/VS Code/WeChat have multiple windows under one PID).
fn focused_belongs_to_hwnd(elem: &IUIAutomationElement, target_hwnd: HWND, win_rc: &RECT) -> bool {
    if let Ok(native) = unsafe { elem.CurrentNativeWindowHandle() } {
        if !native.0.is_null() {
            let root = unsafe { GetAncestor(native, GA_ROOT) };
            return root == target_hwnd || native == target_hwnd;
        }
    }
    // Windowless UIA element (e.g. Chrome/Electron DOM): require target_hwnd to be foreground
    // and the element's center to lie inside target_hwnd's bounds.
    if !is_foreground_belonging_to(target_hwnd) {
        return false;
    }
    if let Ok(rc) = unsafe { elem.CurrentBoundingRectangle() } {
        let cx = (rc.left + rc.right) / 2;
        let cy = (rc.top + rc.bottom) / 2;
        return cx >= win_rc.left && cx <= win_rc.right && cy >= win_rc.top && cy <= win_rc.bottom;
    }
    false
}

/// Locates the best editable input element (`Edit` or `Document`) inside `hwnd` using a
/// single batched `FindAllBuildCache` call so cross-process COM IPC stays minimal.
fn find_editable_element(
    uia: &IUIAutomation,
    hwnd: HWND,
    real_pid: u32,
) -> Option<ResolvedEdit> {
    let mut host_pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut host_pid));
    }
    let mut win_rc = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut win_rc) };

    // 1. Fast path: check currently focused element ONLY if it belongs to this exact `hwnd`
    if let Ok(focused) = unsafe { uia.GetFocusedElement() } {
        let fpid = unsafe { focused.CurrentProcessId() }.unwrap_or(0) as u32;
        if (fpid == real_pid || fpid == host_pid)
            && focused_belongs_to_hwnd(&focused, hwnd, &win_rc)
        {
            if let Some(resolved) = resolve_focused_editable(focused) {
                return Some(resolved);
            }
        }
    }

    let dpi_scale = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32 / 96.0;

    // 2. Single batched UIA query filtering Enabled=true & Offscreen=false & (Edit | Document)
    let root = unsafe { uia.ElementFromHandle(hwnd) }.ok()?;
    let cond_edit = unsafe {
        uia.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_EditControlTypeId.0),
        )
    }
    .ok()?;
    let cond_doc = unsafe {
        uia.CreatePropertyCondition(
            UIA_ControlTypePropertyId,
            &VARIANT::from(UIA_DocumentControlTypeId.0),
        )
    }
    .ok()?;
    let cond_type = unsafe { uia.CreateOrCondition(&cond_edit, &cond_doc) }.ok()?;
    let cond_enabled =
        unsafe { uia.CreatePropertyCondition(UIA_IsEnabledPropertyId, &VARIANT::from(true)) }
            .ok()?;
    let cond_visible =
        unsafe { uia.CreatePropertyCondition(UIA_IsOffscreenPropertyId, &VARIANT::from(false)) }
            .ok()?;
    let cond_active = unsafe { uia.CreateAndCondition(&cond_enabled, &cond_visible) }.ok()?;
    let cond = unsafe { uia.CreateAndCondition(&cond_type, &cond_active) }.ok()?;

    let cache_req = build_edit_cache_request(uia)?;
    let arr = unsafe { root.FindAllBuildCache(TreeScope_Descendants, &cond, &cache_req) }.ok()?;
    let len = unsafe { arr.Length() }.unwrap_or(0).min(256);

    let mut best: Option<(i64, ResolvedEdit)> = None;
    for i in 0..len {
        let Ok(elem) = (unsafe { arr.GetElement(i) }) else {
            continue;
        };
        let Some((score, ctrl_type)) = score_cached_candidate(&elem, win_rc.top, dpi_scale) else {
            continue;
        };
        if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
            best = Some((
                score,
                ResolvedEdit {
                    elem,
                    ctrl_type,
                    value_pattern: None,
                    verified_writable: true,
                },
            ));
        }
    }
    best.map(|(_, r)| r)
}

fn resolve_focused_editable(elem: IUIAutomationElement) -> Option<ResolvedEdit> {
    let enabled = unsafe { elem.CurrentIsEnabled() }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    if !enabled {
        return None;
    }
    let ctrl_type = unsafe { elem.CurrentControlType() }.unwrap_or_default();
    if ctrl_type != UIA_EditControlTypeId && ctrl_type != UIA_DocumentControlTypeId {
        return None;
    }
    match unsafe { elem.GetCurrentPattern(UIA_ValuePatternId) } {
        Ok(unk) => {
            if let Ok(vp) = unk.cast::<IUIAutomationValuePattern>() {
                if unsafe { vp.CurrentIsReadOnly() }
                    .map(|b| b.as_bool())
                    .unwrap_or(false)
                {
                    return None;
                }
                return Some(ResolvedEdit {
                    elem,
                    ctrl_type,
                    value_pattern: Some(vp),
                    verified_writable: true,
                });
            }
            (ctrl_type == UIA_EditControlTypeId).then_some(ResolvedEdit {
                elem,
                ctrl_type,
                value_pattern: None,
                verified_writable: false,
            })
        }
        // Read-only web page `Document` containers don't expose ValuePattern; only accept Edit here.
        Err(_) => (ctrl_type == UIA_EditControlTypeId).then_some(ResolvedEdit {
            elem,
            ctrl_type,
            value_pattern: None,
            verified_writable: false,
        }),
    }
}

/// Zero-allocation ASCII case-insensitive substring check.
fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

fn is_chrome_bar_hint(s: &str) -> bool {
    contains_ascii_ignore_case(s, "address")
        || contains_ascii_ignore_case(s, "omnibox")
        || contains_ascii_ignore_case(s, "search")
        || contains_ascii_ignore_case(s, "url")
        || s.contains("地址")
        || s.contains("搜索")
}

/// Scores a cached UIA candidate purely from local cached properties (0 extra COM IPC).
/// Returns `None` if read-only, degenerate, a non-editable web page `Document`, or an
/// unfocused top-chrome address/search bar (so WeChat/browser chat composers aren't hijacked).
fn score_cached_candidate(
    elem: &IUIAutomationElement,
    win_top: i32,
    dpi_scale: f32,
) -> Option<(i64, windows::Win32::UI::Accessibility::UIA_CONTROLTYPE_ID)> {
    let is_ro = unsafe { elem.GetCachedPropertyValue(UIA_ValueIsReadOnlyPropertyId) }
        .ok()
        .and_then(|v| bool::try_from(&v).ok())
        .unwrap_or(false);
    if is_ro {
        return None;
    }

    let ctrl_type = unsafe { elem.CachedControlType() }.unwrap_or_default();
    let has_value_pattern =
        unsafe { elem.GetCachedPropertyValue(UIA_IsValuePatternAvailablePropertyId) }
            .ok()
            .and_then(|v| bool::try_from(&v).ok())
            .unwrap_or(false);

    // Reject read-only web page `Document` containers (Chrome/Edge/Electron pages) that don't
    // expose `ValuePattern`, so they never outscore real `<input>` / `<textarea>` controls.
    if ctrl_type == UIA_DocumentControlTypeId && !has_value_pattern {
        return None;
    }

    let rc = unsafe { elem.CachedBoundingRectangle() }.ok()?;
    let w = (rc.right - rc.left).max(0) as i64;
    let h = (rc.bottom - rc.top).max(0) as i64;
    if w < 12 || h < 10 {
        return None;
    }

    let has_focus = unsafe { elem.CachedHasKeyboardFocus() }
        .map(|b| b.as_bool())
        .unwrap_or(false);

    // Reject unfocused top-chrome address/search bars outright rather than merely subtracting
    // points, so they never win as the fallback candidate in WeChat/Chrome/Notepad-with-Find.
    let top_band = (130.0 * dpi_scale).round() as i32;
    let bar_max_h = (44.0 * dpi_scale).round() as i64;
    let near_top_chrome = rc.top < win_top + top_band && h <= bar_max_h;
    if near_top_chrome && !has_focus {
        let name = unsafe { elem.CachedName() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        let auto_id = unsafe { elem.CachedAutomationId() }
            .map(|b| b.to_string())
            .unwrap_or_default();
        if is_chrome_bar_hint(&name) || is_chrome_bar_hint(&auto_id) {
            return None;
        }
    }

    let mut score: i64 = 0;
    if has_focus {
        score += 1_000_000;
    }
    if ctrl_type == UIA_EditControlTypeId {
        score += 120_000;
    }
    if has_value_pattern {
        score += 80_000;
    }
    if near_top_chrome && !has_focus {
        score -= 50_000;
    }

    score += (w * h).min(25_000);
    // Prefer lower controls (e.g. chat message composer at bottom)
    score += ((rc.top - win_top).max(0) as i64 * 15).min(25_000);
    Some((score, ctrl_type))
}

fn foreground_paste_fill(
    req: &QuickFillRequest,
    uia: Option<&IUIAutomation>,
    hwnd: HWND,
    real_pid: u32,
    fallback: Option<QuickFillFallbackReason>,
    cached_elem: Option<IUIAutomationElement>,
) -> QuickFillOutcome {
    // O(1) sequence check avoids re-reading & allocating large clipboard text when unchanged,
    // while preserving original rich HTML/RTF clipboard formats.
    if clipboard_sequence_number() != req.clip_seq && set_clipboard_text(&req.text).is_err() {
        return QuickFillOutcome::Failed {
            app_label: req.app_label.clone(),
            reason: "无法写入剪贴板".into(),
        };
    }

    let was_minimized = unsafe { IsIconic(hwnd).as_bool() };
    if was_minimized {
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        thread::sleep(Duration::from_millis(85));
    } else {
        // Brief settle so the picker's DestroyWindow finishes before we activate the target
        thread::sleep(Duration::from_millis(15));
    }

    if !activate_and_verify_foreground(hwnd) {
        return QuickFillOutcome::Failed {
            app_label: req.app_label.clone(),
            reason: "无法激活目标窗口，已取消粘贴".into(),
        };
    }

    // Reuse previously located element if window wasn't minimized; otherwise query once.
    let target_elem = if !was_minimized && cached_elem.is_some() {
        cached_elem
    } else {
        uia.and_then(|u| find_editable_element(u, hwnd, real_pid).map(|r| r.elem))
    };
    if let Some(elem) = target_elem {
        let _ = unsafe { elem.SetFocus() };
        thread::sleep(Duration::from_millis(30));
    }

    // Final safety check before injecting Ctrl+V so we never paste into an unrelated window
    if unsafe { !IsWindow(Some(hwnd)).as_bool() } || !is_foreground_belonging_to(hwnd) {
        return QuickFillOutcome::Failed {
            app_label: req.app_label.clone(),
            reason: "目标窗口失去焦点，已取消粘贴".into(),
        };
    }

    send_ctrl_v_clean();
    QuickFillOutcome::PastedSuccess {
        app_label: req.app_label.clone(),
        fallback,
    }
}

fn is_foreground_belonging_to(target_hwnd: HWND) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        fg == target_hwnd || GetAncestor(fg, GA_ROOTOWNER) == target_hwnd
    }
}

fn activate_and_verify_foreground(hwnd: HWND) -> bool {
    for max_wait_ms in [70u64, 90u64] {
        if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return false;
        }
        force_foreground_window(hwnd);
        let mut waited = 0u64;
        while waited < max_wait_ms {
            if is_foreground_belonging_to(hwnd) {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
            waited += 10;
        }
        if is_foreground_belonging_to(hwnd) {
            return true;
        }
    }
    false
}

fn force_foreground_window(hwnd: HWND) {
    unsafe {
        // Ensure this worker thread has an initialized USER32 message queue so AttachThreadInput succeeds.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);

        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let fg = GetForegroundWindow();
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(hwnd, None);
        let cur_tid = GetCurrentThreadId();

        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);

        if attached_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

fn is_vk_pressed(vk: VIRTUAL_KEY) -> bool {
    unsafe { (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 }
}

fn is_extended_modifier(vk: VIRTUAL_KEY) -> bool {
    vk == VK_RMENU || vk == VK_LWIN || vk == VK_RWIN
}

fn make_vk_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) as u16 };
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if is_extended_modifier(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if key_up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: AITIY_INJECTED_TAG,
            },
        },
    }
}

/// Sends a clean `Ctrl+V` shortcut, neutralizing any lingering physical `Shift`/`Alt`/`Win`
/// modifier keys so it never degrades into `Ctrl+Shift+V` or a bare `v`.
fn send_ctrl_v_clean() {
    let mut inputs = Vec::with_capacity(10);
    for mod_vk in [
        VK_LSHIFT, VK_RSHIFT, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN,
    ] {
        if is_vk_pressed(mod_vk) {
            inputs.push(make_vk_input(mod_vk, true));
        }
    }
    inputs.push(make_vk_input(VK_LCONTROL, false));
    inputs.push(make_vk_input(VK_V, false));
    inputs.push(make_vk_input(VK_V, true));
    inputs.push(make_vk_input(VK_LCONTROL, true));
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}
