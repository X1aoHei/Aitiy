use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{info, warn};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("config IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("config JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GestureTriggerButton {
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionId {
    BrowserBack,
    BrowserForward,
    CloseTab,
    ReopenTab,
    PrevTab,
    NextTab,
    MinimizeWindow,
    ToggleMaximizeWindow,
    CloseWindow,
    ToggleTopmost,
    ScrollTop,
    ScrollBottom,
    Copy,
    Paste,
    OpenSettings,
    TogglePaused,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GestureBinding {
    /// Sequence of directions: U (Up), D (Down), L (Left), R (Right)
    pub sequence: String,
    pub label: String,
    pub action: ActionId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GestureConfig {
    pub enabled: bool,
    pub trigger_button: GestureTriggerButton,
    pub activation_distance_px: f32,
    pub segment_distance_px: f32,
    pub trail_color_hex: u32,
    pub trail_width: f32,
    pub show_hud: bool,
    pub bindings: Vec<GestureBinding>,
}

impl Default for GestureConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            trigger_button: GestureTriggerButton::Right,
            activation_distance_px: 14.0,
            segment_distance_px: 36.0,
            trail_color_hex: 0x38BDF8,
            trail_width: 3.5,
            show_hud: true,
            bindings: vec![
                GestureBinding {
                    sequence: "L".into(),
                    label: "后退".into(),
                    action: ActionId::BrowserBack,
                },
                GestureBinding {
                    sequence: "R".into(),
                    label: "前进".into(),
                    action: ActionId::BrowserForward,
                },
                GestureBinding {
                    sequence: "U".into(),
                    label: "回到顶部".into(),
                    action: ActionId::ScrollTop,
                },
                GestureBinding {
                    sequence: "D".into(),
                    label: "滚到底部".into(),
                    action: ActionId::ScrollBottom,
                },
                GestureBinding {
                    sequence: "DR".into(),
                    label: "关闭标签页".into(),
                    action: ActionId::CloseTab,
                },
                GestureBinding {
                    sequence: "DL".into(),
                    label: "恢复关闭标签".into(),
                    action: ActionId::ReopenTab,
                },
                GestureBinding {
                    sequence: "UL".into(),
                    label: "上一个标签页".into(),
                    action: ActionId::PrevTab,
                },
                GestureBinding {
                    sequence: "UR".into(),
                    label: "下一个标签页".into(),
                    action: ActionId::NextTab,
                },
                GestureBinding {
                    sequence: "UD".into(),
                    label: "最大化 / 还原".into(),
                    action: ActionId::ToggleMaximizeWindow,
                },
                GestureBinding {
                    sequence: "DU".into(),
                    label: "最小化窗口".into(),
                    action: ActionId::MinimizeWindow,
                },
                GestureBinding {
                    sequence: "LR".into(),
                    label: "切换窗口置顶".into(),
                    action: ActionId::ToggleTopmost,
                },
                GestureBinding {
                    sequence: "RL".into(),
                    label: "关闭当前窗口".into(),
                    action: ActionId::CloseWindow,
                },
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RackConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 0 = 银灰 (Silver), 1 = 奶白 (Cream), 2 = 木棉 (Kapok), 3 = 深沉 (Dark)
    #[serde(default)]
    pub theme: u8,
    /// 0 = 小 (Small), 1 = 中 (Medium), 2 = 大 (Large)
    #[serde(default = "default_rack_size")]
    pub size: u8,
    /// 0 = 边缘悬停 (Hover), 1 = 常驻显示 (Always), 2 = 快捷键呼出 (Hotkey)
    #[serde(default)]
    pub display_mode: u8,
    #[serde(default = "default_true")]
    pub auto_capture: bool,
    #[serde(default)]
    pub hide_envelope: bool,
    #[serde(default)]
    pub hide_basket: bool,
}

fn default_rack_size() -> u8 {
    1 // Medium
}

impl Default for RackConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            theme: 0,
            size: 1,
            display_mode: 0,
            auto_capture: true,
            hide_envelope: false,
            hide_basket: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorConfig {
    /// Whether the desktop floating hardware monitor widget is visible.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// `true` = Compact single-row glass pill bar; `false` = Rich vertical dashboard card.
    #[serde(default = "default_true")]
    pub compact_mode: bool,
    /// Allow mouse clicks to pass through the floating monitor window.
    #[serde(default)]
    pub click_through: bool,
    /// Hide the monitor automatically from screenshots (`WDA_EXCLUDEFROMCAPTURE`).
    #[serde(default = "default_true")]
    pub exclude_from_capture: bool,
    /// Background opacity in `0.55..=0.98`.
    #[serde(default = "default_monitor_opacity")]
    pub opacity: f32,
    /// Saved floating widget screen X position (`None` = auto top-right of primary work area).
    #[serde(default)]
    pub pos_x: Option<i32>,
    /// Saved floating widget screen Y position (`None` = auto bottom-right / top-right).
    #[serde(default)]
    pub pos_y: Option<i32>,
}

fn default_monitor_opacity() -> f32 {
    0.88
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            compact_mode: true,
            click_through: false,
            exclude_from_capture: true,
            opacity: default_monitor_opacity(),
            pos_x: None,
            pos_y: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub dark_mode: bool,
    pub paused: bool,
    pub show_tray_icon: bool,
    pub key_echo_enabled: bool,
    #[serde(default = "default_true")]
    pub find_mouse_enabled: bool,
    /// Virtual-Key code used to start/pause auto-scrolling during Long Screenshot (default: Space = 0x20).
    #[serde(default = "default_long_scroll_vk")]
    pub long_scroll_toggle_vk: u32,
    #[serde(default)]
    pub rack: RackConfig,
    #[serde(default)]
    pub monitor: MonitorConfig,
    pub excluded_processes: Vec<String>,
    pub gesture: GestureConfig,
}

fn default_true() -> bool {
    true
}

fn default_long_scroll_vk() -> u32 {
    0x20 // VK_SPACE
}

/// Normalizes left/right modifier VK codes (`LShift`/`RShift` -> `VK_SHIFT`, etc.) for clean binding.
pub fn normalize_toggle_vk(vk: u32) -> u32 {
    match vk {
        0xA0 | 0xA1 => 0x10, // VK_LSHIFT / VK_RSHIFT -> VK_SHIFT
        0xA2 | 0xA3 => 0x11, // VK_LCONTROL / VK_RCONTROL -> VK_CONTROL
        0xA4 | 0xA5 => 0x12, // VK_LMENU / VK_RMENU -> VK_MENU (Alt)
        other => other,
    }
}

/// Human-readable short label for any Virtual-Key code used as the Long Screenshot toggle key.
pub fn format_vk_short_name(vk: u32) -> String {
    match normalize_toggle_vk(vk) {
        0x20 => "Space".into(),
        0x10 => "Shift".into(),
        0x11 => "Ctrl".into(),
        0x12 => "Alt".into(),
        0x09 => "Tab".into(),
        0x0D => "Enter".into(),
        0x14 => "CapsLock".into(),
        0xC0 => "`".into(),
        c @ 0x30..=0x39 => ((c as u8) as char).to_string(),
        c @ 0x41..=0x5A => ((c as u8) as char).to_string(),
        c @ 0x70..=0x7B => format!("F{}", c - 0x70 + 1),
        other => format!("VK_{other:02X}"),
    }
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            dark_mode: true,
            paused: false,
            show_tray_icon: true,
            key_echo_enabled: true,
            find_mouse_enabled: true,
            long_scroll_toggle_vk: default_long_scroll_vk(),
            rack: RackConfig::default(),
            monitor: MonitorConfig::default(),
            excluded_processes: vec![
                "cs2.exe".into(),
                "VALORANT-Win64-Shipping.exe".into(),
                "League of Legends.exe".into(),
            ],
            gesture: GestureConfig::default(),
        }
    }
}

impl AppConfig {
    pub fn default_path() -> PathBuf {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            PathBuf::from(appdata).join("Aitiy-RS").join("config.json")
        } else {
            PathBuf::from("config.json")
        }
    }

    pub fn load_or_default(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(cfg) => {
                    info!(path = %path.display(), "Loaded Aitiy-RS config");
                    cfg
                }
                Err(e) => {
                    warn!(path = %path.display(), error = %e, "Invalid config JSON, using defaults");
                    Self::default()
                }
            },
            Err(_) => {
                let cfg = Self::default();
                let _ = cfg.save(path);
                cfg
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(path, json)?;
        Ok(())
    }

    pub fn is_process_excluded(&self, process_name: &str) -> bool {
        self.excluded_processes
            .iter()
            .any(|p| p.eq_ignore_ascii_case(process_name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrip() {
        let cfg = AppConfig::default();
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.gesture.bindings.len(), cfg.gesture.bindings.len());
        assert_eq!(parsed.long_scroll_toggle_vk, 0x20);
        assert_eq!(format_vk_short_name(0xA0), "Shift");
        assert_eq!(format_vk_short_name(0x20), "Space");
        assert!(parsed.is_process_excluded("CS2.EXE"));
        assert!(!parsed.is_process_excluded("notepad.exe"));
    }
}
