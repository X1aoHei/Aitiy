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
    RefreshPage,
    NewTab,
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
    Undo,
    Redo,
    Screenshot,
    ToggleRack,
    ToggleMonitor,
    ToggleRuler,
    OpenHistory,
    ShowDesktop,
    VolumeMute,
    OpenSettings,
    TogglePaused,
    /// User-recorded arbitrary keyboard shortcut sequence (Windows Virtual-Key codes).
    CustomHotkey { vks: Vec<u16> },
    /// Launch an executable, folder path, or URL via Windows ShellExecute.
    LaunchCommand { command: String },
}

/// Convert a direction sequence like `"DRU"` into display arrows `"↓→↑"`.
pub fn format_gesture_arrows(sequence: &str) -> String {
    sequence
        .chars()
        .map(|c| match c {
            'U' | 'u' => '↑',
            'D' | 'd' => '↓',
            'L' | 'l' => '←',
            'R' | 'r' => '→',
            other => other,
        })
        .collect()
}

/// Human-readable short label for any Windows Virtual-Key code in a hotkey combo.
pub fn format_hotkey_vk(vk: u16) -> String {
    match normalize_toggle_vk(vk as u32) {
        0x11 => "Ctrl".into(),
        0x10 => "Shift".into(),
        0x12 => "Alt".into(),
        0x5B | 0x5C => "Win".into(),
        0x08 => "Backspace".into(),
        0x09 => "Tab".into(),
        0x0D => "Enter".into(),
        0x1B => "Esc".into(),
        0x20 => "Space".into(),
        0x21 => "PgUp".into(),
        0x22 => "PgDn".into(),
        0x23 => "End".into(),
        0x24 => "Home".into(),
        0x25 => "←".into(),
        0x26 => "↑".into(),
        0x27 => "→".into(),
        0x28 => "↓".into(),
        0x2D => "Ins".into(),
        0x2E => "Del".into(),
        0xAD => "Mute".into(),
        0xAE => "Vol-".into(),
        0xAF => "Vol+".into(),
        0xB0 => "NextTrack".into(),
        0xB1 => "PrevTrack".into(),
        0xB3 => "PlayPause".into(),
        0xBA => ";".into(),
        0xBB => "=".into(),
        0xBC => ",".into(),
        0xBD => "-".into(),
        0xBE => ".".into(),
        0xBF => "/".into(),
        0xC0 => "`".into(),
        0xDB => "[".into(),
        0xDC => "\\".into(),
        0xDD => "]".into(),
        0xDE => "'".into(),
        c @ 0x30..=0x39 => ((c as u8) as char).to_string(),
        c @ 0x41..=0x5A => ((c as u8) as char).to_string(),
        c @ 0x70..=0x7B => format!("F{}", c - 0x70 + 1),
        other => format!("VK_{other:02X}"),
    }
}

/// Format a list of Windows Virtual-Key codes as `"Ctrl+Shift+I"`.
pub fn format_hotkey_combo(vks: &[u16]) -> String {
    if vks.is_empty() {
        return "未设置".into();
    }
    vks.iter()
        .map(|&vk| format_hotkey_vk(vk))
        .collect::<Vec<_>>()
        .join("+")
}

/// Default short Chinese display label for an `ActionId`.
pub fn action_default_label(action: &ActionId) -> String {
    match action {
        ActionId::BrowserBack => "后退".into(),
        ActionId::BrowserForward => "前进".into(),
        ActionId::RefreshPage => "刷新页面".into(),
        ActionId::NewTab => "新建标签页".into(),
        ActionId::CloseTab => "关闭标签页".into(),
        ActionId::ReopenTab => "恢复关闭标签".into(),
        ActionId::PrevTab => "上一个标签页".into(),
        ActionId::NextTab => "下一个标签页".into(),
        ActionId::MinimizeWindow => "最小化窗口".into(),
        ActionId::ToggleMaximizeWindow => "最大化 / 还原".into(),
        ActionId::CloseWindow => "关闭当前窗口".into(),
        ActionId::ToggleTopmost => "切换窗口置顶".into(),
        ActionId::ScrollTop => "回到顶部".into(),
        ActionId::ScrollBottom => "滚到底部".into(),
        ActionId::Copy => "复制".into(),
        ActionId::Paste => "粘贴".into(),
        ActionId::Undo => "撤销".into(),
        ActionId::Redo => "重做".into(),
        ActionId::Screenshot => "屏幕截图".into(),
        ActionId::ToggleRack => "呼出悬浮晾衣架".into(),
        ActionId::ToggleMonitor => "开关硬件监控".into(),
        ActionId::ToggleRuler => "开关屏幕标尺".into(),
        ActionId::OpenHistory => "打开历史记录".into(),
        ActionId::ShowDesktop => "显示桌面".into(),
        ActionId::VolumeMute => "静音切换".into(),
        ActionId::OpenSettings => "打开控制中心".into(),
        ActionId::TogglePaused => "暂停 / 恢复服务".into(),
        ActionId::CustomHotkey { vks } => format!("热键 {}", format_hotkey_combo(vks)),
        ActionId::LaunchCommand { command } => {
            let trimmed = command.trim();
            if trimmed.is_empty() {
                "启动程序".into()
            } else {
                let short = trimmed
                    .rsplit(['/', '\\'])
                    .find(|s| !s.is_empty())
                    .unwrap_or(trimmed);
                format!("打开 {short}")
            }
        }
    }
}

