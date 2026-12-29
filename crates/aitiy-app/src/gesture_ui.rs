use std::time::Instant;

use aitiy_config::{
    action_default_label, action_description, format_gesture_arrows, format_hotkey_combo,
    format_hotkey_vk, normalize_toggle_vk, ActionId, GestureBinding, GestureConfig,
};
use aitiy_gesture::GestureRecognizer;
use aitiy_platform_win32::get_clipboard_text;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CONTROL, VK_LBUTTON, VK_LWIN, VK_MENU, VK_RBUTTON, VK_RWIN, VK_SHIFT,
};
use zui_backend_win32::D2DCanvas;
use zui_core::{
    Color, CornerRadius, CursorIcon, Event, MouseButton, MouseEventKind, Point, Rect,
};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle};

pub const GESTURES_PER_PAGE: usize = 10;
const MAX_GESTURE_STEPS: usize = 6;

pub const TRAIL_COLOR_SWATCHES: [(u32, &str); 4] = [
    (0x38BDF8, "天蓝"),
    (0x10B981, "翠绿"),
    (0xA855F7, "紫光"),
    (0xF59E0B, "琥珀"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureActionKind {
    Builtin,
    CustomHotkey,
    LaunchCommand,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureEditorFocus {
    None,
    HotkeyRecorder,
    CommandInput,
    NameInput,
}

pub struct BuiltinActionMeta {
    pub label: &'static str,
    pub action: fn() -> ActionId,
}

pub const BUILTIN_ACTIONS: [BuiltinActionMeta; 25] = [
    BuiltinActionMeta { label: "后退", action: || ActionId::BrowserBack },
    BuiltinActionMeta { label: "前进", action: || ActionId::BrowserForward },
    BuiltinActionMeta { label: "刷新页面", action: || ActionId::RefreshPage },
    BuiltinActionMeta { label: "新建标签", action: || ActionId::NewTab },
    BuiltinActionMeta { label: "关闭标签页", action: || ActionId::CloseTab },
    BuiltinActionMeta { label: "恢复关闭标签", action: || ActionId::ReopenTab },
    BuiltinActionMeta { label: "上一个标签页", action: || ActionId::PrevTab },
    BuiltinActionMeta { label: "下一个标签页", action: || ActionId::NextTab },
    BuiltinActionMeta { label: "最大化 / 还原", action: || ActionId::ToggleMaximizeWindow },
    BuiltinActionMeta { label: "最小化窗口", action: || ActionId::MinimizeWindow },
    BuiltinActionMeta { label: "切换窗口置顶", action: || ActionId::ToggleTopmost },
    BuiltinActionMeta { label: "关闭当前窗口", action: || ActionId::CloseWindow },
    BuiltinActionMeta { label: "回到顶部", action: || ActionId::ScrollTop },
    BuiltinActionMeta { label: "滚到底部", action: || ActionId::ScrollBottom },
    BuiltinActionMeta { label: "复制", action: || ActionId::Copy },
    BuiltinActionMeta { label: "粘贴", action: || ActionId::Paste },
    BuiltinActionMeta { label: "撤销", action: || ActionId::Undo },
    BuiltinActionMeta { label: "重做", action: || ActionId::Redo },
    BuiltinActionMeta { label: "屏幕截图", action: || ActionId::Screenshot },
    BuiltinActionMeta { label: "悬浮晾衣架", action: || ActionId::ToggleRack },
    BuiltinActionMeta { label: "硬件监控", action: || ActionId::ToggleMonitor },
    BuiltinActionMeta { label: "屏幕标尺", action: || ActionId::ToggleRuler },
    BuiltinActionMeta { label: "历史记录", action: || ActionId::OpenHistory },
    BuiltinActionMeta { label: "显示桌面", action: || ActionId::ShowDesktop },
    BuiltinActionMeta { label: "静音切换", action: || ActionId::VolumeMute },
];

const HOTKEY_PRESETS: [(&str, &[u16]); 6] = [
    ("开发者工具", &[0x11, 0x10, 0x49]), // Ctrl+Shift+I
    ("系统剪贴板", &[0x5B, 0x56]),       // Win+V
    ("切换窗口", &[0x12, 0x09]),         // Alt+Tab
    ("页内查找", &[0x11, 0x46]),         // Ctrl+F
    ("全屏切换", &[0x7A]),               // F11
    ("打开资源管理器", &[0x5B, 0x45]),   // Win+E
];

const COMMAND_PRESETS: [(&str, &str); 6] = [
    ("记事本", "notepad.exe"),
    ("计算器", "calc.exe"),
    ("终端 WT", "wt.exe"),
    ("资源管理器", "explorer.exe"),
    ("GitHub", "https://github.com"),
    ("百度搜索", "https://www.baidu.com"),
];

pub struct GestureEditorDraft {
    /// `Some(index)` when editing an existing binding; `None` when creating a new one.
    pub editing_index: Option<usize>,
    pub sequence: String,
    pub label: String,
    pub label_user_edited: bool,
    pub kind: GestureActionKind,
    pub builtin_action: ActionId,
    pub hotkey_vks: Vec<u16>,
    pub command_text: String,
    pub focus: GestureEditorFocus,
    pub drawing: bool,
    pub pad_recognizer: GestureRecognizer,
    pub pad_points: Vec<Point>,
    pub caret_epoch: Instant,
}

impl GestureEditorDraft {
    pub fn new_empty() -> Self {
        let default_act = ActionId::RefreshPage;
        Self {
            editing_index: None,
            sequence: String::new(),
            label: action_default_label(&default_act),
            label_user_edited: false,
            kind: GestureActionKind::Builtin,
            builtin_action: default_act,
            hotkey_vks: vec![0x11, 0x10, 0x49],
            command_text: String::new(),
            focus: GestureEditorFocus::None,
            drawing: false,
            pad_recognizer: GestureRecognizer::new(),
            pad_points: Vec::new(),
            caret_epoch: Instant::now(),
        }
    }

    pub fn from_binding(index: usize, binding: &GestureBinding) -> Self {
        let (kind, builtin_action, hotkey_vks, command_text) = match &binding.action {
            ActionId::CustomHotkey { vks } => (
                GestureActionKind::CustomHotkey,
                ActionId::RefreshPage,
                vks.clone(),
                String::new(),
            ),
            ActionId::LaunchCommand { command } => (
                GestureActionKind::LaunchCommand,
                ActionId::RefreshPage,
                vec![0x11, 0x10, 0x49],
                command.clone(),
            ),
            other => (
                GestureActionKind::Builtin,
                other.clone(),
                vec![0x11, 0x10, 0x49],
                String::new(),
            ),
        };
        Self {
            editing_index: Some(index),
            sequence: binding.sequence.clone(),
            label: binding.label.clone(),
            label_user_edited: true,
            kind,
            builtin_action,
            hotkey_vks,
            command_text,
            focus: GestureEditorFocus::None,
            drawing: false,
            pad_recognizer: GestureRecognizer::new(),
            pad_points: Vec::new(),
            caret_epoch: Instant::now(),
        }
    }

    pub fn current_action(&self) -> ActionId {
        match self.kind {
            GestureActionKind::Builtin => self.builtin_action.clone(),
            GestureActionKind::CustomHotkey => ActionId::CustomHotkey {
                vks: self.hotkey_vks.clone(),
            },
            GestureActionKind::LaunchCommand => ActionId::LaunchCommand {
                command: self.command_text.trim().to_string(),
            },
        }
    }

    pub fn refresh_auto_label(&mut self) {
        if !self.label_user_edited || self.label.trim().is_empty() {
            self.label = action_default_label(&self.current_action());
            self.label_user_edited = false;
        }
    }

    pub fn push_direction(&mut self, dir: char) {
        if self.sequence.len() >= MAX_GESTURE_STEPS {
            return;
        }
        if self.sequence.chars().last() == Some(dir) {
            return;
        }
        self.sequence.push(dir);
    }

    pub fn needs_caret_blink(&self) -> bool {
        matches!(
            self.focus,
            GestureEditorFocus::NameInput | GestureEditorFocus::CommandInput
        )
    }
}

pub struct GestureTabState {
    pub page: usize,
    pub editor: Option<GestureEditorDraft>,
}

impl GestureTabState {
    pub fn new() -> Self {
        Self {
            page: 0,
            editor: None,
        }
    }

    pub fn is_editing(&self) -> bool {
        self.editor.is_some()
    }

    pub fn needs_caret_blink(&self) -> bool {
        self.editor
            .as_ref()
            .is_some_and(|e| e.needs_caret_blink())
    }
}

impl Default for GestureTabState {
    fn default() -> Self {
        Self::new()
    }
}

pub enum GestureTabOutcome {
    None,
    Repaint,
    Toast(String),
    ConfigChanged(String),
}

struct ListLayout {
    swatches: [Rect; 4],
    btn_reset: Rect,
    btn_add: Rect,
    cards: Vec<(usize, Rect, Rect, Rect)>, // (binding_idx, card, btn_edit, btn_delete)
    btn_prev: Option<Rect>,
    btn_next: Option<Rect>,
    page_dots: Vec<(usize, Rect)>,
    total_pages: usize,
}

fn build_list_layout(area: Rect, total_bindings: usize, page: usize) -> ListLayout {
    let x = area.x + 20.0;
    let w = area.width - 40.0;
    let y0 = area.y + 58.0;

    let btn_add = Rect::new(x + w - 102.0, y0, 102.0, 30.0);
    let btn_reset = Rect::new(btn_add.x - 86.0, y0, 76.0, 30.0);

    let sw_start_x = x + 252.0;
    let swatches = [
        Rect::new(sw_start_x, y0 + 6.0, 18.0, 18.0),
        Rect::new(sw_start_x + 24.0, y0 + 6.0, 18.0, 18.0),
        Rect::new(sw_start_x + 48.0, y0 + 6.0, 18.0, 18.0),
        Rect::new(sw_start_x + 72.0, y0 + 6.0, 18.0, 18.0),
    ];

    let total_pages = total_bindings.div_ceil(GESTURES_PER_PAGE).max(1);
    let safe_page = page.min(total_pages - 1);
    let start_idx = safe_page * GESTURES_PER_PAGE;
    let end_idx = (start_idx + GESTURES_PER_PAGE).min(total_bindings);

    let cols = 2;
    let gap_x = 14.0;
    let gap_y = 12.0;
    let cell_w = (w - gap_x) / cols as f32;
    let cell_h = 88.0;
    let grid_y = y0 + 42.0;

    let mut cards = Vec::with_capacity(end_idx.saturating_sub(start_idx));
    for (slot, idx) in (start_idx..end_idx).enumerate() {
        let col = slot % cols;
        let row = slot / cols;
        let cx = x + col as f32 * (cell_w + gap_x);
        let cy = grid_y + row as f32 * (cell_h + gap_y);
        let card = Rect::new(cx, cy, cell_w, cell_h);
        let btn_delete = Rect::new(card.right() - 38.0, card.y + 30.0, 28.0, 28.0);
        let btn_edit = Rect::new(btn_delete.x - 34.0, card.y + 30.0, 28.0, 28.0);
        cards.push((idx, card, btn_edit, btn_delete));
    }

    let mut page_dots = Vec::new();
    let (btn_prev, btn_next) = if total_pages > 1 {
        let py = area.bottom() - 42.0;
        let dots_w = (total_pages as f32 * 16.0).max(52.0);
        let center_w = dots_w + 54.0;
        let prev_r = Rect::new(x + (w - center_w) * 0.5 - 82.0, py, 74.0, 26.0);
        let next_r = Rect::new(x + (w + center_w) * 0.5 + 8.0, py, 74.0, 26.0);
        let dots_start = prev_r.right() + 14.0;
        for p in 0..total_pages {
            page_dots.push((p, Rect::new(dots_start + p as f32 * 16.0, py + 5.0, 14.0, 16.0)));
        }
        (Some(prev_r), Some(next_r))
    } else {
        (None, None)
    };

    ListLayout {
        swatches,
        btn_reset,
        btn_add,
        cards,
        btn_prev,
        btn_next,
        page_dots,
        total_pages,
    }
}

struct EditorLayout {
    btn_back: Rect,
    draw_pad: Rect,
    seq_box: Rect,
    dir_btns: [Rect; 4], // U, D, L, R
    btn_seq_back: Rect,
    btn_seq_clear: Rect,
    kind_tabs: [Rect; 3],
    action_panel: Rect,
    builtin_cells: [Rect; 24],
    hotkey_box: Rect,
    btn_hotkey_clear: Rect,
    hotkey_presets: [Rect; 6],
    cmd_input: Rect,
    btn_cmd_clear: Rect,
    cmd_presets: [Rect; 6],
    name_input: Rect,
    btn_cancel: Rect,
    btn_save: Rect,
}

fn build_editor_layout(area: Rect) -> EditorLayout {
    let x = area.x + 20.0;
    let w = area.width - 40.0;
    let y0 = area.y + 58.0;

    let btn_back = Rect::new(x, y0, 88.0, 28.0);

    // Section 1: Trajectory drawing pad + sequence controls
    let sec1_y = y0 + 36.0;
    let pad_w = 278.0;
    let pad_h = 136.0;
    let draw_pad = Rect::new(x, sec1_y, pad_w, pad_h);

    let rx = draw_pad.right() + 12.0;
    let rw = (x + w - rx).max(260.0);
    let seq_box = Rect::new(rx, sec1_y, rw, 54.0);

    let dir_y = seq_box.bottom() + 10.0;
    let dir_h = 34.0;
    let dir_gap = 6.0;
    let d_w = 50.0;
    let dir_btns = [
        Rect::new(rx, dir_y, d_w, dir_h),
        Rect::new(rx + (d_w + dir_gap), dir_y, d_w, dir_h),
        Rect::new(rx + (d_w + dir_gap) * 2.0, dir_y, d_w, dir_h),
        Rect::new(rx + (d_w + dir_gap) * 3.0, dir_y, d_w, dir_h),
    ];
    let rest_x = dir_btns[3].right() + 8.0;
    let rest_w = (rx + rw - rest_x).max(100.0);
    let back_w = (rest_w - 6.0) * 0.54;
    let btn_seq_back = Rect::new(rest_x, dir_y, back_w, dir_h);
    let btn_seq_clear = Rect::new(btn_seq_back.right() + 6.0, dir_y, rest_w - back_w - 6.0, dir_h);

    // Section 2: Action kind tabs & action panel
    let sec2_y = draw_pad.bottom() + 12.0;
    let tab_h = 30.0;
    let tab_w = 136.0;
    let kind_tabs = [
        Rect::new(x, sec2_y, tab_w, tab_h),
        Rect::new(x + tab_w + 8.0, sec2_y, tab_w, tab_h),
        Rect::new(x + (tab_w + 8.0) * 2.0, sec2_y, tab_w + 16.0, tab_h),
    ];

    let action_panel = Rect::new(x, sec2_y + tab_h + 8.0, w, 200.0);

    // Built-in 4x6 grid inside action_panel
    let mut builtin_cells = [Rect::ZERO; 24];
    let b_pad_x = 10.0;
    let b_pad_y = 8.0;
    let b_gap_x = 7.0;
    let b_gap_y = 6.0;
    let bw = (action_panel.width - b_pad_x * 2.0 - b_gap_x * 3.0) / 4.0;
    let bh = (action_panel.height - b_pad_y * 2.0 - b_gap_y * 5.0) / 6.0;
    for i in 0..24 {
        let col = i % 4;
        let row = i / 4;
        builtin_cells[i] = Rect::new(
            action_panel.x + b_pad_x + col as f32 * (bw + b_gap_x),
            action_panel.y + b_pad_y + row as f32 * (bh + b_gap_y),
            bw,
            bh,
        );
    }

    // Custom Hotkey layout inside action_panel
    let hk_pad = 14.0;
    let btn_hotkey_clear = Rect::new(
        action_panel.right() - hk_pad - 74.0,
        action_panel.y + 18.0,
        74.0,
        46.0,
    );
    let hotkey_box = Rect::new(
        action_panel.x + hk_pad,
        action_panel.y + 18.0,
        btn_hotkey_clear.x - action_panel.x - hk_pad - 10.0,
        46.0,
    );
    let mut hotkey_presets = [Rect::ZERO; 6];
    let p_gap_x = 10.0;
    let p_gap_y = 8.0;
    let pw = (action_panel.width - hk_pad * 2.0 - p_gap_x * 2.0) / 3.0;
    let ph = 38.0;
    let py0 = hotkey_box.bottom() + 34.0;
    for i in 0..6 {
        let col = i % 3;
        let row = i / 3;
        hotkey_presets[i] = Rect::new(
            action_panel.x + hk_pad + col as f32 * (pw + p_gap_x),
            py0 + row as f32 * (ph + p_gap_y),
            pw,
            ph,
        );
    }

    // Launch Command layout inside action_panel
    let btn_cmd_clear = Rect::new(
        action_panel.right() - hk_pad - 74.0,
        action_panel.y + 30.0,
        74.0,
        38.0,
    );
    let cmd_input = Rect::new(
        action_panel.x + hk_pad,
        action_panel.y + 30.0,
        btn_cmd_clear.x - action_panel.x - hk_pad - 10.0,
        38.0,
    );
    let mut cmd_presets = [Rect::ZERO; 6];
    let cpy0 = cmd_input.bottom() + 32.0;
    for i in 0..6 {
        let col = i % 3;
        let row = i / 3;
        cmd_presets[i] = Rect::new(
            action_panel.x + hk_pad + col as f32 * (pw + p_gap_x),
            cpy0 + row as f32 * (ph + p_gap_y),
            pw,
            ph,
        );
    }

    // Section 3: Name input + Save/Cancel buttons
    let sec3_y = action_panel.bottom() + 14.0;
    let btn_save = Rect::new(x + w - 118.0, sec3_y + 20.0, 118.0, 36.0);
    let btn_cancel = Rect::new(btn_save.x - 86.0, sec3_y + 20.0, 78.0, 36.0);
    let name_input = Rect::new(x, sec3_y + 20.0, btn_cancel.x - x - 14.0, 36.0);

    EditorLayout {
        btn_back,
        draw_pad,
        seq_box,
        dir_btns,
        btn_seq_back,
        btn_seq_clear,
        kind_tabs,
        action_panel,
        builtin_cells,
        hotkey_box,
        btn_hotkey_clear,
        hotkey_presets,
        cmd_input,
        btn_cmd_clear,
        cmd_presets,
        name_input,
        btn_cancel,
        btn_save,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint_gestures_tab(
    canvas: &mut D2DCanvas<'_>,
    area: Rect,
    cfg: &GestureConfig,
    tab: &GestureTabState,
    cursor_pos: Option<Point>,
    dark: bool,
    row_bg: Color,
    border: Color,
    text_primary: Color,
    text_muted: Color,
) {
    if let Some(ref draft) = tab.editor {
        paint_gesture_editor(
            canvas,
            area,
            cfg,
            draft,
            cursor_pos,
            dark,
            row_bg,
            border,
            text_primary,
            text_muted,
        );
    } else {
        paint_gesture_list(
            canvas,
            area,
            cfg,
            tab.page,
            cursor_pos,
            dark,
            row_bg,
            border,
            text_primary,
            text_muted,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_gesture_list(
    canvas: &mut D2DCanvas<'_>,
    area: Rect,
    cfg: &GestureConfig,
    page: usize,
    cursor_pos: Option<Point>,
    dark: bool,
    row_bg: Color,
    border: Color,
    text_primary: Color,
    text_muted: Color,
) {
    let layout = build_list_layout(area, cfg.bindings.len(), page);
    let x = area.x + 20.0;
    let y0 = area.y + 58.0;
    let accent = Color::from_hex(cfg.trail_color_hex);

    // Top summary + trail color swatches + Reset / Add buttons (all centered on y0 + 15.0)
    canvas.draw_text(
        &format!("共 {} 条手势 · 点击卡片编辑", cfg.bindings.len()),
        Rect::new(x, y0, 196.0, 30.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.8,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );

    canvas.draw_text(
        "轨迹色",
        Rect::new(x + 204.0, y0, 44.0, 30.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.2,
            weight: FontWeight::Regular,
            color: text_muted,
            ..Default::default()
        },
    );
    for (i, (hex, _)) in TRAIL_COLOR_SWATCHES.iter().enumerate() {
        let sw = layout.swatches[i];
        let center = Point::new(sw.x + sw.width * 0.5, sw.y + sw.height * 0.5);
        let selected = cfg.trail_color_hex == *hex;
        let hov = cursor_pos.is_some_and(|p| sw.contains(p));
        canvas.fill_circle(center, 7.0, Color::from_hex(*hex));
        if selected {
            canvas.stroke_circle(
                center,
                9.2,
                if dark { Color::WHITE } else { Color::from_hex(0x0F172A) },
                1.5,
            );
        } else if hov {
            canvas.stroke_circle(center, 9.0, border, 1.2);
        }
    }

    let reset_hov = cursor_pos.is_some_and(|p| layout.btn_reset.contains(p));
    canvas.fill_rounded_rect(
        layout.btn_reset,
        CornerRadius::uniform(7.0),
        if reset_hov {
            border.with_alpha(0.45)
        } else {
            row_bg
        },
    );
    canvas.stroke_rounded_rect(
        layout.btn_reset,
        CornerRadius::uniform(7.0),
        border.with_alpha(0.75),
        1.0,
    );
    canvas.draw_text(
        "恢复默认",
        layout.btn_reset,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.4,
            weight: FontWeight::Regular,
            color: text_primary,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    let add_hov = cursor_pos.is_some_and(|p| layout.btn_add.contains(p));
    canvas.fill_rounded_rect(
        layout.btn_add,
        CornerRadius::uniform(7.0),
        if add_hov {
            Color::from_hex(0x0369A1)
        } else {
            Color::from_hex(0x0284C7)
        },
    );
    canvas.draw_text(
        "+ 新建手势",
        layout.btn_add,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.8,
            weight: FontWeight::Regular,
            color: Color::WHITE,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    if cfg.bindings.is_empty() {
        canvas.draw_text(
            "当前暂无手势，点击右上角「+ 新建手势」自由录制轨迹与动作",
            Rect::new(x, y0 + 170.0, area.width - 32.0, 32.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 13.0,
                color: text_muted,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        return;
    }

    for (idx, cell, btn_edit, btn_del) in &layout.cards {
        let Some(b) = cfg.bindings.get(*idx) else {
            continue;
        };
        let card_hov = cursor_pos.is_some_and(|p| cell.contains(p));
        let edit_hov = cursor_pos.is_some_and(|p| btn_edit.contains(p));
        let del_hov = cursor_pos.is_some_and(|p| btn_del.contains(p));

        let card_fill = if card_hov {
            if dark {
                Color::from_hex(0x162235)
            } else {
                Color::from_hex(0xFFFFFF)
            }
        } else {
            row_bg
        };
        canvas.fill_rounded_rect(*cell, CornerRadius::uniform(10.0), card_fill);
        canvas.stroke_rounded_rect(
            *cell,
            CornerRadius::uniform(10.0),
            if card_hov {
                accent.with_alpha(0.75)
            } else {
                border.with_alpha(0.55)
            },
            if card_hov { 1.3 } else { 1.0 },
        );

        let arrow_str = format_gesture_arrows(&b.sequence);
        let arrow_font = match b.sequence.len() {
            0..=2 => 17.0,
            3 => 14.5,
            4 => 12.2,
            _ => 10.6,
        };
        let pill = Rect::new(cell.x + 12.0, cell.y + 20.0, 68.0, 48.0);
        canvas.fill_rounded_rect(
            pill,
            CornerRadius::uniform(8.0),
            accent.with_alpha(if card_hov { 0.22 } else { 0.15 }),
        );
        canvas.stroke_rounded_rect(
            pill,
            CornerRadius::uniform(8.0),
            accent.with_alpha(if card_hov { 0.65 } else { 0.42 }),
            1.0,
        );
        canvas.draw_text(
            &arrow_str,
            pill,
            &TextStyle {
                font_family: "Segoe UI".into(),
                font_size: arrow_font,
                weight: FontWeight::Regular,
                color: accent,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        let text_x = pill.right() + 12.0;
        let right_edge = if card_hov {
            btn_edit.x - 8.0
        } else {
            cell.right() - 12.0
        };
        let text_w = (right_edge - text_x).max(80.0);

        let custom_tag: Option<(&str, Color)> = match b.action {
            ActionId::CustomHotkey { .. } => Some(("热键", Color::from_hex(0x38BDF8))),
            ActionId::LaunchCommand { .. } => Some(("启动", Color::from_hex(0x10B981))),
            _ => None,
        };
        let title_w = if !card_hov && custom_tag.is_some() {
            (text_w - 44.0).max(70.0)
        } else {
            text_w
        };

        canvas.draw_text(
            &b.label,
            Rect::new(text_x, cell.y + 21.0, title_w, 22.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 13.2,
                weight: FontWeight::Regular,
                color: text_primary,
                ..Default::default()
            },
        );

        // Subtle custom-type badge at rest (cleanly replaced by hover action icons on hover)
        if !card_hov {
            if let Some((tag_txt, tag_col)) = custom_tag {
                let tag_r = Rect::new(cell.right() - 48.0, cell.y + 23.0, 34.0, 18.0);
                canvas.fill_rounded_rect(
                    tag_r,
                    CornerRadius::uniform(5.0),
                    tag_col.with_alpha(0.16),
                );
                canvas.stroke_rounded_rect(
                    tag_r,
                    CornerRadius::uniform(5.0),
                    tag_col.with_alpha(0.45),
                    0.8,
                );
                canvas.draw_text(
                    tag_txt,
                    tag_r,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 9.6,
                        weight: FontWeight::Regular,
                        color: tag_col,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
        }

        let desc = action_description(&b.action);
        canvas.draw_text(
            &desc,
            Rect::new(text_x, cell.y + 46.0, text_w, 20.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.6,
                color: if custom_tag.is_some() {
                    Color::from_hex(0x38BDF8)
                } else {
                    text_muted
                },
                ..Default::default()
            },
        );

        // Clean native vector Edit (pencil) & Delete (×) icon buttons revealed smoothly on card hover
        if card_hov {
            let edit_bg = if edit_hov {
                accent
            } else if dark {
                Color::from_hex(0x1E293B)
            } else {
                Color::from_hex(0xE2E8F0)
            };
            canvas.fill_rounded_rect(*btn_edit, CornerRadius::uniform(7.0), edit_bg);
            canvas.stroke_rounded_rect(
                *btn_edit,
                CornerRadius::uniform(7.0),
                if edit_hov { accent } else { border.with_alpha(0.7) },
                0.9,
            );
            paint_pencil_icon(
                canvas,
                *btn_edit,
                if edit_hov { Color::WHITE } else { text_primary },
            );

            let del_bg = if del_hov {
                Color::from_hex(0xDC2626)
            } else {
                Color::from_hex(0xEF4444).with_alpha(if dark { 0.16 } else { 0.10 })
            };
            canvas.fill_rounded_rect(*btn_del, CornerRadius::uniform(7.0), del_bg);
            canvas.stroke_rounded_rect(
                *btn_del,
                CornerRadius::uniform(7.0),
                if del_hov {
                    Color::from_hex(0xDC2626)
                } else {
                    Color::from_hex(0xEF4444).with_alpha(0.4)
                },
                0.9,
            );
            paint_close_icon(
                canvas,
                *btn_del,
                if del_hov {
                    Color::WHITE
                } else {
                    Color::from_hex(0xEF4444)
                },
            );
        }
    }

    // Pagination footer when more than 10 gestures exist
    if let (Some(prev_r), Some(next_r)) = (layout.btn_prev, layout.btn_next) {
        let safe_page = page.min(layout.total_pages.saturating_sub(1));
        let prev_enabled = safe_page > 0;
        let next_enabled = safe_page + 1 < layout.total_pages;

        let prev_hov = prev_enabled && cursor_pos.is_some_and(|p| prev_r.contains(p));
        canvas.fill_rounded_rect(
            prev_r,
            CornerRadius::uniform(6.5),
            if prev_hov {
                border.with_alpha(0.5)
            } else {
                row_bg
            },
        );
        canvas.stroke_rounded_rect(prev_r, CornerRadius::uniform(6.5), border.with_alpha(0.6), 1.0);
        canvas.draw_text(
            "‹ 上一页",
            prev_r,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 11.0,
                color: if prev_enabled { text_primary } else { text_muted.with_alpha(0.45) },
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        // Clickable page dots + page ratio
        for (p_idx, dot_r) in &layout.page_dots {
            let active = *p_idx == safe_page;
            let dot_hov = cursor_pos.is_some_and(|p| dot_r.contains(p));
            let center = Point::new(dot_r.x + dot_r.width * 0.5, dot_r.y + dot_r.height * 0.5);
            canvas.fill_circle(
                center,
                if active { 4.2 } else if dot_hov { 3.6 } else { 3.0 },
                if active {
                    accent
                } else if dot_hov {
                    text_primary.with_alpha(0.7)
                } else {
                    text_muted.with_alpha(0.45)
                },
            );
        }
        let dots_right = layout
            .page_dots
            .last()
            .map(|(_, r)| r.right())
            .unwrap_or(prev_r.right());
        canvas.draw_text(
            &format!("{} / {}", safe_page + 1, layout.total_pages),
            Rect::new(dots_right + 4.0, prev_r.y, (next_r.x - dots_right - 8.0).max(36.0), prev_r.height),
            &TextStyle {
                font_family: "Consolas".into(),
                font_size: 11.2,
                weight: FontWeight::Regular,
                color: text_muted,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        let next_hov = next_enabled && cursor_pos.is_some_and(|p| next_r.contains(p));
        canvas.fill_rounded_rect(
            next_r,
            CornerRadius::uniform(6.5),
            if next_hov {
                border.with_alpha(0.5)
            } else {
                row_bg
            },
        );
        canvas.stroke_rounded_rect(next_r, CornerRadius::uniform(6.5), border.with_alpha(0.6), 1.0);
        canvas.draw_text(
            "下一页 ›",
            next_r,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 11.0,
                color: if next_enabled { text_primary } else { text_muted.with_alpha(0.45) },
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        canvas.draw_text(
            "滚轮翻页",
            Rect::new(area.right() - 88.0, prev_r.y, 68.0, prev_r.height),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.4,
                color: text_muted.with_alpha(0.75),
                align: TextAlign::Trailing,
                ..Default::default()
            },
        );
    } else {
        canvas.draw_text(
            "提示：按住鼠标右键在任意窗口拖动即可触发 · 点击卡片可编辑或删除",
            Rect::new(x, area.bottom() - 32.0, area.width - 32.0, 20.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.6,
                color: text_muted,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }
}

fn paint_pencil_icon(canvas: &mut D2DCanvas<'_>, rect: Rect, color: Color) {
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    // Diagonal pencil body + tip + subtle baseline
    let pts = [
        Point::new(cx - 5.0, cy + 5.0),
        Point::new(cx - 4.0, cy + 1.4),
        Point::new(cx + 2.4, cy - 5.0),
        Point::new(cx + 5.2, cy - 2.2),
        Point::new(cx - 1.2, cy + 4.2),
        Point::new(cx - 5.0, cy + 5.0),
    ];
    canvas.draw_polyline(&pts, color, 1.35);
    canvas.draw_line(
        Point::new(cx + 0.8, cy - 3.4),
        Point::new(cx + 3.6, cy - 0.6),
        color,
        1.15,
    );
}

fn paint_close_icon(canvas: &mut D2DCanvas<'_>, rect: Rect, color: Color) {
    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;
    let r = 4.2;
    canvas.draw_line(
        Point::new(cx - r, cy - r),
        Point::new(cx + r, cy + r),
        color,
        1.55,
    );
    canvas.draw_line(
        Point::new(cx + r, cy - r),
        Point::new(cx - r, cy + r),
        color,
        1.55,
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_gesture_editor(
    canvas: &mut D2DCanvas<'_>,
    area: Rect,
    cfg: &GestureConfig,
    draft: &GestureEditorDraft,
    cursor_pos: Option<Point>,
    dark: bool,
    row_bg: Color,
    border: Color,
    text_primary: Color,
    text_muted: Color,
) {
    let ed = build_editor_layout(area);
    let accent = Color::from_hex(cfg.trail_color_hex);
    let input_bg = if dark {
        Color::from_hex(0x0B1220)
    } else {
        Color::WHITE
    };

    // Header row: Back button + Title
    let back_hov = cursor_pos.is_some_and(|p| ed.btn_back.contains(p));
    canvas.fill_rounded_rect(
        ed.btn_back,
        CornerRadius::uniform(7.0),
        if back_hov {
            border.with_alpha(0.45)
        } else {
            row_bg
        },
    );
    canvas.stroke_rounded_rect(ed.btn_back, CornerRadius::uniform(7.0), border.with_alpha(0.75), 1.0);
    canvas.draw_text(
        "← 返回列表",
        ed.btn_back,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 11.5,
            weight: FontWeight::Medium,
            color: text_primary,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    let title = if draft.editing_index.is_some() {
        "编辑自定义手势"
    } else {
        "新建自定义手势"
    };
    canvas.draw_text(
        title,
        Rect::new(ed.btn_back.right() + 12.0, ed.btn_back.y + 3.0, 180.0, 22.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 13.8,
            weight: FontWeight::Regular,
            color: text_primary,
            ..Default::default()
        },
    );

    canvas.draw_text(
        "画轨迹 / 点方向 · 绑内置动作、任意快捷键或启动程序",
        Rect::new(ed.btn_back.right() + 160.0, ed.btn_back.y + 5.0, area.right() - ed.btn_back.right() - 176.0, 20.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 10.6,
            color: text_muted,
            align: TextAlign::Trailing,
            ..Default::default()
        },
    );

    // 1. Live Drawing Pad
    let pad_hov = cursor_pos.is_some_and(|p| ed.draw_pad.contains(p));
    canvas.fill_rounded_rect(ed.draw_pad, CornerRadius::uniform(11.0), input_bg);
    canvas.stroke_rounded_rect(
        ed.draw_pad,
        CornerRadius::uniform(11.0),
        if draft.drawing {
            accent
        } else if pad_hov {
            accent.with_alpha(0.7)
        } else {
            border.with_alpha(0.8)
        },
        if draft.drawing { 1.8 } else { 1.1 },
    );

    // Subtle alignment grid lines inside pad
    let grid_col = border.with_alpha(if dark { 0.22 } else { 0.35 });
    for step in 1..=3 {
        let gx = ed.draw_pad.x + ed.draw_pad.width * (step as f32 / 4.0);
        canvas.draw_line(
            Point::new(gx, ed.draw_pad.y + 8.0),
            Point::new(gx, ed.draw_pad.bottom() - 8.0),
            grid_col,
            0.7,
        );
    }
    for step in 1..=2 {
        let gy = ed.draw_pad.y + ed.draw_pad.height * (step as f32 / 3.0);
        canvas.draw_line(
            Point::new(ed.draw_pad.x + 8.0, gy),
            Point::new(ed.draw_pad.right() - 8.0, gy),
            grid_col,
            0.7,
        );
    }

    if draft.pad_points.len() >= 2 {
        canvas.draw_polyline(&draft.pad_points, accent.with_alpha(0.28), 8.5);
        canvas.draw_polyline(&draft.pad_points, accent, 3.2);
        if let Some(&first) = draft.pad_points.first() {
            canvas.fill_circle(first, 4.5, Color::from_hex(0x10B981));
        }
        if let Some(&last) = draft.pad_points.last() {
            canvas.fill_circle(last, 4.5, Color::WHITE);
            canvas.stroke_circle(last, 4.5, accent, 1.5);
        }
    } else {
        canvas.draw_text(
            "轨迹绘制板",
            Rect::new(ed.draw_pad.x, ed.draw_pad.y + 42.0, ed.draw_pad.width, 22.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 13.0,
                weight: FontWeight::Regular,
                color: text_primary.with_alpha(0.75),
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        canvas.draw_text(
            "按住鼠标左键或右键在此直接画出轨迹",
            Rect::new(ed.draw_pad.x + 12.0, ed.draw_pad.y + 68.0, ed.draw_pad.width - 24.0, 20.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 10.6,
                color: text_muted,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    // Right of pad: Sequence display box + conflict indicator
    canvas.fill_rounded_rect(ed.seq_box, CornerRadius::uniform(10.0), row_bg);
    canvas.stroke_rounded_rect(
        ed.seq_box,
        CornerRadius::uniform(10.0),
        if draft.sequence.is_empty() {
            border.with_alpha(0.7)
        } else {
            accent.with_alpha(0.65)
        },
        1.1,
    );

    let conflict_label = if draft.sequence.is_empty() {
        None
    } else {
        cfg.bindings
            .iter()
            .enumerate()
            .find(|(i, b)| {
                b.sequence.eq_ignore_ascii_case(&draft.sequence) && draft.editing_index != Some(*i)
            })
            .map(|(_, b)| b.label.as_str())
    };

    if draft.sequence.is_empty() {
        canvas.draw_text(
            "等待绘制轨迹，或点击下方方向按钮...",
            ed.seq_box,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.2,
                color: text_muted,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    } else {
        let spaced_arrows: String = draft
            .sequence
            .chars()
            .map(|c| match c.to_ascii_uppercase() {
                'U' => "↑",
                'D' => "↓",
                'L' => "←",
                'R' => "→",
                _ => "?",
            })
            .collect::<Vec<_>>()
            .join(" ");
        let seq_y = if conflict_label.is_some() {
            ed.seq_box.y + 4.0
        } else {
            ed.seq_box.y + 11.0
        };
        canvas.draw_text(
            &spaced_arrows,
            Rect::new(ed.seq_box.x + 12.0, seq_y, ed.seq_box.width - 24.0, 28.0),
            &TextStyle {
                font_family: "Segoe UI".into(),
                font_size: 20.0,
                weight: FontWeight::Regular,
                color: accent,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        if let Some(existing) = conflict_label {
            canvas.draw_text(
                &format!("⚠ 与「{existing}」轨迹相同，保存时将自动替换"),
                Rect::new(ed.seq_box.x + 10.0, ed.seq_box.bottom() - 20.0, ed.seq_box.width - 20.0, 16.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 10.2,
                    weight: FontWeight::Regular,
                    color: Color::from_hex(0xF59E0B),
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }
    }

    // 4 Direction Buttons + Backspace + Clear
    let dir_labels = ["↑ 上", "↓ 下", "← 左", "→ 右"];
    for (i, lbl) in dir_labels.iter().enumerate() {
        let rc = ed.dir_btns[i];
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        canvas.fill_rounded_rect(
            rc,
            CornerRadius::uniform(7.0),
            if hov { accent.with_alpha(0.24) } else { row_bg },
        );
        canvas.stroke_rounded_rect(
            rc,
            CornerRadius::uniform(7.0),
            if hov { accent } else { border.with_alpha(0.7) },
            1.0,
        );
        canvas.draw_text(
            lbl,
            rc,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 11.8,
                weight: FontWeight::Regular,
                color: if hov { accent } else { text_primary },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    for (rc, lbl, is_danger) in [
        (ed.btn_seq_back, "⌫ 退格", false),
        (ed.btn_seq_clear, "清空", true),
    ] {
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        let bg = if hov {
            if is_danger {
                Color::from_hex(0xDC2626)
            } else {
                border.with_alpha(0.55)
            }
        } else {
            row_bg
        };
        canvas.fill_rounded_rect(rc, CornerRadius::uniform(7.0), bg);
        canvas.stroke_rounded_rect(rc, CornerRadius::uniform(7.0), border.with_alpha(0.7), 1.0);
        canvas.draw_text(
            lbl,
            rc,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 11.2,
                weight: FontWeight::Medium,
                color: if hov && is_danger {
                    Color::WHITE
                } else {
                    text_primary
                },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    canvas.draw_text(
        "提示：支持最多 6 步方向组合（如 ↓→↑、←↑→），相邻重复方向自动合并",
        Rect::new(ed.seq_box.x, ed.dir_btns[0].bottom() + 10.0, ed.seq_box.width, 22.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 10.4,
            color: text_muted,
            ..Default::default()
        },
    );

    // 2. Action Kind Tabs
    let kind_items = [
        (GestureActionKind::Builtin, "内置功能 (24)"),
        (GestureActionKind::CustomHotkey, "自定义热键"),
        (GestureActionKind::LaunchCommand, "启动程序 / 网址"),
    ];
    for (i, (k, lbl)) in kind_items.iter().enumerate() {
        let rc = ed.kind_tabs[i];
        let active = draft.kind == *k;
        let hov = cursor_pos.is_some_and(|p| rc.contains(p));
        let fill = if active {
            Color::from_hex(0x0284C7)
        } else if hov {
            border.with_alpha(0.4)
        } else {
            row_bg
        };
        canvas.fill_rounded_rect(rc, CornerRadius::uniform(8.0), fill);
        if !active {
            canvas.stroke_rounded_rect(rc, CornerRadius::uniform(8.0), border.with_alpha(0.65), 1.0);
        }
        canvas.draw_text(
            lbl,
            rc,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 11.8,
                weight: if active {
                    FontWeight::Regular
                } else {
                    FontWeight::Medium
                },
                color: if active { Color::WHITE } else { text_primary },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    // Action configuration panel
    canvas.fill_rounded_rect(ed.action_panel, CornerRadius::uniform(10.0), row_bg);
    canvas.stroke_rounded_rect(
        ed.action_panel,
        CornerRadius::uniform(10.0),
        border.with_alpha(0.65),
        1.0,
    );

    match draft.kind {
        GestureActionKind::Builtin => {
            for (i, meta) in BUILTIN_ACTIONS.iter().enumerate() {
                let rc = ed.builtin_cells[i];
                let act = (meta.action)();
                let active = draft.builtin_action == act;
                let hov = cursor_pos.is_some_and(|p| rc.contains(p));
                let bg = if active {
                    accent.with_alpha(if dark { 0.28 } else { 0.18 })
                } else if hov {
                    border.with_alpha(0.35)
                } else {
                    input_bg.with_alpha(if dark { 0.55 } else { 0.85 })
                };
                canvas.fill_rounded_rect(rc, CornerRadius::uniform(6.5), bg);
                canvas.stroke_rounded_rect(
                    rc,
                    CornerRadius::uniform(6.5),
                    if active {
                        accent
                    } else {
                        border.with_alpha(0.5)
                    },
                    if active { 1.3 } else { 0.9 },
                );
                canvas.draw_text(
                    meta.label,
                    rc,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 11.2,
                        weight: if active {
                            FontWeight::Regular
                        } else {
                            FontWeight::Medium
                        },
                        color: if active {
                            if dark { Color::WHITE } else { Color::from_hex(0x0369A1) }
                        } else {
                            text_primary
                        },
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }
        }
        GestureActionKind::CustomHotkey => {
            let recording = draft.focus == GestureEditorFocus::HotkeyRecorder;
            let box_hov = cursor_pos.is_some_and(|p| ed.hotkey_box.contains(p));
            canvas.fill_rounded_rect(
                ed.hotkey_box,
                CornerRadius::uniform(9.0),
                if recording {
                    Color::from_hex(0xF59E0B).with_alpha(0.16)
                } else {
                    input_bg
                },
            );
            canvas.stroke_rounded_rect(
                ed.hotkey_box,
                CornerRadius::uniform(9.0),
                if recording {
                    Color::from_hex(0xF59E0B)
                } else if box_hov {
                    accent
                } else {
                    border.with_alpha(0.8)
                },
                if recording { 1.7 } else { 1.1 },
            );

            if recording {
                canvas.draw_text(
                    "正在录制… 请直接按下快捷键组合（如 Ctrl+Shift+I，Esc 取消）",
                    ed.hotkey_box,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 12.2,
                        weight: FontWeight::Regular,
                        color: Color::from_hex(0xF59E0B),
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            } else if draft.hotkey_vks.is_empty() {
                canvas.draw_text(
                    "点击此处录制自定义快捷键组合...",
                    ed.hotkey_box,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 12.2,
                        color: text_muted,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            } else {
                // Render neat keycap chips centered inside hotkey_box
                let names: Vec<String> = draft.hotkey_vks.iter().map(|&vk| format_hotkey_vk(vk)).collect();
                let key_style = TextStyle {
                    font_family: "Consolas".into(),
                    font_size: 13.0,
                    weight: FontWeight::Regular,
                    color: if dark { Color::WHITE } else { Color::from_hex(0x0F172A) },
                    align: TextAlign::Center,
                    ..Default::default()
                };
                let chip_ws: Vec<f32> = names
                    .iter()
                    .map(|n| (canvas.measure_text(n, 160.0, &key_style).width + 20.0).max(40.0))
                    .collect();
                let plus_w = 18.0;
                let total_w: f32 =
                    chip_ws.iter().sum::<f32>() + plus_w * (names.len().saturating_sub(1) as f32);
                let mut kx = ed.hotkey_box.x + (ed.hotkey_box.width - total_w) * 0.5;
                let ky = ed.hotkey_box.y + 9.0;
                for (idx, (name, cw)) in names.iter().zip(chip_ws.iter()).enumerate() {
                    if idx > 0 {
                        canvas.draw_text(
                            "+",
                            Rect::new(kx, ky, plus_w, 28.0),
                            &TextStyle {
                                font_family: "Segoe UI".into(),
                                font_size: 13.0,
                                weight: FontWeight::Regular,
                                color: text_muted,
                                align: TextAlign::Center,
                                ..Default::default()
                            },
                        );
                        kx += plus_w;
                    }
                    let kr = Rect::new(kx, ky, *cw, 28.0);
                    canvas.fill_rounded_rect(kr, CornerRadius::uniform(6.0), accent.with_alpha(0.22));
                    canvas.stroke_rounded_rect(kr, CornerRadius::uniform(6.0), accent.with_alpha(0.75), 1.1);
                    canvas.draw_text(name, kr, &key_style);
                    kx += *cw;
                }
                canvas.draw_text(
                    "点击重新录制",
                    Rect::new(ed.hotkey_box.right() - 88.0, ed.hotkey_box.y + 14.0, 80.0, 18.0),
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 10.0,
                        color: text_muted,
                        align: TextAlign::Trailing,
                        ..Default::default()
                    },
                );
            }

            let clr_hov = cursor_pos.is_some_and(|p| ed.btn_hotkey_clear.contains(p));
            canvas.fill_rounded_rect(
                ed.btn_hotkey_clear,
                CornerRadius::uniform(8.0),
                if clr_hov {
                    Color::from_hex(0xDC2626)
                } else {
                    input_bg
                },
            );
            canvas.stroke_rounded_rect(
                ed.btn_hotkey_clear,
                CornerRadius::uniform(8.0),
                border.with_alpha(0.7),
                1.0,
            );
            canvas.draw_text(
                "清除",
                ed.btn_hotkey_clear,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.8,
                    color: if clr_hov { Color::WHITE } else { text_primary },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            canvas.draw_text(
                "常用快捷键预设（点击快速填入）",
                Rect::new(ed.hotkey_box.x, ed.hotkey_box.bottom() + 12.0, 260.0, 18.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.0,
                    weight: FontWeight::Regular,
                    color: text_muted,
                    ..Default::default()
                },
            );

            for (i, (title, vks)) in HOTKEY_PRESETS.iter().enumerate() {
                let rc = ed.hotkey_presets[i];
                let active = draft.hotkey_vks.as_slice() == *vks;
                let hov = cursor_pos.is_some_and(|p| rc.contains(p));
                canvas.fill_rounded_rect(
                    rc,
                    CornerRadius::uniform(7.5),
                    if active {
                        accent.with_alpha(0.22)
                    } else if hov {
                        border.with_alpha(0.32)
                    } else {
                        input_bg.with_alpha(0.75)
                    },
                );
                canvas.stroke_rounded_rect(
                    rc,
                    CornerRadius::uniform(7.5),
                    if active { accent } else { border.with_alpha(0.55) },
                    1.0,
                );
                canvas.draw_text(
                    title,
                    Rect::new(rc.x + 10.0, rc.y + 4.0, rc.width - 20.0, 16.0),
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 11.0,
                        weight: FontWeight::Regular,
                        color: text_primary,
                        ..Default::default()
                    },
                );
                canvas.draw_text(
                    &format_hotkey_combo(vks),
                    Rect::new(rc.x + 10.0, rc.y + 20.0, rc.width - 20.0, 14.0),
                    &TextStyle {
                        font_family: "Consolas".into(),
                        font_size: 10.0,
                        color: accent,
                        ..Default::default()
                    },
                );
            }
        }
        GestureActionKind::LaunchCommand => {
            canvas.draw_text(
                "输入可执行程序、文件夹路径或网址（支持 Ctrl+V 粘贴）",
                Rect::new(ed.cmd_input.x, ed.action_panel.y + 10.0, 440.0, 18.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.0,
                    weight: FontWeight::Regular,
                    color: text_muted,
                    ..Default::default()
                },
            );

            paint_text_input(
                canvas,
                ed.cmd_input,
                &draft.command_text,
                "例如：wt.exe、https://github.com 或 D:\\Tools",
                draft.focus == GestureEditorFocus::CommandInput,
                draft.caret_epoch,
                cursor_pos,
                input_bg,
                accent,
                border,
                text_primary,
                text_muted,
            );

            let clr_hov = cursor_pos.is_some_and(|p| ed.btn_cmd_clear.contains(p));
            canvas.fill_rounded_rect(
                ed.btn_cmd_clear,
                CornerRadius::uniform(8.0),
                if clr_hov {
                    Color::from_hex(0xDC2626)
                } else {
                    input_bg
                },
            );
            canvas.stroke_rounded_rect(
                ed.btn_cmd_clear,
                CornerRadius::uniform(8.0),
                border.with_alpha(0.7),
                1.0,
            );
            canvas.draw_text(
                "清空",
                ed.btn_cmd_clear,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.8,
                    color: if clr_hov { Color::WHITE } else { text_primary },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            canvas.draw_text(
                "常用程序 / 网址预设（点击快速填入）",
                Rect::new(ed.cmd_input.x, ed.cmd_input.bottom() + 10.0, 300.0, 18.0),
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 11.0,
                    weight: FontWeight::Regular,
                    color: text_muted,
                    ..Default::default()
                },
            );

            for (i, (title, cmd)) in COMMAND_PRESETS.iter().enumerate() {
                let rc = ed.cmd_presets[i];
                let active = draft.command_text.trim().eq_ignore_ascii_case(cmd);
                let hov = cursor_pos.is_some_and(|p| rc.contains(p));
                canvas.fill_rounded_rect(
                    rc,
                    CornerRadius::uniform(7.5),
                    if active {
                        accent.with_alpha(0.22)
                    } else if hov {
                        border.with_alpha(0.32)
                    } else {
                        input_bg.with_alpha(0.75)
                    },
                );
                canvas.stroke_rounded_rect(
                    rc,
                    CornerRadius::uniform(7.5),
                    if active { accent } else { border.with_alpha(0.55) },
                    1.0,
                );
                canvas.draw_text(
                    title,
                    Rect::new(rc.x + 10.0, rc.y + 4.0, rc.width - 20.0, 16.0),
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 11.0,
                        weight: FontWeight::Regular,
                        color: text_primary,
                        ..Default::default()
                    },
                );
                canvas.draw_text(
                    cmd,
                    Rect::new(rc.x + 10.0, rc.y + 20.0, rc.width - 20.0, 14.0),
                    &TextStyle {
                        font_family: "Consolas".into(),
                        font_size: 9.8,
                        color: text_muted,
                        ..Default::default()
                    },
                );
            }
        }
    }

    // 3. Name input + Cancel / Save footer
    canvas.draw_text(
        "手势名称（画出手势时 HUD 显示的标题，留空将自动命名）",
        Rect::new(ed.name_input.x, ed.name_input.y - 19.0, 420.0, 17.0),
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 10.8,
            weight: FontWeight::Medium,
            color: text_muted,
            ..Default::default()
        },
    );
    paint_text_input(
        canvas,
        ed.name_input,
        &draft.label,
        "输入手势显示名称...",
        draft.focus == GestureEditorFocus::NameInput,
        draft.caret_epoch,
        cursor_pos,
        input_bg,
        accent,
        border,
        text_primary,
        text_muted,
    );

    let cancel_hov = cursor_pos.is_some_and(|p| ed.btn_cancel.contains(p));
    canvas.fill_rounded_rect(
        ed.btn_cancel,
        CornerRadius::uniform(8.0),
        if cancel_hov {
            border.with_alpha(0.45)
        } else {
            row_bg
        },
    );
    canvas.stroke_rounded_rect(ed.btn_cancel, CornerRadius::uniform(8.0), border.with_alpha(0.75), 1.0);
    canvas.draw_text(
        "取消",
        ed.btn_cancel,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 12.2,
            weight: FontWeight::Medium,
            color: text_primary,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    let can_save = !draft.sequence.is_empty()
        && match draft.kind {
            GestureActionKind::Builtin => true,
            GestureActionKind::CustomHotkey => !draft.hotkey_vks.is_empty(),
            GestureActionKind::LaunchCommand => !draft.command_text.trim().is_empty(),
        };
    let save_hov = can_save && cursor_pos.is_some_and(|p| ed.btn_save.contains(p));
    canvas.fill_rounded_rect(
        ed.btn_save,
        CornerRadius::uniform(8.0),
        if !can_save {
            Color::from_hex(0x475569).with_alpha(0.45)
        } else if save_hov {
            Color::from_hex(0x0369A1)
        } else {
            Color::from_hex(0x0284C7)
        },
    );
    canvas.draw_text(
        "保存手势",
        ed.btn_save,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 12.6,
            weight: FontWeight::Regular,
            color: if can_save {
                Color::WHITE
            } else {
                Color::WHITE.with_alpha(0.55)
            },
            align: TextAlign::Center,
            ..Default::default()
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn paint_text_input(
    canvas: &mut D2DCanvas<'_>,
    rect: Rect,
    text: &str,
    placeholder: &str,
    focused: bool,
    caret_epoch: Instant,
    cursor_pos: Option<Point>,
    bg: Color,
    accent: Color,
    border: Color,
    text_primary: Color,
    text_muted: Color,
) {
    let hov = cursor_pos.is_some_and(|p| rect.contains(p));
    canvas.fill_rounded_rect(rect, CornerRadius::uniform(8.0), bg);
    canvas.stroke_rounded_rect(
        rect,
        CornerRadius::uniform(8.0),
        if focused {
            accent
        } else if hov {
            accent.with_alpha(0.6)
        } else {
            border.with_alpha(0.75)
        },
        if focused { 1.5 } else { 1.0 },
    );

    let inner = Rect::new(rect.x + 11.0, rect.y + 2.0, rect.width - 22.0, rect.height - 4.0);
    let style = TextStyle {
        font_family: "Microsoft YaHei UI".into(),
        font_size: 12.4,
        color: text_primary,
        ..Default::default()
    };

    let tw = if text.is_empty() {
        0.0
    } else {
        canvas.measure_text(text, 4096.0, &style).width
    };
    let scroll_x = if tw > inner.width - 4.0 {
        tw - (inner.width - 4.0)
    } else {
        0.0
    };

    canvas.push_clip_rect(inner);
    if text.is_empty() {
        canvas.draw_text(
            placeholder,
            inner,
            &TextStyle {
                color: text_muted.with_alpha(0.75),
                ..style.clone()
            },
        );
    } else {
        canvas.draw_text(
            text,
            Rect::new(inner.x - scroll_x, inner.y, 4096.0, inner.height),
            &style,
        );
    }
    canvas.pop_clip();

    if focused && (caret_epoch.elapsed().as_millis() / 530) % 2 == 0 {
        let cx = (inner.x + tw - scroll_x + 1.0).clamp(inner.x, inner.right() - 1.0);
        canvas.draw_line(
            Point::new(cx, rect.y + 8.0),
            Point::new(cx, rect.bottom() - 8.0),
            accent,
            1.6,
        );
    }
}

pub fn cursor_for_gestures_tab(
    area: Rect,
    cfg: &GestureConfig,
    tab: &GestureTabState,
    pos: Point,
) -> CursorIcon {
    if let Some(ref draft) = tab.editor {
        let ed = build_editor_layout(area);
        if ed.draw_pad.contains(pos) {
            return CursorIcon::Crosshair;
        }
        if ed.name_input.contains(pos)
            || (draft.kind == GestureActionKind::LaunchCommand && ed.cmd_input.contains(pos))
        {
            return CursorIcon::Text;
        }
        let clickable = ed.btn_back.contains(pos)
            || ed.dir_btns.iter().any(|r| r.contains(pos))
            || ed.btn_seq_back.contains(pos)
            || ed.btn_seq_clear.contains(pos)
            || ed.kind_tabs.iter().any(|r| r.contains(pos))
            || ed.btn_cancel.contains(pos)
            || ed.btn_save.contains(pos)
            || match draft.kind {
                GestureActionKind::Builtin => ed.builtin_cells.iter().any(|r| r.contains(pos)),
                GestureActionKind::CustomHotkey => {
                    ed.hotkey_box.contains(pos)
                        || ed.btn_hotkey_clear.contains(pos)
                        || ed.hotkey_presets.iter().any(|r| r.contains(pos))
                }
                GestureActionKind::LaunchCommand => {
                    ed.btn_cmd_clear.contains(pos)
                        || ed.cmd_presets.iter().any(|r| r.contains(pos))
                }
            };
        return if clickable {
            CursorIcon::Pointer
        } else {
            CursorIcon::Default
        };
    }

    let layout = build_list_layout(area, cfg.bindings.len(), tab.page);
    let clickable = layout.btn_add.contains(pos)
        || layout.btn_reset.contains(pos)
        || layout.swatches.iter().any(|r| r.contains(pos))
        || layout.cards.iter().any(|(_, c, _, _)| c.contains(pos))
        || layout.btn_prev.is_some_and(|r| r.contains(pos))
        || layout.btn_next.is_some_and(|r| r.contains(pos))
        || layout.page_dots.iter().any(|(_, r)| r.contains(pos));
    if clickable {
        CursorIcon::Pointer
    } else {
        CursorIcon::Default
    }
}

fn is_vk_pressed(vk: u16) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) as u16 & 0x8000) != 0 }
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(normalize_toggle_vk(vk), 0x10 | 0x11 | 0x12 | 0x5B | 0x5C)
}

fn pad_config() -> GestureConfig {
    let mut cfg = GestureConfig::default();
    cfg.activation_distance_px = 10.0;
    cfg.segment_distance_px = 24.0;
    cfg
}

pub fn handle_gestures_tab_event(
    event: &Event,
    area: Rect,
    cfg: &mut GestureConfig,
    tab: &mut GestureTabState,
) -> GestureTabOutcome {
    // Handle Mouse Wheel paging in List View
    if tab.editor.is_none() {
        if let Event::Wheel(w) = event {
            if area.contains(w.position) {
                let total_pages = cfg.bindings.len().div_ceil(GESTURES_PER_PAGE).max(1);
                if w.delta_y < 0.0 && tab.page + 1 < total_pages {
                    tab.page += 1;
                    return GestureTabOutcome::Repaint;
                } else if w.delta_y > 0.0 && tab.page > 0 {
                    tab.page -= 1;
                    return GestureTabOutcome::Repaint;
                }
            }
        }
    }

    // Editor Mode events (Mouse + Keyboard + Char + IME Composition)
    if tab.editor.is_some() {
        let ed = build_editor_layout(area);
        match event {
            Event::Mouse(m) => {
                let Some(draft) = tab.editor.as_mut() else {
                    return GestureTabOutcome::None;
                };
                match m.kind {
                    MouseEventKind::Down(MouseButton::Left | MouseButton::Right) => {
                        // Start live trajectory drawing inside pad
                        if ed.draw_pad.contains(m.position) {
                            draft.focus = GestureEditorFocus::None;
                            draft.drawing = true;
                            draft.pad_recognizer.begin(m.position);
                            draft.pad_points.clear();
                            draft.pad_points.push(m.position);
                            return GestureTabOutcome::Repaint;
                        }
                        if m.kind != MouseEventKind::Down(MouseButton::Left) {
                            return GestureTabOutcome::None;
                        }

                        if ed.btn_back.contains(m.position) || ed.btn_cancel.contains(m.position) {
                            tab.editor = None;
                            return GestureTabOutcome::Repaint;
                        }

                        // Direction buttons
                        let dirs = ['U', 'D', 'L', 'R'];
                        for (i, &ch) in dirs.iter().enumerate() {
                            if ed.dir_btns[i].contains(m.position) {
                                draft.focus = GestureEditorFocus::None;
                                draft.push_direction(ch);
                                draft.pad_points.clear();
                                return GestureTabOutcome::Repaint;
                            }
                        }
                        if ed.btn_seq_back.contains(m.position) {
                            draft.focus = GestureEditorFocus::None;
                            draft.sequence.pop();
                            draft.pad_points.clear();
                            return GestureTabOutcome::Repaint;
                        }
                        if ed.btn_seq_clear.contains(m.position) {
                            draft.focus = GestureEditorFocus::None;
                            draft.sequence.clear();
                            draft.pad_points.clear();
                            return GestureTabOutcome::Repaint;
                        }

                        // Action kind tabs
                        let kinds = [
                            GestureActionKind::Builtin,
                            GestureActionKind::CustomHotkey,
                            GestureActionKind::LaunchCommand,
                        ];
                        for (i, &k) in kinds.iter().enumerate() {
                            if ed.kind_tabs[i].contains(m.position) {
                                draft.kind = k;
                                draft.focus = if k == GestureActionKind::LaunchCommand {
                                    draft.caret_epoch = Instant::now();
                                    GestureEditorFocus::CommandInput
                                } else {
                                    GestureEditorFocus::None
                                };
                                draft.refresh_auto_label();
                                return GestureTabOutcome::Repaint;
                            }
                        }

                        // Action panel clicks
                        match draft.kind {
                            GestureActionKind::Builtin => {
                                for (i, meta) in BUILTIN_ACTIONS.iter().enumerate() {
                                    if ed.builtin_cells[i].contains(m.position) {
                                        draft.builtin_action = (meta.action)();
                                        draft.focus = GestureEditorFocus::None;
                                        draft.refresh_auto_label();
                                        return GestureTabOutcome::Repaint;
                                    }
                                }
                            }
                            GestureActionKind::CustomHotkey => {
                                if ed.hotkey_box.contains(m.position) {
                                    draft.focus = if draft.focus == GestureEditorFocus::HotkeyRecorder {
                                        GestureEditorFocus::None
                                    } else {
                                        GestureEditorFocus::HotkeyRecorder
                                    };
                                    return GestureTabOutcome::Repaint;
                                }
                                if ed.btn_hotkey_clear.contains(m.position) {
                                    draft.hotkey_vks.clear();
                                    draft.focus = GestureEditorFocus::None;
                                    draft.refresh_auto_label();
                                    return GestureTabOutcome::Repaint;
                                }
                                for (i, (title, vks)) in HOTKEY_PRESETS.iter().enumerate() {
                                    if ed.hotkey_presets[i].contains(m.position) {
                                        draft.hotkey_vks = vks.to_vec();
                                        draft.focus = GestureEditorFocus::None;
                                        if !draft.label_user_edited || draft.label.trim().is_empty() {
                                            draft.label = (*title).to_string();
                                            draft.label_user_edited = false;
                                        }
                                        return GestureTabOutcome::Repaint;
                                    }
                                }
                            }
                            GestureActionKind::LaunchCommand => {
                                if ed.cmd_input.contains(m.position) {
                                    draft.focus = GestureEditorFocus::CommandInput;
                                    draft.caret_epoch = Instant::now();
                                    return GestureTabOutcome::Repaint;
                                }
                                if ed.btn_cmd_clear.contains(m.position) {
                                    draft.command_text.clear();
                                    draft.focus = GestureEditorFocus::CommandInput;
                                    draft.caret_epoch = Instant::now();
                                    draft.refresh_auto_label();
                                    return GestureTabOutcome::Repaint;
                                }
                                for (i, (title, cmd)) in COMMAND_PRESETS.iter().enumerate() {
                                    if ed.cmd_presets[i].contains(m.position) {
                                        draft.command_text = (*cmd).to_string();
                                        draft.focus = GestureEditorFocus::None;
                                        if !draft.label_user_edited || draft.label.trim().is_empty() {
                                            draft.label = format!("打开 {title}");
                                            draft.label_user_edited = false;
                                        }
                                        return GestureTabOutcome::Repaint;
                                    }
                                }
                            }
                        }

                        // Name input focus
                        if ed.name_input.contains(m.position) {
                            draft.focus = GestureEditorFocus::NameInput;
                            draft.caret_epoch = Instant::now();
                            return GestureTabOutcome::Repaint;
                        }

                        // Save button
                        if ed.btn_save.contains(m.position) {
                            return commit_draft(cfg, tab);
                        }

                        // Clicking outside focused inputs unfocuses
                        if draft.focus != GestureEditorFocus::None && area.contains(m.position) {
                            draft.focus = GestureEditorFocus::None;
                            return GestureTabOutcome::Repaint;
                        }
                    }
                    MouseEventKind::Move => {
                        if draft.drawing {
                            if !is_vk_pressed(VK_LBUTTON.0) && !is_vk_pressed(VK_RBUTTON.0) {
                                draft.drawing = false;
                                let _ = draft.pad_recognizer.finish();
                                let code = draft.pad_recognizer.sequence_code();
                                if !code.is_empty() {
                                    draft.sequence = code.chars().take(MAX_GESTURE_STEPS).collect();
                                }
                                return GestureTabOutcome::Repaint;
                            }
                            let p = Point::new(
                                m.position.x.clamp(ed.draw_pad.x + 6.0, ed.draw_pad.right() - 6.0),
                                m.position.y.clamp(ed.draw_pad.y + 6.0, ed.draw_pad.bottom() - 6.0),
                            );
                            let pcfg = pad_config();
                            draft.pad_recognizer.push_point(p, &pcfg);
                            draft.pad_points = draft.pad_recognizer.points().to_vec();
                            let code = draft.pad_recognizer.sequence_code();
                            if !code.is_empty() {
                                draft.sequence = code.chars().take(MAX_GESTURE_STEPS).collect();
                            }
                            return GestureTabOutcome::Repaint;
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left | MouseButton::Right) => {
                        if draft.drawing {
                            draft.drawing = false;
                            let _ = draft.pad_recognizer.finish();
                            let code = draft.pad_recognizer.sequence_code();
                            if !code.is_empty() {
                                draft.sequence = code.chars().take(MAX_GESTURE_STEPS).collect();
                            }
                            return GestureTabOutcome::Repaint;
                        }
                    }
                    MouseEventKind::Leave => {
                        if draft.drawing
                            && !is_vk_pressed(VK_LBUTTON.0)
                            && !is_vk_pressed(VK_RBUTTON.0)
                        {
                            draft.drawing = false;
                            let _ = draft.pad_recognizer.finish();
                            let code = draft.pad_recognizer.sequence_code();
                            if !code.is_empty() {
                                draft.sequence = code.chars().take(MAX_GESTURE_STEPS).collect();
                            }
                            return GestureTabOutcome::Repaint;
                        }
                    }
                    _ => {}
                }
            }
            Event::Key(k) if k.is_down => {
                let Some(draft) = tab.editor.as_mut() else {
                    return GestureTabOutcome::None;
                };
                let norm_vk = normalize_toggle_vk(k.vk_code);
                match draft.focus {
                    GestureEditorFocus::HotkeyRecorder => {
                        if k.is_repeat {
                            return GestureTabOutcome::None;
                        }
                        // Ignore IME composition VK_PROCESSKEY (0xE5) & VK_PACKET (0xE7)
                        if norm_vk == 0xE5 || norm_vk == 0xE7 {
                            return GestureTabOutcome::Toast(
                                "当前处于中文输入法，请切换英文输入法后再按组合键".into(),
                            );
                        }
                        if is_modifier_vk(norm_vk) {
                            return GestureTabOutcome::Repaint;
                        }
                        let mut combo = Vec::with_capacity(4);
                        if is_vk_pressed(VK_CONTROL.0) {
                            combo.push(0x11);
                        }
                        if is_vk_pressed(VK_MENU.0) {
                            combo.push(0x12);
                        }
                        if is_vk_pressed(VK_SHIFT.0) {
                            combo.push(0x10);
                        }
                        if is_vk_pressed(VK_LWIN.0) || is_vk_pressed(VK_RWIN.0) {
                            combo.push(0x5B);
                        }
                        // Plain Esc cancels recording; Esc + modifiers (e.g. Ctrl+Shift+Esc) is recorded!
                        if norm_vk == 0x1B && combo.is_empty() {
                            draft.focus = GestureEditorFocus::None;
                            return GestureTabOutcome::Repaint;
                        }
                        combo.push(norm_vk as u16);
                        draft.hotkey_vks = combo;
                        draft.focus = GestureEditorFocus::None;
                        draft.refresh_auto_label();
                        return GestureTabOutcome::Repaint;
                    }
                    GestureEditorFocus::NameInput | GestureEditorFocus::CommandInput => {
                        let is_name = draft.focus == GestureEditorFocus::NameInput;
                        let ctrl = is_vk_pressed(VK_CONTROL.0);
                        if norm_vk == 0x1B {
                            draft.focus = GestureEditorFocus::None;
                            return GestureTabOutcome::Repaint;
                        }
                        if norm_vk == 0x0D {
                            return commit_draft(cfg, tab);
                        }
                        if norm_vk == 0x08 {
                            // Backspace (Ctrl+Backspace clears field)
                            let target = if is_name {
                                draft.label_user_edited = true;
                                &mut draft.label
                            } else {
                                &mut draft.command_text
                            };
                            if ctrl {
                                target.clear();
                            } else {
                                target.pop();
                            }
                            if !is_name {
                                draft.refresh_auto_label();
                            }
                            draft.caret_epoch = Instant::now();
                            return GestureTabOutcome::Repaint;
                        }
                        if ctrl && norm_vk == 0x56 {
                            // Ctrl+V paste (strip control chars including NUL and honor field length cap)
                            if let Ok(Some(clip)) = get_clipboard_text() {
                                let (max_len, cur_len) = if is_name {
                                    (32usize, draft.label.chars().count())
                                } else {
                                    (260usize, draft.command_text.chars().count())
                                };
                                let rem = max_len.saturating_sub(cur_len);
                                let clean: String = clip
                                    .chars()
                                    .filter(|c| !c.is_control())
                                    .take(rem)
                                    .collect();
                                if !clean.is_empty() {
                                    if is_name {
                                        draft.label.push_str(&clean);
                                        draft.label_user_edited = true;
                                    } else {
                                        draft.command_text.push_str(&clean);
                                        draft.refresh_auto_label();
                                    }
                                    draft.caret_epoch = Instant::now();
                                    return GestureTabOutcome::Repaint;
                                }
                            }
                        }
                    }
                    GestureEditorFocus::None => {
                        if norm_vk == 0x1B {
                            tab.editor = None;
                            return GestureTabOutcome::Repaint;
                        }
                    }
                }
            }
            Event::Char(ch) => {
                let Some(draft) = tab.editor.as_mut() else {
                    return GestureTabOutcome::None;
                };
                if matches!(
                    draft.focus,
                    GestureEditorFocus::NameInput | GestureEditorFocus::CommandInput
                ) && !ch.ch.is_control()
                {
                    if draft.focus == GestureEditorFocus::NameInput {
                        if draft.label.chars().count() < 32 {
                            draft.label.push(ch.ch);
                            draft.label_user_edited = true;
                            draft.caret_epoch = Instant::now();
                        }
                    } else if draft.command_text.chars().count() < 260 {
                        draft.command_text.push(ch.ch);
                        draft.refresh_auto_label();
                        draft.caret_epoch = Instant::now();
                    }
                    return GestureTabOutcome::Repaint;
                }
            }
            Event::Composition(comp) if comp.committed && !comp.text.is_empty() => {
                let Some(draft) = tab.editor.as_mut() else {
                    return GestureTabOutcome::None;
                };
                if draft.focus == GestureEditorFocus::NameInput {
                    let rem = 32usize.saturating_sub(draft.label.chars().count());
                    let clean: String = comp.text.chars().filter(|c| !c.is_control()).take(rem).collect();
                    if !clean.is_empty() {
                        draft.label.push_str(&clean);
                        draft.label_user_edited = true;
                        draft.caret_epoch = Instant::now();
                        return GestureTabOutcome::Repaint;
                    }
                } else if draft.focus == GestureEditorFocus::CommandInput {
                    let rem = 260usize.saturating_sub(draft.command_text.chars().count());
                    let clean: String = comp.text.chars().filter(|c| !c.is_control()).take(rem).collect();
                    if !clean.is_empty() {
                        draft.command_text.push_str(&clean);
                        draft.refresh_auto_label();
                        draft.caret_epoch = Instant::now();
                        return GestureTabOutcome::Repaint;
                    }
                }
            }
            _ => {}
        }
        return GestureTabOutcome::None;
    }

    // List View mouse clicks
    if let Event::Mouse(m) = event {
        if m.kind != MouseEventKind::Down(MouseButton::Left) {
            return GestureTabOutcome::None;
        }
        let layout = build_list_layout(area, cfg.bindings.len(), tab.page);

        // Trail color swatches
        for (i, (hex, name)) in TRAIL_COLOR_SWATCHES.iter().enumerate() {
            if layout.swatches[i].contains(m.position) {
                cfg.trail_color_hex = *hex;
                return GestureTabOutcome::ConfigChanged(format!("手势轨迹颜色已设为: {name}"));
            }
        }

        // + Add new custom gesture
        if layout.btn_add.contains(m.position) {
            tab.editor = Some(GestureEditorDraft::new_empty());
            return GestureTabOutcome::Repaint;
        }

        // Reset defaults
        if layout.btn_reset.contains(m.position) {
            cfg.bindings = GestureConfig::default().bindings;
            tab.page = 0;
            return GestureTabOutcome::ConfigChanged("已恢复默认 12 条鼠标手势".into());
        }

        // Pagination (Prev / Next / Page Dots)
        if let Some(prev_r) = layout.btn_prev {
            if prev_r.contains(m.position) && tab.page > 0 {
                tab.page -= 1;
                return GestureTabOutcome::Repaint;
            }
        }
        if let Some(next_r) = layout.btn_next {
            if next_r.contains(m.position) && tab.page + 1 < layout.total_pages {
                tab.page += 1;
                return GestureTabOutcome::Repaint;
            }
        }
        for (p_idx, dot_r) in layout.page_dots {
            if dot_r.contains(m.position) && tab.page != p_idx {
                tab.page = p_idx;
                return GestureTabOutcome::Repaint;
            }
        }

        // Card edit / delete
        for (idx, card, btn_edit, btn_del) in layout.cards {
            if btn_del.contains(m.position) {
                if idx < cfg.bindings.len() {
                    let removed = cfg.bindings.remove(idx);
                    let total_pages = cfg.bindings.len().div_ceil(GESTURES_PER_PAGE).max(1);
                    if tab.page >= total_pages {
                        tab.page = total_pages - 1;
                    }
                    return GestureTabOutcome::ConfigChanged(format!(
                        "已删除手势 {} ({})",
                        format_gesture_arrows(&removed.sequence),
                        removed.label
                    ));
                }
            } else if btn_edit.contains(m.position) || card.contains(m.position) {
                if let Some(binding) = cfg.bindings.get(idx) {
                    tab.editor = Some(GestureEditorDraft::from_binding(idx, binding));
                    return GestureTabOutcome::Repaint;
                }
            }
        }
    }

    GestureTabOutcome::None
}

fn commit_draft(cfg: &mut GestureConfig, tab: &mut GestureTabState) -> GestureTabOutcome {
    let Some(draft) = tab.editor.as_ref() else {
        return GestureTabOutcome::None;
    };
    if draft.sequence.is_empty() {
        return GestureTabOutcome::Toast("请先绘制手势轨迹或点击方向按钮".into());
    }
    let action = draft.current_action();
    match &action {
        ActionId::CustomHotkey { vks } if vks.is_empty() => {
            return GestureTabOutcome::Toast("请先录制要触发的快捷键组合".into());
        }
        ActionId::LaunchCommand { command } if command.trim().is_empty() => {
            return GestureTabOutcome::Toast("请输入要启动的程序路径或网址".into());
        }
        _ => {}
    }

    let label = if draft.label.trim().is_empty() {
        action_default_label(&action)
    } else {
        draft.label.trim().to_string()
    };
    let sequence = draft.sequence.trim().to_ascii_uppercase();
    let arrows = format_gesture_arrows(&sequence);
    let new_binding = GestureBinding {
        sequence: sequence.clone(),
        label: label.clone(),
        action,
    };

    let editing_idx = draft.editing_index;
    if let Some(idx) = editing_idx {
        // Remove ALL other duplicate sequences before updating in-place
        let mut target_idx = idx;
        let mut i = 0;
        while i < cfg.bindings.len() {
            if i != target_idx && cfg.bindings[i].sequence.eq_ignore_ascii_case(&sequence) {
                cfg.bindings.remove(i);
                if i < target_idx {
                    target_idx -= 1;
                }
            } else {
                i += 1;
            }
        }
        if target_idx < cfg.bindings.len() {
            cfg.bindings[target_idx] = new_binding;
            tab.page = target_idx / GESTURES_PER_PAGE;
        } else {
            cfg.bindings.push(new_binding);
            tab.page = (cfg.bindings.len() - 1) / GESTURES_PER_PAGE;
        }
    } else if let Some(first_dup) = cfg
        .bindings
        .iter()
        .position(|b| b.sequence.eq_ignore_ascii_case(&sequence))
    {
        cfg.bindings[first_dup] = new_binding;
        let mut i = first_dup + 1;
        while i < cfg.bindings.len() {
            if cfg.bindings[i].sequence.eq_ignore_ascii_case(&sequence) {
                cfg.bindings.remove(i);
            } else {
                i += 1;
            }
        }
        tab.page = first_dup / GESTURES_PER_PAGE;
    } else {
        cfg.bindings.push(new_binding);
        tab.page = (cfg.bindings.len() - 1) / GESTURES_PER_PAGE;
    }

    tab.editor = None;
    GestureTabOutcome::ConfigChanged(format!("已保存手势 {arrows} → {label}"))
}
