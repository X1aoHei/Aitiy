use std::cell::RefCell;

use aitiy_platform::PlatformError;
use tracing::info;
use windows::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, MSLLHOOKSTRUCT,
    WH_MOUSE_LL, WM_CONTEXTMENU, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

const MK_RBUTTON: usize = 0x0002;
use zui_core::Point;

use crate::actions::resolve_scroll_targets;

/// Magic dwExtraInfo tag reserved for identifying synthetic events.
const AITIY_INJECTED_TAG: usize = 0x4149_5449; // "AITI"

#[derive(Debug, Clone, Copy)]
pub enum MouseHookEvent {
    RightDown(Point),
    Move(Point),
    RightUp(Point),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseHookAction {
    /// Let the OS process the event normally.
    PassThrough,
    /// Swallow this event (e.g., during an active mouse gesture).
    Suppress,
}

type HookCallback = Box<dyn FnMut(MouseHookEvent) -> MouseHookAction>;

thread_local! {
    static ACTIVE_CALLBACK: RefCell<Option<HookCallback>> = const { RefCell::new(None) };
}

pub struct Win32MouseHook {
    hhook: HHOOK,
}

impl Win32MouseHook {
    pub fn install<F>(callback: F) -> Result<Self, PlatformError>
    where
        F: FnMut(MouseHookEvent) -> MouseHookAction + 'static,
    {
        ACTIVE_CALLBACK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(callback));
        });

        let hhook = unsafe {
            SetWindowsHookExW(WH_MOUSE_LL, Some(low_level_mouse_proc), None, 0)
                .map_err(|e| PlatformError::Os(format!("SetWindowsHookExW failed: {e}")))?
        };
        info!("Installed global WH_MOUSE_LL hook");
        Ok(Self { hhook })
    }
}

impl Drop for Win32MouseHook {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWindowsHookEx(self.hhook);
        }
        ACTIVE_CALLBACK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

/// 100% asynchronous, non-blocking right-click replay using `PostMessageW`.
/// NEVER calls `NtUserSendInput` (`SendInput` / `mouse_event`), so it is mathematically
/// immune to Windows `win32k` `NtUserSendInput` kernel deadlocks!
pub fn replay_right_click_at(screen_pt: Point) {
    let sx = screen_pt.x.round() as i32;
    let sy = screen_pt.y.round() as i32;
    let chain = resolve_scroll_targets(sx, sy);
    let Some(&target) = chain.targets.first() else {
        return;
    };

    let mut client_pt = POINT { x: sx, y: sy };
    unsafe {
        let _ = ScreenToClient(target, &mut client_pt);
    }
    let client_lp = LPARAM(
        (((client_pt.y as u16 as usize) << 16) | (client_pt.x as u16 as usize)) as isize,
    );
    let screen_lp = LPARAM((((sy as u16 as usize) << 16) | (sx as u16 as usize)) as isize);

    unsafe {
        let _ = PostMessageW(Some(target), WM_RBUTTONDOWN, WPARAM(MK_RBUTTON), client_lp);
        let _ = PostMessageW(Some(target), WM_RBUTTONUP, WPARAM(0), client_lp);
        let _ = PostMessageW(
            Some(target),
            WM_CONTEXTMENU,
            WPARAM(target.0 as usize),
            screen_lp,
        );
    }
}

unsafe extern "system" fn low_level_mouse_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if info.dwExtraInfo != AITIY_INJECTED_TAG {
            let pt = Point::new(info.pt.x as f32, info.pt.y as f32);
            let ev = match wparam.0 as u32 {
                WM_RBUTTONDOWN => Some(MouseHookEvent::RightDown(pt)),
                WM_MOUSEMOVE => Some(MouseHookEvent::Move(pt)),
                WM_RBUTTONUP => Some(MouseHookEvent::RightUp(pt)),
                _ => None,
            };

            if let Some(ev) = ev {
                let action = ACTIVE_CALLBACK.with(|slot| {
                    if let Ok(mut guard) = slot.try_borrow_mut() {
                        if let Some(cb) = guard.as_mut() {
                            return cb(ev);
                        }
                    }
                    MouseHookAction::PassThrough
                });

                if action == MouseHookAction::Suppress {
                    return LRESULT(1);
                }
            }
        }
    }

    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
