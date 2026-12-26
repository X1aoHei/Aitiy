use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use aitiy_selection::{encode_base64, encode_url};
use mlua::Lua;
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
aitiy.ui.notify("已运行 hello_qrcode.lua: " .. string.sub(target, 1, 20))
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

/// Executes a Lua script with the full `aitiy.*` standard API bound.
pub fn run_lua_script(script: &str, host: Rc<RefCell<dyn LuaHost>>) -> Result<(), LuaRuntimeError> {
    let lua = Lua::new();
    let globals = lua.globals();
    let aitiy = lua.create_table()?;

    // aitiy.sleep(ms)
    aitiy.set(
        "sleep",
        lua.create_function(|_, ms: u64| {
            std::thread::sleep(Duration::from_millis(ms.min(5000)));
            Ok(())
        })?,
    )?;

    // aitiy.text.*
    let text_tbl = lua.create_table()?;
    text_tbl.set(
        "encode_base64",
        lua.create_function(|_, s: String| Ok(encode_base64(&s)))?,
    )?;
    text_tbl.set(
        "encode_url",
        lua.create_function(|_, s: String| Ok(encode_url(&s)))?,
    )?;
    aitiy.set("text", text_tbl)?;

    // aitiy.ui.*
    let ui_tbl = lua.create_table()?;
    {
        let h = Rc::clone(&host);
        ui_tbl.set(
            "notify",
            lua.create_function(move |_, msg: String| {
                h.borrow_mut().notify(&msg);
                Ok(())
            })?,
        )?;
    }
    {
        let h = Rc::clone(&host);
        ui_tbl.set(
            "show_qrcode",
            lua.create_function(move |_, text: String| {
                h.borrow_mut().show_qrcode(&text);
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
            lua.create_function(move |_, text: String| {
                h.borrow_mut().clipboard_set_text(&text);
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
            lua.create_function(move |_, target: String| {
                h.borrow_mut().shell_open(&target);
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
}
