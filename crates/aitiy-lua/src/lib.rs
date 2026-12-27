use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use aitiy_selection::{encode_base64, encode_url};
use mlua::{HookTriggers, Lua, String as LuaString, VmState};
use thiserror::Error;
use tracing::info;

#[derive(Debug, Error)]
pub enum LuaRuntimeError {
    #[error("Lua error: {0}")]
    Lua(#[from] mlua::Error),
    #[error("Script IO error: {0}")]
    Io(#[from] std::io::Error),
}

/// Manages user Lua scripts stored under `%APPDATA%\Aitiy-RS\scripts\`.
pub struct ScriptManager {
    pub dir: PathBuf,
}

impl ScriptManager {
    pub fn default_dir() -> PathBuf {
        std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join("Aitiy-RS").join("scripts"))
            .unwrap_or_else(|| PathBuf::from("scripts"))
    }

    pub fn ensure_ready() -> Self {
        let dir = Self::default_dir();
        let _ = fs::create_dir_all(&dir);
        let sample = dir.join("hello_qrcode.lua");
        if !sample.exists() {
            let _ = fs::write(
                &sample,
                r#"-- Aitiy-RS 示例 Lua 脚本
-- 读取剪贴板内容并弹出原生 DirectComposition 二维码浮窗
local clip = aitiy.clipboard.get_text()
local target = (clip and #clip > 0 and #clip < 200) and clip or "https://aitiy.com"
aitiy.ui.show_qrcode(target)
local cut = (utf8 and utf8.offset and utf8.offset(target, 21)) or (#target + 1)
aitiy.ui.notify("已运行 hello_qrcode.lua: " .. string.sub(target, 1, cut - 1))
"#,
            );
        }
        Self { dir }
    }

    pub fn list_scripts(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("lua"))
            .collect();
        files.sort();
        files
    }

    pub fn run_file(
        &self,
        path: &Path,
        host: Rc<RefCell<dyn LuaHost>>,
    ) -> Result<(), LuaRuntimeError> {
        let src = fs::read_to_string(path)?;
        run_lua_script(&src, host)
    }
}

/// Host bridge implemented by `aitiy-app` so Lua scripts can drive native Aitiy capabilities.
pub trait LuaHost {
    fn notify(&mut self, msg: &str);
    fn show_qrcode(&mut self, text: &str);
    fn clipboard_get_text(&mut self) -> Option<String>;
    fn clipboard_set_text(&mut self, text: &str);
    fn shell_open(&mut self, target: &str);
    fn window_minimize(&mut self);
    fn window_toggle_maximized(&mut self);
    fn window_toggle_topmost(&mut self);
    fn window_close(&mut self);
    fn app_toggle_paused(&mut self);
}

/// Executes a Lua script in a sandboxed VM with memory/time limits and the `aitiy.*` API bound.
pub fn run_lua_script(script: &str, host: Rc<RefCell<dyn LuaHost>>) -> Result<(), LuaRuntimeError> {
    let lua = Lua::new();
    let _ = lua.set_memory_limit(16 * 1024 * 1024);

    let deadline = Instant::now() + Duration::from_secs(5);
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(10_000),
        move |_lua, _debug| {
            if Instant::now() >= deadline {
                Err(mlua::Error::RuntimeError(
                    "脚本执行超时（已限制在 5 秒内）".into(),
                ))
            } else {
                Ok(VmState::Continue)
            }
        },
    );

    let globals = lua.globals();
    // Remove dangerous stdlib globals so user scripts cannot terminate the host or bypass aitiy.shell
    for dangerous in ["os", "io", "package", "debug", "dofile", "loadfile"] {
        let _ = globals.set(dangerous, mlua::Value::Nil);
    }

    let aitiy = lua.create_table()?;

    // aitiy.sleep(ms) — capped to remaining script budget so UI never freezes indefinitely
    let sleep_budget_ms = Rc::new(RefCell::new(3000u64));
    {
        let budget = Rc::clone(&sleep_budget_ms);
        aitiy.set(
            "sleep",
            lua.create_function(move |_, ms: u64| {
                let mut rem = budget.borrow_mut();
                let wait = ms.min(*rem);
                *rem = rem.saturating_sub(wait);
                drop(rem);
                if wait > 0 {
                    std::thread::sleep(Duration::from_millis(wait));
                }
                Ok(())
            })?,
        )?;
    }

    // aitiy.text.*
    let text_tbl = lua.create_table()?;
    text_tbl.set(
        "encode_base64",
        lua.create_function(|_, s: LuaString| Ok(encode_base64(&s.to_string_lossy())))?,
    )?;
    text_tbl.set(
        "encode_url",
        lua.create_function(|_, s: LuaString| Ok(encode_url(&s.to_string_lossy())))?,
    )?;
    aitiy.set("text", text_tbl)?;

    // aitiy.ui.*
    let ui_tbl = lua.create_table()?;
    {
        let h = Rc::clone(&host);
        ui_tbl.set(
            "notify",
            lua.create_function(move |_, msg: LuaString| {
                h.borrow_mut().notify(&msg.to_string_lossy());
                Ok(())
            })?,
        )?;
    }
    {
        let h = Rc::clone(&host);
        ui_tbl.set(
            "show_qrcode",
            lua.create_function(move |_, text: LuaString| {
                h.borrow_mut().show_qrcode(&text.to_string_lossy());
                Ok(())
            })?,
        )?;
    }
    aitiy.set("ui", ui_tbl)?;

    // aitiy.clipboard.*
    let clip_tbl = lua.create_table()?;
    {
        let h = Rc::clone(&host);
        clip_tbl.set(
            "get_text",
            lua.create_function(move |_, ()| Ok(h.borrow_mut().clipboard_get_text()))?,
        )?;
    }
    {
        let h = Rc::clone(&host);
        clip_tbl.set(
            "set_text",
            lua.create_function(move |_, text: LuaString| {
                h.borrow_mut().clipboard_set_text(&text.to_string_lossy());
                Ok(())
            })?,
        )?;
    }
    aitiy.set("clipboard", clip_tbl)?;

    // aitiy.shell.*
    let shell_tbl = lua.create_table()?;
    {
        let h = Rc::clone(&host);
        shell_tbl.set(
            "open",
            lua.create_function(move |_, target: LuaString| {
                h.borrow_mut().shell_open(&target.to_string_lossy());
                Ok(())
            })?,
        )?;
    }
    aitiy.set("shell", shell_tbl)?;

    // aitiy.window.*
    let win_tbl = lua.create_table()?;
    {
        let h = Rc::clone(&host);
        win_tbl.set(
            "minimize",
            lua.create_function(move |_, ()| {
                h.borrow_mut().window_minimize();
                Ok(())
            })?,
        )?;
    }
    {
        let h = Rc::clone(&host);
        win_tbl.set(
            "toggle_maximized",
            lua.create_function(move |_, ()| {
                h.borrow_mut().window_toggle_maximized();
                Ok(())
            })?,
        )?;
    }
    {
        let h = Rc::clone(&host);
        win_tbl.set(
            "toggle_topmost",
            lua.create_function(move |_, ()| {
                h.borrow_mut().window_toggle_topmost();
                Ok(())
            })?,
        )?;
    }
    {
        let h = Rc::clone(&host);
        win_tbl.set(
            "close",
            lua.create_function(move |_, ()| {
                h.borrow_mut().window_close();
                Ok(())
            })?,
        )?;
    }
    aitiy.set("window", win_tbl)?;

    // aitiy.app.*
    let app_tbl = lua.create_table()?;
    {
        let h = Rc::clone(&host);
        app_tbl.set(
            "toggle_paused",
            lua.create_function(move |_, ()| {
                h.borrow_mut().app_toggle_paused();
                Ok(())
            })?,
        )?;
    }
    aitiy.set("app", app_tbl)?;

    globals.set("aitiy", aitiy)?;

    info!("Executing Lua script");
    lua.load(script).exec()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockHost {
        notified: Vec<String>,
        qr_shown: Vec<String>,
    }

    impl LuaHost for MockHost {
        fn notify(&mut self, msg: &str) {
            self.notified.push(msg.to_string());
        }
        fn show_qrcode(&mut self, text: &str) {
            self.qr_shown.push(text.to_string());
        }
        fn clipboard_get_text(&mut self) -> Option<String> {
            Some("hello".into())
        }
        fn clipboard_set_text(&mut self, _text: &str) {}
        fn shell_open(&mut self, _target: &str) {}
        fn window_minimize(&mut self) {}
        fn window_toggle_maximized(&mut self) {}
        fn window_toggle_topmost(&mut self) {}
        fn window_close(&mut self) {}
        fn app_toggle_paused(&mut self) {}
    }

    #[test]
    fn lua_script_calls_aitiy_api() {
        let host = Rc::new(RefCell::new(MockHost {
            notified: Vec::new(),
            qr_shown: Vec::new(),
        }));
        let script = r#"
            local b64 = aitiy.text.encode_base64("Aitiy")
            aitiy.ui.notify("Encoded: " .. b64)
            aitiy.ui.show_qrcode("https://aitiy.com")
        "#;
        run_lua_script(script, host.clone()).unwrap();
        let h = host.borrow();
        assert_eq!(h.notified, vec!["Encoded: QWl0aXk="]);
        assert_eq!(h.qr_shown, vec!["https://aitiy.com"]);
    }

    #[test]
    fn lua_sandbox_blocks_os_and_handles_chinese_utf8_truncation() {
        let host = Rc::new(RefCell::new(MockHost {
            notified: Vec::new(),
            qr_shown: Vec::new(),
        }));
        // os / io must be nil in sandboxed VM
        let script = r#"
            assert(os == nil, "os must be disabled")
            assert(io == nil, "io must be disabled")
            local target = "这是一段很长的中文测试剪贴板内容用来验证不会因为字节截断报错"
            local cut = (utf8 and utf8.offset and utf8.offset(target, 21)) or (#target + 1)
            aitiy.ui.notify(string.sub(target, 1, cut - 1))
            -- Even raw mid-UTF-8 byte slicing must not fail host conversion
            aitiy.ui.notify(string.sub(target, 1, 20))
        "#;
        run_lua_script(script, host.clone()).unwrap();
        let h = host.borrow();
        assert_eq!(h.notified.len(), 2);
        assert_eq!(h.notified[0].chars().count(), 20);
    }
}
