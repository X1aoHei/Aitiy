use std::cell::RefCell;

use aitiy_platform::PlatformError;
use tracing::info;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK, KBDLLHOOKSTRUCT, WH_KEYBOARD_LL,
    WM_KEYDOWN, WM_SYSKEYDOWN,
};

#[derive(Debug, Clone, Copy)]
pub struct KeyboardHookEvent {
    pub vk_code: u32,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

type KeyHookCallback = Box<dyn FnMut(KeyboardHookEvent)>;

thread_local! {
    static ACTIVE_KEY_CALLBACK: RefCell<Option<KeyHookCallback>> = const { RefCell::new(None) };
}

pub struct Win32KeyboardHook {
    hhook: HHOOK,
}

impl Win32KeyboardHook {
    pub fn install<F>(callback: F) -> Result<Self, PlatformError>
    where
        F: FnMut(KeyboardHookEvent) + 'static,
    {
        ACTIVE_KEY_CALLBACK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(callback));
        });

        let hhook = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), None, 0)
                .map_err(|e| PlatformError::Os(format!("SetWindowsHookExW(KB) failed: {e}")))?
        };
        info!("Installed global WH_KEYBOARD_LL hook");
        Ok(Self { hhook })
    }
}

impl Drop for Win32KeyboardHook {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWindowsHookEx(self.hhook);
        }
        ACTIVE_KEY_CALLBACK.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
}

fn is_vk_down(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 {
        let msg = wparam.0 as u32;
        if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
            let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let ev = KeyboardHookEvent {
                vk_code: kb.vkCode,
                ctrl: is_vk_down(VK_CONTROL.0),
                alt: is_vk_down(VK_MENU.0),
                shift: is_vk_down(VK_SHIFT.0),
                win: is_vk_down(VK_LWIN.0) || is_vk_down(VK_RWIN.0),
            };
            ACTIVE_KEY_CALLBACK.with(|slot| {
                if let Ok(mut guard) = slot.try_borrow_mut() {
                    if let Some(cb) = guard.as_mut() {
                        cb(ev);
                    }
                }
            });
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