/// Concise subtitle describing what an `ActionId` performs.
pub fn action_description(action: &ActionId) -> String {
    match action {
        ActionId::BrowserBack => "浏览器 / 资源管理器后退".into(),
        ActionId::BrowserForward => "浏览器 / 资源管理器前进".into(),
        ActionId::RefreshPage => "刷新当前页面 (F5)".into(),
        ActionId::NewTab => "打开新的标签页 (Ctrl+T)".into(),
        ActionId::CloseTab => "关闭当前标签页 (Ctrl+W)".into(),
        ActionId::ReopenTab => "恢复刚关闭的标签页 (Ctrl+Shift+T)".into(),
        ActionId::PrevTab => "切换到上一个标签页 (Ctrl+Shift+Tab)".into(),
        ActionId::NextTab => "切换到下一个标签页 (Ctrl+Tab)".into(),
        ActionId::ToggleMaximizeWindow => "最大化或还原前台窗口".into(),
        ActionId::MinimizeWindow => "最小化当前前台窗口".into(),
        ActionId::ToggleTopmost => "切换当前窗口置顶状态".into(),
        ActionId::CloseWindow => "向当前前台窗口发送关闭".into(),
        ActionId::ScrollTop => "快速滚动到页面顶部 (Home)".into(),
        ActionId::ScrollBottom => "快速滚动到页面底部 (End)".into(),
        ActionId::Copy => "复制选中内容 (Ctrl+C)".into(),
        ActionId::Paste => "粘贴剪贴板内容 (Ctrl+V)".into(),
        ActionId::Undo => "撤销上一步操作 (Ctrl+Z)".into(),
        ActionId::Redo => "重做操作 (Ctrl+Y)".into(),
        ActionId::Screenshot => "启动 Aitiy 屏幕截图 & 长图".into(),
        ActionId::ToggleRack => "展开或收起悬浮晾衣架".into(),
        ActionId::ToggleMonitor => "显示或隐藏硬件实时监控".into(),
        ActionId::ToggleRuler => "显示或关闭高精度屏幕标尺".into(),
        ActionId::OpenHistory => "打开截图与剪贴板历史画廊".into(),
        ActionId::ShowDesktop => "快速显示桌面 (Win+D)".into(),
        ActionId::VolumeMute => "切换系统扬声器静音".into(),
        ActionId::OpenSettings => "打开 Aitiy 控制中心".into(),
        ActionId::TogglePaused => "暂停或恢复全局服务".into(),
        ActionId::CustomHotkey { vks } => format!("自定义热键 · {}", format_hotkey_combo(vks)),
        ActionId::LaunchCommand { command } => {
            let c = command.trim();
            if c.is_empty() {
                "启动自定义程序或网址".into()
            } else {
                format!("启动 · {c}")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GestureBinding {
    /// Sequence of directions: U (Up), D (Down), L (Left), R (Right)
    pub sequence: String,
    pub label: String,
    pub action: ActionId,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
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
    /// Show CPU utilization percentage in floating monitor & titlebar pill.
    #[serde(default = "default_true")]
    pub show_cpu_usage: bool,
    /// Show physical RAM usage in floating monitor & titlebar pill.
    #[serde(default = "default_true")]
    pub show_ram: bool,
    /// Show dedicated GPU VRAM usage in floating monitor.
    #[serde(default = "default_true")]
    pub show_vram: bool,
    /// Show live network download/upload speeds in floating monitor.
    #[serde(default = "default_true")]
    pub show_net: bool,
    /// Show CPU temperature in floating monitor.
    #[serde(default = "default_true")]
    pub show_cpu_temp: bool,
    /// Show GPU temperature in floating monitor & titlebar pill.
    #[serde(default = "default_true")]
    pub show_gpu_temp: bool,
}

impl MonitorConfig {
    /// Returns the number of currently enabled display metrics (`0..=6`).
    pub fn visible_metric_count(&self) -> usize {
        [
            self.show_cpu_usage,
            self.show_ram,
            self.show_vram,
            self.show_net,
            self.show_cpu_temp,
            self.show_gpu_temp,
        ]
        .into_iter()
        .filter(|&v| v)
        .count()
    }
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
            show_cpu_usage: true,
            show_ram: true,
            show_vram: true,
            show_net: true,
            show_cpu_temp: true,
            show_gpu_temp: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyEchoPosition {
    #[default]
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl KeyEchoPosition {
    pub const ALL: [KeyEchoPosition; 3] = [
        KeyEchoPosition::BottomLeft,
        KeyEchoPosition::BottomCenter,
        KeyEchoPosition::BottomRight,
    ];

    pub fn label(self) -> &'static str {
        match self {
            KeyEchoPosition::BottomLeft => "左下角",
            KeyEchoPosition::BottomCenter => "底部居中",
            KeyEchoPosition::BottomRight => "右下角",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OcrEngineMode {
    /// Automatically uses local PaddleOCR PP-OCRv5 when downloaded, otherwise enhanced WinRT OCR.
    #[default]
    Auto,
    /// Native Windows.Media.Ocr with bicubic upscaling, dark-mode inversion, and CJK layout cleanup.
    WinRt,
    /// Local offline PaddleOCR PP-OCRv5 ONNX engine (falls back to WinRT if models are missing).
    PaddleOnnx,
}

impl OcrEngineMode {
    pub const ALL: [OcrEngineMode; 3] = [
        OcrEngineMode::Auto,
        OcrEngineMode::WinRt,
        OcrEngineMode::PaddleOnnx,
    ];

    pub fn label(self) -> &'static str {
        match self {
            OcrEngineMode::Auto => "自动优选",
            OcrEngineMode::WinRt => "原生增强",
            OcrEngineMode::PaddleOnnx => "PP-OCRv4",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulerOrientation {
    #[default]
    Horizontal,
    Vertical,
}

impl RulerOrientation {
    pub fn label(self) -> &'static str {
        match self {
            RulerOrientation::Horizontal => "横向标尺",
            RulerOrientation::Vertical => "竖向标尺",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            RulerOrientation::Horizontal => RulerOrientation::Vertical,
            RulerOrientation::Vertical => RulerOrientation::Horizontal,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulerZeroOrigin {
    /// 0 at left edge (horizontal) or top edge (vertical)
    #[default]
    Start,
    /// 0 at exact center (-N ... 0 ... +N)
    Center,
    /// 0 at right edge (horizontal) or bottom edge (vertical)
    End,
    /// Custom zero-tick offset in physical pixels from start edge
    Custom(i32),
}

impl RulerZeroOrigin {
    pub fn resolved_px(self, total_px: i32) -> i32 {
        let max_px = total_px.max(1);
        match self {
            RulerZeroOrigin::Start => 0,
            RulerZeroOrigin::Center => max_px / 2,
            RulerZeroOrigin::End => max_px,
            RulerZeroOrigin::Custom(px) => px.clamp(0, max_px),
        }
    }

    pub fn short_label(self, orientation: RulerOrientation) -> &'static str {
        match (self, orientation) {
            (RulerZeroOrigin::Start, RulerOrientation::Horizontal) => "左端",
            (RulerZeroOrigin::Start, RulerOrientation::Vertical) => "顶端",
            (RulerZeroOrigin::Center, _) => "居中",
            (RulerZeroOrigin::End, RulerOrientation::Horizontal) => "右端",
            (RulerZeroOrigin::End, RulerOrientation::Vertical) => "底端",
            (RulerZeroOrigin::Custom(_), _) => "自定义",
        }
    }

    pub fn cycle_preset(self) -> Self {
        match self {
            RulerZeroOrigin::Start => RulerZeroOrigin::Center,
            RulerZeroOrigin::Center => RulerZeroOrigin::End,
            RulerZeroOrigin::End | RulerZeroOrigin::Custom(_) => RulerZeroOrigin::Start,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulerUnit {
    /// Physical centimeters (1 cm = 10 mm, calibrated via monitor raw DPI).
    #[default]
    Cm,
    /// 1:1 physical screen pixels.
    Px,
}

impl RulerUnit {
    pub fn toggle(self) -> Self {
        match self {
            RulerUnit::Cm => RulerUnit::Px,
            RulerUnit::Px => RulerUnit::Cm,
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            RulerUnit::Cm => "cm",
            RulerUnit::Px => "px",
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            RulerUnit::Cm => "厘米 (cm)",
            RulerUnit::Px => "像素 (px)",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RulerConfig {
    /// Disabled by default so zero window/GPU memory is allocated until explicitly opened.
    pub enabled: bool,
    pub orientation: RulerOrientation,
    pub zero_origin: RulerZeroOrigin,
    /// Measurement unit shown on the ruler (default: centimeters).
    pub unit: RulerUnit,
    /// Fine-tune multiplier for physical cm conversion (default 1.0, clamped 0.50..=2.00).
    pub cm_scale_factor: f32,
    /// Whether to leave a blank tick-free margin before the 0-tick (like a physical ruler).
    pub zero_lead_padding: bool,
    /// Ruler length in physical pixels (default 720, clamped 260..=3840).
    pub length_px: u32,
    /// Translucent glass opacity in 0.55..=0.98.
    pub opacity: f32,
    pub pos_x: Option<i32>,
    pub pos_y: Option<i32>,
}

impl Default for RulerConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            orientation: RulerOrientation::Horizontal,
            zero_origin: RulerZeroOrigin::Start,
            unit: RulerUnit::Cm,
            cm_scale_factor: 1.0,
            zero_lead_padding: false,
            length_px: 720,
            opacity: 0.90,
            pos_x: None,
            pos_y: None,
        }
    }
}

/// Fill delivery mode for Double-Copy Quick Fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuickFillMode {
    /// Default: background UIA ValuePattern write without stealing foreground focus.
    #[default]
    Silent,
    /// Activate target window, focus its input box, and send Ctrl+V.
    ForegroundPaste,
}

impl QuickFillMode {
    pub fn display_label(self) -> &'static str {
        match self {
            QuickFillMode::Silent => "后台静默",
            QuickFillMode::ForegroundPaste => "切前台粘贴",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            QuickFillMode::Silent => QuickFillMode::ForegroundPaste,
            QuickFillMode::ForegroundPaste => QuickFillMode::Silent,
        }
    }
}

/// Configuration for Double-Copy Quick Fill (2x Ctrl+C -> pick target app -> auto-fill).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct QuickFillConfig {
    /// Master switch for Double-Copy Quick Fill.
    pub enabled: bool,
    /// Maximum interval in milliseconds between two Ctrl+C presses to trigger the picker.
    pub double_copy_window_ms: u64,
    /// Default fill strategy shown in the picker.
    pub default_mode: QuickFillMode,
    /// When silent UIA write is unsupported by the target app, automatically fall back to foreground paste.
    pub fallback_to_paste: bool,
}

impl Default for QuickFillConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            double_copy_window_ms: 450,
            default_mode: QuickFillMode::Silent,
            fallback_to_paste: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub dark_mode: bool,
    pub paused: bool,
    pub show_tray_icon: bool,
    pub key_echo_enabled: bool,
    #[serde(default)]
    pub key_echo_position: KeyEchoPosition,
    #[serde(default)]
    pub ocr_engine: OcrEngineMode,
    #[serde(default = "default_true")]
    pub find_mouse_enabled: bool,
    /// Virtual-Key code used to start/pause auto-scrolling during Long Screenshot (default: Space = 0x20).
    #[serde(default = "default_long_scroll_vk")]
    pub long_scroll_toggle_vk: u32,
    #[serde(default)]
    pub rack: RackConfig,
    #[serde(default)]
    pub monitor: MonitorConfig,
    #[serde(default)]
    pub ruler: RulerConfig,
    #[serde(default)]
    pub quick_fill: QuickFillConfig,
    /// Optional custom root directory for `history`, `clipboard`, and `rack` data.
    /// When `None` or blank, defaults to `%APPDATA%\Aitiy-RS`.
    #[serde(default)]
    pub data_dir: Option<String>,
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
            key_echo_position: KeyEchoPosition::default(),
            ocr_engine: OcrEngineMode::default(),
            find_mouse_enabled: true,
            long_scroll_toggle_vk: default_long_scroll_vk(),
            rack: RackConfig::default(),
            monitor: MonitorConfig::default(),
            ruler: RulerConfig::default(),
            quick_fill: QuickFillConfig::default(),
            data_dir: None,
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
    pub fn default_data_dir() -> PathBuf {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            PathBuf::from(appdata).join("Aitiy-RS")
        } else {
            PathBuf::from("Aitiy-RS")
        }
    }

    pub fn default_path() -> PathBuf {
        Self::default_data_dir().join("config.json")
    }

    /// Returns the active root data directory (`data_dir` if configured, otherwise `%APPDATA%\Aitiy-RS`).
    pub fn resolved_data_dir(&self) -> PathBuf {
        self.data_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(Self::default_data_dir)
    }

    pub fn history_dir(&self) -> PathBuf {
        self.resolved_data_dir().join("history")
    }

    pub fn clipboard_dir(&self) -> PathBuf {
        self.resolved_data_dir().join("clipboard")
    }

    pub fn rack_dir(&self) -> PathBuf {
        self.resolved_data_dir().join("rack")
    }

    pub fn load_or_default(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(mut cfg) => {
                    for b in &mut cfg.gesture.bindings {
                        b.sequence = b.sequence.trim().to_ascii_uppercase();
                    }
                    info!(path = %path.display(), "Loaded Aitiy-RS config");
                    cfg
                }
                Err(e) => {
                    warn!(path = %path.display(), error = %e, "Invalid config JSON, backing up and using defaults");
                    let bak = path.with_extension("json.bak");
                    let _ = fs::copy(path, bak);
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
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, &json)?;
        if fs::rename(&tmp, path).is_err() {
            let _ = fs::remove_file(&tmp);
            fs::write(path, json)?;
        }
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
        assert_eq!(parsed.key_echo_position, KeyEchoPosition::BottomLeft);
        assert_eq!(parsed.long_scroll_toggle_vk, 0x20);
        assert_eq!(format_vk_short_name(0xA0), "Shift");
        assert_eq!(format_vk_short_name(0x20), "Space");
        assert!(parsed.is_process_excluded("CS2.EXE"));
        assert!(!parsed.is_process_excluded("notepad.exe"));

        for pos in KeyEchoPosition::ALL {
            let mut c = AppConfig::default();
            c.key_echo_position = pos;
            let raw = serde_json::to_string(&c).unwrap();
            let back: AppConfig = serde_json::from_str(&raw).unwrap();
            assert_eq!(back.key_echo_position, pos);
        }

        // Legacy config JSON missing `key_echo_position` / `ocr_engine` / `ruler` falls back cleanly.
        let legacy: AppConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.key_echo_position, KeyEchoPosition::BottomLeft);
        assert_eq!(legacy.ocr_engine, OcrEngineMode::Auto);
        assert!(legacy.quick_fill.enabled);
        assert_eq!(legacy.quick_fill.double_copy_window_ms, 450);
        assert_eq!(legacy.quick_fill.default_mode, QuickFillMode::Silent);
        assert!(legacy.quick_fill.fallback_to_paste);
        assert_eq!(QuickFillMode::Silent.toggle(), QuickFillMode::ForegroundPaste);
        assert_eq!(QuickFillMode::ForegroundPaste.toggle(), QuickFillMode::Silent);
        assert!(!legacy.ruler.enabled);
        assert_eq!(legacy.ruler.orientation, RulerOrientation::Horizontal);
        assert_eq!(legacy.ruler.zero_origin, RulerZeroOrigin::Start);
        assert_eq!(legacy.ruler.unit, RulerUnit::Cm);
        assert!((legacy.ruler.cm_scale_factor - 1.0).abs() < 1e-6);
        assert!(!legacy.ruler.zero_lead_padding);
        assert_eq!(legacy.ruler.length_px, 720);
        assert_eq!(RulerUnit::Cm.toggle(), RulerUnit::Px);
        assert_eq!(RulerUnit::Px.toggle(), RulerUnit::Cm);
        assert_eq!(RulerZeroOrigin::Start.resolved_px(720), 0);
        assert_eq!(RulerZeroOrigin::Center.resolved_px(720), 360);
        assert_eq!(RulerZeroOrigin::End.resolved_px(720), 720);
        assert_eq!(RulerZeroOrigin::Custom(180).resolved_px(720), 180);
        assert_eq!(RulerZeroOrigin::Custom(9999).resolved_px(720), 720);
        assert_eq!(RulerZeroOrigin::Custom(-50).resolved_px(720), 0);

        assert_eq!(RulerOrientation::Horizontal.toggle(), RulerOrientation::Vertical);
        assert_eq!(RulerOrientation::Vertical.toggle(), RulerOrientation::Horizontal);
        assert_eq!(RulerZeroOrigin::Start.cycle_preset(), RulerZeroOrigin::Center);
        assert_eq!(RulerZeroOrigin::Center.cycle_preset(), RulerZeroOrigin::End);
        assert_eq!(RulerZeroOrigin::End.cycle_preset(), RulerZeroOrigin::Start);
        assert_eq!(RulerZeroOrigin::Custom(120).cycle_preset(), RulerZeroOrigin::Start);

        let mut ruler_cfg = AppConfig::default();
        ruler_cfg.ruler = RulerConfig {
            enabled: true,
            orientation: RulerOrientation::Vertical,
            zero_origin: RulerZeroOrigin::Custom(123),
            unit: RulerUnit::Px,
            cm_scale_factor: 1.04,
            zero_lead_padding: true,
            length_px: 1080,
            opacity: 0.78,
            pos_x: Some(-320),
            pos_y: Some(140),
        };
        let raw_ruler = serde_json::to_string(&ruler_cfg).unwrap();
        let parsed_ruler: AppConfig = serde_json::from_str(&raw_ruler).unwrap();
        assert!(parsed_ruler.ruler.enabled);
        assert_eq!(parsed_ruler.ruler.orientation, RulerOrientation::Vertical);
        assert_eq!(parsed_ruler.ruler.zero_origin, RulerZeroOrigin::Custom(123));
        assert_eq!(parsed_ruler.ruler.unit, RulerUnit::Px);
        assert!((parsed_ruler.ruler.cm_scale_factor - 1.04).abs() < 1e-4);
        assert!(parsed_ruler.ruler.zero_lead_padding);
        assert_eq!(parsed_ruler.ruler.length_px, 1080);
        assert_eq!(parsed_ruler.ruler.pos_x, Some(-320));
        assert_eq!(parsed_ruler.ruler.pos_y, Some(140));

        for mode in OcrEngineMode::ALL {
            let mut c = AppConfig::default();
            c.ocr_engine = mode;
            let raw = serde_json::to_string(&c).unwrap();
            let back: AppConfig = serde_json::from_str(&raw).unwrap();
            assert_eq!(back.ocr_engine, mode);
        }
    }

    #[test]
    fn custom_gesture_actions_roundtrip() {
        let mut cfg = AppConfig::default();
        cfg.gesture.bindings.push(GestureBinding {
            sequence: "DRU".into(),
            label: "打开开发者工具".into(),
            action: ActionId::CustomHotkey {
                vks: vec![0x11, 0x10, 0x49],
            },
        });
        cfg.gesture.bindings.push(GestureBinding {
            sequence: "LUR".into(),
            label: "打开终端".into(),
            action: ActionId::LaunchCommand {
                command: "wt.exe".into(),
            },
        });
        let json = serde_json::to_string(&cfg).unwrap();
        let parsed: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.gesture.bindings.len(), 14);
        assert_eq!(format_gesture_arrows("DRU"), "↓→↑");
        assert_eq!(format_hotkey_combo(&[0x11, 0x10, 0x49]), "Ctrl+Shift+I");
        assert!(matches!(
            parsed.gesture.bindings[12].action,
            ActionId::CustomHotkey { ref vks } if vks == &[0x11, 0x10, 0x49]
        ));
        assert!(matches!(
            parsed.gesture.bindings[13].action,
            ActionId::LaunchCommand { ref command } if command == "wt.exe"
        ));
    }
}
