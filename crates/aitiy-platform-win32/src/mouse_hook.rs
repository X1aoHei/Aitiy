use std::cell::RefCell;

use aitiy_platform::PlatformError;
use tracing::info;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, MSLLHOOKSTRUCT, WH_MOUSE_LL,
    WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP,
};
use zui_core::Point;

use crate::hook_thread::AITIY_INJECTED_TAG;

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

/// Replays a genuine OS-level right-click via `SendInput(INPUT_MOUSE)` on a detached thread,
/// tagged with `AITIY_INJECTED_TAG` so `DedicatedHookThread` passes it straight through
/// without ever re-capturing or blocking. Works universally across Win11 Explorer/WinUI 3,
/// Chrome/Edge/Electron, Desktop, titlebars/non-client areas, and popup menus, while preserving
/// live Shift/Ctrl/Alt modifier keys.
pub fn replay_right_click_at(_screen_pt: Point) {
    std::thread::spawn(move || {
        let inputs = [
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_RIGHTDOWN,
                        time: 0,
                        dwExtraInfo: AITIY_INJECTED_TAG,
                    },
                },
            },
            INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: 0,
                        dwFlags: MOUSEEVENTF_RIGHTUP,
                        time: 0,
                        dwExtraInfo: AITIY_INJECTED_TAG,
                    },
                },
            },
        ];
        unsafe {
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    });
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
