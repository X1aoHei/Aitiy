use std::time::{SystemTime, UNIX_EPOCH};

use aitiy_screenshot::{
    ClipboardEntryKind, ClipboardHistoryStore, HistoryKind, HistoryStore,
};
use zui_backend_win32::D2DCanvas;
use zui_core::{Color, CornerRadius, Point, Rect};
use zui_render::{CanvasBackend, FontWeight, TextAlign, TextStyle};
use zui_widgets::{paint_icon, IconKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryCategory {
    All,
    Screenshot,
    LongScreenshot,
    Pin,
    Clipboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryItemSource {
    Capture(u64),
    Clipboard(u64),
}

#[derive(Debug, Clone)]
pub struct UnifiedItem {
    pub source: HistoryItemSource,
    pub created_at_secs: u64,
    pub pinned: bool,
    pub is_text: bool,
    pub header_meta: String,
    pub tag_label: &'static str,
    pub text_preview: Option<String>,
}

pub struct HistoryCardLayout {
    pub item: UnifiedItem,
    pub card: Rect,
    pub body: Rect,
    pub btn_copy: Rect,
    pub btn_star_or_pin: Rect,
    pub btn_del: Rect,
    pub btn_plus: Rect,
    pub btn_rack: Rect,
}

pub struct UnifiedHistoryLayout {
    pub pill_bar: Rect,
    pub cats: [(Rect, &'static str, HistoryCategory); 5],
    pub btn_filter_pinned: Rect,
    pub btn_prev: Rect,
    pub page_label: Rect,
    pub btn_next: Rect,
    pub btn_clear: Rect,
    pub count_label: Rect,
    pub page: usize,
    pub total_pages: usize,
    pub total_items: usize,
    pub cards: Vec<HistoryCardLayout>,
}

pub enum HistoryClickAction {
    SwitchCategory(HistoryCategory),
    TogglePinnedFilter,
    PrevPage,
    NextPage,
    ClearCurrent,
    Copy(HistoryItemSource),
    PinToScreen(HistoryItemSource),
    ToggleStar(HistoryItemSource),
    ShowQr(HistoryItemSource),
    HangOnRack(HistoryItemSource),
    Delete(HistoryItemSource),
}

pub struct HistoryPalette {
    pub dark: bool,
    pub card_bg: Color,
    pub card_border: Color,
    pub inner_bg: Color,
    pub pill_track_bg: Color,
    pub pill_active_bg: Color,
    pub pill_active_fg: Color,
    pub tag_bg: Color,
    pub text_primary: Color,
    pub text_muted: Color,
}

impl HistoryPalette {
    pub fn for_theme(dark: bool) -> Self {
        if dark {
            Self {
                dark: true,
                card_bg: Color::from_hex(0x0F172A).with_alpha(0.86),
                card_border: Color::from_hex(0x334155),
                inner_bg: Color::from_hex(0x1E293B).with_alpha(0.75),
                pill_track_bg: Color::from_hex(0x0F172A),
                pill_active_bg: Color::from_hex(0xF8FAFC),
                pill_active_fg: Color::from_hex(0x0F172A),
                tag_bg: Color::from_hex(0x1E293B),
                text_primary: Color::from_hex(0xF8FAFC),
                text_muted: Color::from_hex(0x94A3B8),
            }
        } else {
            // Crisp clean white & soft gray palette matching the reference screenshot!
            Self {
                dark: false,
                card_bg: Color::WHITE,
                card_border: Color::from_hex(0xE5E7EB),
                inner_bg: Color::from_hex(0xF3F4F6),
                pill_track_bg: Color::from_hex(0xF3F4F6),
                pill_active_bg: Color::from_hex(0x111827),
                pill_active_fg: Color::WHITE,
                tag_bg: Color::from_hex(0xF3F4F6),
                text_primary: Color::from_hex(0x111827),
                text_muted: Color::from_hex(0x6B7280),
            }
        }
    }
}

pub fn collect_unified_items(
    captures: &HistoryStore,
    clipboard: &ClipboardHistoryStore,
    category: HistoryCategory,
    only_pinned: bool,
) -> Vec<UnifiedItem> {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut items = Vec::new();

    if matches!(
        category,
        HistoryCategory::All
            | HistoryCategory::Screenshot
            | HistoryCategory::LongScreenshot
            | HistoryCategory::Pin
    ) && !only_pinned
    {
        for e in captures.entries() {
            let matches_cat = match category {
                HistoryCategory::All => true,
                HistoryCategory::Screenshot => e.kind == HistoryKind::Screenshot,
                HistoryCategory::LongScreenshot => e.kind == HistoryKind::LongScreenshot,
                HistoryCategory::Pin => e.kind == HistoryKind::Pin,
                HistoryCategory::Clipboard => false,
            };
            if !matches_cat {
                continue;
            }
            items.push(UnifiedItem {
                source: HistoryItemSource::Capture(e.id),
                created_at_secs: e.created_at_secs,
                pinned: false,
                is_text: false,
                header_meta: format!("{} · {}×{}", e.display_time(now_secs), e.width, e.height),
                tag_label: e.kind.label(),
                text_preview: None,
            });
        }
    }

    if matches!(category, HistoryCategory::All | HistoryCategory::Clipboard) {
        for e in clipboard.entries() {
            if only_pinned && !e.pinned {
                continue;
            }
            match &e.kind {
                ClipboardEntryKind::Text { preview, .. } => {
                    items.push(UnifiedItem {
                        source: HistoryItemSource::Clipboard(e.id),
                        created_at_secs: e.created_at_secs,
                        pinned: e.pinned,
                        is_text: true,
                        header_meta: e.display_time(now_secs),
                        tag_label: "文字",
                        text_preview: Some(preview.clone()),
                    });
                }
                ClipboardEntryKind::Image { width, height, .. } => {
                    items.push(UnifiedItem {
                        source: HistoryItemSource::Clipboard(e.id),
                        created_at_secs: e.created_at_secs,
                        pinned: e.pinned,
                        is_text: false,
                        header_meta: format!("{} · {}×{}", e.display_time(now_secs), width, height),
                        tag_label: "图片",
                        text_preview: None,
                    });
                }
            }
        }
    }

    items.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.created_at_secs.cmp(&a.created_at_secs))
    });
    items
}

pub fn build_unified_layout(
    area: Rect,
    items: &[UnifiedItem],
    requested_page: usize,
) -> UnifiedHistoryLayout {
    const PER_PAGE: usize = 9; // 3 cols x 3 rows matching reference grid
    let total_items = items.len();
    let total_pages = total_items.div_ceil(PER_PAGE).max(1);
    let page = requested_page.min(total_pages - 1);

    // Top segmented pill bar + right funnel filter button
    let bar_y = area.y + 48.0;
    let bar_h = 34.0;
    let filter_s = 34.0;
    let btn_filter_pinned = Rect::new(area.right() - 14.0 - filter_s, bar_y, filter_s, bar_h);
    let pill_bar = Rect::new(
        area.x + 14.0,
        bar_y,
        (btn_filter_pinned.x - (area.x + 14.0) - 10.0).max(200.0),
        bar_h,
    );
    let seg_w = (pill_bar.width - 6.0) / 5.0;
    let sy = pill_bar.y + 3.0;
    let sh = pill_bar.height - 6.0;
    let cats = [
        (
            Rect::new(pill_bar.x + 3.0, sy, seg_w, sh),
            "全部",
            HistoryCategory::All,
        ),
        (
            Rect::new(pill_bar.x + 3.0 + seg_w, sy, seg_w, sh),
            "截图",
            HistoryCategory::Screenshot,
        ),
        (
            Rect::new(pill_bar.x + 3.0 + seg_w * 2.0, sy, seg_w, sh),
            "长截图",
            HistoryCategory::LongScreenshot,
        ),
        (
            Rect::new(pill_bar.x + 3.0 + seg_w * 3.0, sy, seg_w, sh),
            "贴图",
            HistoryCategory::Pin,
        ),
        (
            Rect::new(pill_bar.x + 3.0 + seg_w * 4.0, sy, seg_w, sh),
            "剪切板",
            HistoryCategory::Clipboard,
        ),
    ];

    // 3x3 card grid
    let cols = 3usize;
    let gap = 10.0;
    let grid_x = area.x + 14.0;
    let grid_y = bar_y + bar_h + 12.0;
    let cell_w = ((area.width - 28.0 - gap * (cols as f32 - 1.0)) / cols as f32).max(120.0);
    let cell_h = 144.0;

    let start = page * PER_PAGE;
    let end = (start + PER_PAGE).min(total_items);
    let mut cards = Vec::with_capacity(end - start);

    for (slot, item) in items[start..end].iter().enumerate() {
        let col = slot % cols;
        let row = slot / cols;
        let cx = grid_x + col as f32 * (cell_w + gap);
        let cy = grid_y + row as f32 * (cell_h + gap);
        let card = Rect::new(cx, cy, cell_w, cell_h);
        let body = Rect::new(cx + 8.0, cy + 30.0, cell_w - 16.0, 82.0);

        // 3 floating circular hover buttons (26x26) at bottom-right inside `body`
        let circ = 26.0;
        let cgap = 6.0;
        let cy_btn = body.bottom() - circ - 6.0;
        let btn_del = Rect::new(body.right() - 6.0 - circ, cy_btn, circ, circ);
        let btn_star_or_pin = Rect::new(btn_del.x - cgap - circ, cy_btn, circ, circ);
        let btn_copy = Rect::new(btn_star_or_pin.x - cgap - circ, cy_btn, circ, circ);

        let tag_w = if item.tag_label.chars().count() >= 3 {
            46.0
        } else {
            38.0
        };
        let btn_plus = Rect::new(cx + 8.0 + tag_w + 6.0, cy + 118.0, 20.0, 19.0);
        let btn_rack = Rect::new(card.right() - 8.0 - 44.0, cy + 118.0, 44.0, 19.0);

        cards.push(HistoryCardLayout {
            item: item.clone(),
            card,
            body,
            btn_copy,
            btn_star_or_pin,
            btn_del,
            btn_plus,
            btn_rack,
        });
    }

    // Bottom footer bar (matching reference bottom bar: outline pills + red Clear + right count)
    let foot_y = area.bottom() - 42.0;
    let foot_h = 30.0;
    let btn_prev = Rect::new(area.x + 14.0, foot_y, 62.0, foot_h);
    let page_label = Rect::new(btn_prev.right() + 4.0, foot_y, 44.0, foot_h);
    let btn_next = Rect::new(page_label.right() + 4.0, foot_y, 62.0, foot_h);
    let btn_clear = Rect::new(btn_next.right() + 10.0, foot_y, 102.0, foot_h);
    let count_label = Rect::new(area.right() - 150.0, foot_y, 136.0, foot_h);

    UnifiedHistoryLayout {
        pill_bar,
        cats,
        btn_filter_pinned,
        btn_prev,
        page_label,
        btn_next,
        btn_clear,
        count_label,
        page,
        total_pages,
        total_items,
        cards,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint_unified_history(
    canvas: &mut D2DCanvas<'_>,
    area: Rect,
    layout: &UnifiedHistoryLayout,
    category: HistoryCategory,
    only_pinned: bool,
    cursor_pos: Option<Point>,
    captures: &mut HistoryStore,
    clipboard: &mut ClipboardHistoryStore,
    dark: bool,
) {
    let pal = HistoryPalette::for_theme(dark);

    // 1. Top segmented category pill bar
    canvas.fill_rounded_rect(
        layout.pill_bar,
        CornerRadius::uniform(10.0),
        pal.pill_track_bg,
    );
    if pal.dark {
        canvas.stroke_rounded_rect(
            layout.pill_bar,
            CornerRadius::uniform(10.0),
            pal.card_border.with_alpha(0.6),
            1.0,
        );
    }
    for (rect, lbl, cat) in layout.cats {
        let active = cat == category;
        let hovered = cursor_pos.is_some_and(|p| rect.contains(p));
        if active {
            canvas.fill_rounded_rect(rect, CornerRadius::uniform(8.0), pal.pill_active_bg);
        } else if hovered {
            canvas.fill_rounded_rect(
                rect,
                CornerRadius::uniform(8.0),
                pal.card_border.with_alpha(0.35),
            );
        }
        canvas.draw_text(
            lbl,
            rect,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.2,
                weight: if active {
                    FontWeight::SemiBold
                } else {
                    FontWeight::Medium
                },
                color: if active {
                    pal.pill_active_fg
                } else {
                    pal.text_primary
                },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    // Top-right funnel filter button (toggles Pinned-only filter)
    let filter_hover = cursor_pos.is_some_and(|p| layout.btn_filter_pinned.contains(p));
    canvas.fill_rounded_rect(
        layout.btn_filter_pinned,
        CornerRadius::uniform(9.0),
        if only_pinned {
            Color::from_hex(0xF59E0B).with_alpha(0.22)
        } else if filter_hover {
            pal.inner_bg
        } else {
            pal.card_bg
        },
    );
    canvas.stroke_rounded_rect(
        layout.btn_filter_pinned,
        CornerRadius::uniform(9.0),
        if only_pinned {
            Color::from_hex(0xF59E0B)
        } else {
            pal.card_border
        },
        1.0,
    );
    paint_icon(
        canvas,
        IconKind::Filter,
        Rect::new(
            layout.btn_filter_pinned.x + 9.0,
            layout.btn_filter_pinned.y + 9.0,
            16.0,
            16.0,
        ),
        if only_pinned {
            Color::from_hex(0xF59E0B)
        } else {
            pal.text_muted
        },
    );

    // 2. Empty state OR 3x3 card grid
    if layout.cards.is_empty() {
        let empty = Rect::new(area.x + 24.0, area.y + 200.0, area.width - 48.0, 110.0);
        paint_icon(
            canvas,
            IconKind::Copy,
            Rect::new(empty.x + (empty.width - 36.0) * 0.5, empty.y, 36.0, 36.0),
            pal.text_muted.with_alpha(0.55),
        );
        canvas.draw_text(
            if only_pinned {
                "暂无已固定的历史条目\n鼠标悬停在剪贴板卡片上点击星标即可固定"
            } else {
                "暂无历史记录\n按 Ctrl+Alt+A 截图/长图/贴图，或任意复制内容自动收录"
            },
            Rect::new(empty.x, empty.y + 46.0, empty.width, 50.0),
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 12.5,
                color: pal.text_muted,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    } else {
        for c in &layout.cards {
            let card_hovered = cursor_pos.is_some_and(|p| c.card.contains(p));
            canvas.fill_rounded_rect(c.card, CornerRadius::uniform(12.0), pal.card_bg);
            canvas.stroke_rounded_rect(
                c.card,
                CornerRadius::uniform(12.0),
                if c.item.pinned {
                    Color::from_hex(0xF59E0B).with_alpha(0.75)
                } else if card_hovered {
                    Color::from_hex(0x38BDF8).with_alpha(0.8)
                } else {
                    pal.card_border
                },
                if card_hovered || c.item.pinned { 1.3 } else { 1.0 },
            );

            // Header: small icon + time & resolution
            let hdr_icon = if c.item.is_text {
                IconKind::Ocr
            } else if c.item.tag_label == "贴图" {
                IconKind::Pin
            } else {
                IconKind::Image
            };
            paint_icon(
                canvas,
                hdr_icon,
                Rect::new(c.card.x + 10.0, c.card.y + 9.0, 13.0, 13.0),
                pal.text_muted,
            );
            canvas.draw_text(
                &c.item.header_meta,
                Rect::new(c.card.x + 28.0, c.card.y + 6.0, c.card.width - 36.0, 19.0),
                &TextStyle {
                    font_family: "Segoe UI".into(),
                    font_size: 11.0,
                    color: pal.text_muted,
                    ..Default::default()
                },
            );

            // Soft tinted content body box
            canvas.fill_rounded_rect(c.body, CornerRadius::uniform(8.0), pal.inner_bg);
            if let Some(ref preview) = c.item.text_preview {
                canvas.draw_text(
                    preview,
                    Rect::new(
                        c.body.x + 8.0,
                        c.body.y + 7.0,
                        (c.body.width - 16.0).max(20.0),
                        (c.body.height - 14.0).max(20.0),
                    ),
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 11.5,
                        color: pal.text_primary,
                        top_aligned: true,
                        ..Default::default()
                    },
                );
            } else {
                let thumb_opt = match c.item.source {
                    HistoryItemSource::Capture(id) => captures.ensure_thumbnail(id),
                    HistoryItemSource::Clipboard(id) => clipboard.ensure_thumbnail(id),
                };
                if let Some(thumb) = thumb_opt {
                    if thumb.width > 0 && thumb.height > 0 {
                        let pad = 4.0;
                        let max_w = (c.body.width - pad * 2.0).max(1.0);
                        let max_h = (c.body.height - pad * 2.0).max(1.0);
                        let sc = (max_w / thumb.width as f32).min(max_h / thumb.height as f32);
                        let dw = (thumb.width as f32 * sc).max(1.0);
                        let dh = (thumb.height as f32 * sc).max(1.0);
                        let dst = Rect::new(
                            c.body.x + (c.body.width - dw) * 0.5,
                            c.body.y + (c.body.height - dh) * 0.5,
                            dw,
                            dh,
                        );
                        canvas.draw_image_bgra(&thumb.bgra, thumb.width, thumb.height, dst, 1.0);
                    }
                }
            }

            // Floating translucent dark circular action buttons on hover (exact reference detail!)
            if card_hovered {
                let mid_icon = match c.item.source {
                    HistoryItemSource::Clipboard(_) => IconKind::Star,
                    HistoryItemSource::Capture(_) => IconKind::Pin,
                };
                for (btn_rect, ic, active_accent) in [
                    (c.btn_copy, IconKind::Copy, None),
                    (
                        c.btn_star_or_pin,
                        mid_icon,
                        if c.item.pinned {
                            Some(Color::from_hex(0xF59E0B))
                        } else {
                            None
                        },
                    ),
                    (c.btn_del, IconKind::Trash, None),
                ] {
                    let b_hov = cursor_pos.is_some_and(|p| btn_rect.contains(p));
                    let center = Point::new(
                        btn_rect.x + btn_rect.width * 0.5,
                        btn_rect.y + btn_rect.height * 0.5,
                    );
                    let bg_col = if b_hov && ic == IconKind::Trash {
                        Color::from_hex(0xEF4444).with_alpha(0.92)
                    } else if let Some(acc) = active_accent {
                        acc.with_alpha(0.90)
                    } else if b_hov {
                        Color::from_hex(0x111827).with_alpha(0.92)
                    } else {
                        Color::from_hex(0x1F2937).with_alpha(0.70)
                    };
                    canvas.fill_circle(center, btn_rect.width * 0.5, bg_col);
                    paint_icon(
                        canvas,
                        ic,
                        Rect::new(btn_rect.x + 6.0, btn_rect.y + 6.0, 14.0, 14.0),
                        Color::WHITE,
                    );
                }
            }

            // Bottom tag chip(s) + compact `+` quick-action button
            let tag_w = if c.item.tag_label.chars().count() >= 3 {
                46.0
            } else {
                38.0
            };
            let tag_rect = Rect::new(c.card.x + 8.0, c.card.y + 118.0, tag_w, 19.0);
            canvas.fill_rounded_rect(tag_rect, CornerRadius::uniform(5.0), pal.tag_bg);
            canvas.draw_text(
                c.item.tag_label,
                tag_rect,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 10.0,
                    color: pal.text_muted,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            let plus_hov = cursor_pos.is_some_and(|p| c.btn_plus.contains(p));
            canvas.fill_rounded_rect(
                c.btn_plus,
                CornerRadius::uniform(5.0),
                if plus_hov {
                    Color::from_hex(0x0284C7).with_alpha(0.22)
                } else {
                    pal.tag_bg
                },
            );
            paint_icon(
                canvas,
                IconKind::Plus,
                Rect::new(c.btn_plus.x + 5.0, c.btn_plus.y + 4.5, 10.0, 10.0),
                if plus_hov {
                    Color::from_hex(0x0284C7)
                } else {
                    pal.text_muted
                },
            );

            if c.item.pinned {
                let p_rect = Rect::new(c.btn_plus.right() + 6.0, c.card.y + 118.0, 42.0, 19.0);
                canvas.fill_rounded_rect(
                    p_rect,
                    CornerRadius::uniform(5.0),
                    Color::from_hex(0xF59E0B).with_alpha(0.18),
                );
                canvas.draw_text(
                    "已固定",
                    p_rect,
                    &TextStyle {
                        font_family: "Microsoft YaHei UI".into(),
                        font_size: 9.6,
                        weight: FontWeight::SemiBold,
                        color: Color::from_hex(0xD97706),
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }

            // Bottom-right "晾起来" pill button (mirrors SnowAir Rack Basket -> hang back to clothesline)
            let rack_hov = cursor_pos.is_some_and(|p| c.btn_rack.contains(p));
            canvas.fill_rounded_rect(
                c.btn_rack,
                CornerRadius::uniform(5.0),
                if rack_hov {
                    Color::from_hex(0x0284C7)
                } else {
                    Color::from_hex(0x0284C7).with_alpha(0.12)
                },
            );
            canvas.draw_text(
                "晾起来",
                c.btn_rack,
                &TextStyle {
                    font_family: "Microsoft YaHei UI".into(),
                    font_size: 9.6,
                    weight: FontWeight::SemiBold,
                    color: if rack_hov {
                        Color::WHITE
                    } else {
                        Color::from_hex(0x0284C7)
                    },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
        }
    }

    // 3. Bottom Footer Bar
    for (rect, lbl, enabled) in [
        (layout.btn_prev, "上一页", layout.page > 0),
        (
            layout.btn_next,
            "下一页",
            layout.page + 1 < layout.total_pages,
        ),
    ] {
        let hov = enabled && cursor_pos.is_some_and(|p| rect.contains(p));
        canvas.fill_rounded_rect(
            rect,
            CornerRadius::uniform(8.0),
            if hov { pal.inner_bg } else { pal.card_bg },
        );
        canvas.stroke_rounded_rect(
            rect,
            CornerRadius::uniform(8.0),
            pal.card_border.with_alpha(if enabled { 1.0 } else { 0.45 }),
            1.0,
        );
        canvas.draw_text(
            lbl,
            rect,
            &TextStyle {
                font_family: "Microsoft YaHei UI".into(),
                font_size: 11.5,
                color: if enabled {
                    pal.text_primary
                } else {
                    pal.text_muted.with_alpha(0.45)
                },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    canvas.draw_text(
        &format!("{}/{}", layout.page + 1, layout.total_pages),
        layout.page_label,
        &TextStyle {
            font_family: "Consolas".into(),
            font_size: 11.2,
            color: pal.text_muted,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    // Vivid solid red Clear button matching reference `清空剪切板`!
    let clear_hov = cursor_pos.is_some_and(|p| layout.btn_clear.contains(p));
    let clear_lbl = match category {
        HistoryCategory::Clipboard => "清空剪切板",
        HistoryCategory::All => "清空全部历史",
        _ => "清空截图历史",
    };
    canvas.fill_rounded_rect(
        layout.btn_clear,
        CornerRadius::uniform(8.0),
        if clear_hov {
            Color::from_hex(0xDC2626)
        } else {
            Color::from_hex(0xEF4444)
        },
    );
    canvas.draw_text(
        clear_lbl,
        layout.btn_clear,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 12.0,
            weight: FontWeight::SemiBold,
            color: Color::WHITE,
            align: TextAlign::Center,
            ..Default::default()
        },
    );

    canvas.draw_text(
        &format!("历史条目: {}", layout.total_items),
        layout.count_label,
        &TextStyle {
            font_family: "Microsoft YaHei UI".into(),
            font_size: 12.0,
            color: pal.text_muted,
            align: TextAlign::Trailing,
            ..Default::default()
        },
    );
}

pub fn hit_test_unified_history(
    layout: &UnifiedHistoryLayout,
    pos: Point,
) -> Option<HistoryClickAction> {
    for (rect, _, cat) in layout.cats {
        if rect.contains(pos) {
            return Some(HistoryClickAction::SwitchCategory(cat));
        }
    }
    if layout.btn_filter_pinned.contains(pos) {
        return Some(HistoryClickAction::TogglePinnedFilter);
    }
    if layout.btn_prev.contains(pos) && layout.page > 0 {
        return Some(HistoryClickAction::PrevPage);
    }
    if layout.btn_next.contains(pos) && layout.page + 1 < layout.total_pages {
        return Some(HistoryClickAction::NextPage);
    }
    if layout.btn_clear.contains(pos) {
        return Some(HistoryClickAction::ClearCurrent);
    }
    for c in &layout.cards {
        if c.btn_del.contains(pos) {
            return Some(HistoryClickAction::Delete(c.item.source));
        }
        if c.btn_copy.contains(pos) {
            return Some(HistoryClickAction::Copy(c.item.source));
        }
        if c.btn_star_or_pin.contains(pos) {
            return match c.item.source {
                HistoryItemSource::Clipboard(_) => {
                    Some(HistoryClickAction::ToggleStar(c.item.source))
                }
                HistoryItemSource::Capture(_) => {
                    Some(HistoryClickAction::PinToScreen(c.item.source))
                }
            };
        }
        if c.btn_rack.contains(pos) {
            return Some(HistoryClickAction::HangOnRack(c.item.source));
        }
        if c.btn_plus.contains(pos) {
            return if c.item.is_text {
                Some(HistoryClickAction::ShowQr(c.item.source))
            } else {
                Some(HistoryClickAction::PinToScreen(c.item.source))
            };
        }
        if c.body.contains(pos) {
            // Clicking the card body directly copies text or pins image!
            return if c.item.is_text {
                Some(HistoryClickAction::Copy(c.item.source))
            } else {
                Some(HistoryClickAction::PinToScreen(c.item.source))
            };
        }
    }
    None
}
