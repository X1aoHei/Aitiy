# DESIGN.md — Bean-RS

> The shared source of interface values for Bean-RS (Windows Direct2D / DirectComposition desktop app).
> Read this whole file before UI work. Use values by role/token name from `crates/aitiy-app/src/theme.rs`.
> Add any missing role here and in `theme.rs` together; do not introduce undocumented hex/size/radius literals.

Updated: 2026-12-30

## Direction

- **Concept:** A crisp, mainstream Windows desktop workstation (Fluent / macOS aesthetic) — clean white/slate surfaces paired with decisive Tech Blue (`#2563EB`) indicators so controls stay instantly recognizable and effortless to scan all day.
- **Qualities:** Crisp clarity, mainstream familiarity, zero-idle overhead.
- **Avoid:** Saturated multi-color accent clashes (cyan + neon green + bright purple on one panel), duplicate status indicators, unlabelled icon-only controls.
- **Motion:** Crisp, minimal, and strictly on-demand (0 Hz timer wakeups when idle). Interactive transitions: `140ms` smoothstep on `Switch` thumbs, `180ms` cubic ease-out on the Settings Slide-Over Drawer, and `1px` inward tactile press compression on `Button`.
- **Keyboard & Recovery:** Full `Tab` / `Shift+Tab` keyboard focus navigation with a 2 DIP `theme::paint_focus_ring` (`>= 6:1` contrast) across primary controls and tabs; `Enter`/`Space` activates the focused control; `Esc` closes the drawer; destructive History clear requires an inline two-step confirmation (`4s` window).
- **Signature details:** Unified Tech Blue (`#2563EB`) active pills and crisp 1px hairline separation; optional pool effects: none.

## Code tokens

| Platform | File | Naming |
| --- | --- | --- |
| Windows Desktop (Rust / D2D) | `crates/aitiy-app/src/theme.rs` | `ThemeTokens::for_mode(dark)`, `ThemeFonts`, `TypeScale`, `ThemeRadii`, `ThemeSpace` |

Units: Direct2D logical DIPs (96 DPI = 1.0x; scaled automatically by Windows per-monitor DPI).

## Fonts

| Role | Family | Fallback | Weights | Loading | Notes |
| --- | --- | --- | --- | --- | --- |
| UI / text | `Microsoft YaHei UI` | Windows system UI | Regular (400), SemiBold (600) | Windows built-in | Full CJK + Latin coverage |
| Mono / numerals | `Consolas` | Windows monospace | Regular (400), SemiBold (600) | Windows built-in | Hardware metrics, file paths, page counters |

No other font families in Control Center or History panels.

## Type scale

Four stepped roles replace legacy ad-hoc sizes:

| Role | Token | Size (DIP) | Weight | Usage |
| --- | --- | --- | --- | --- |
| title | `TypeScale::TITLE` | `15.0` | SemiBold | Window brand title, drawer header |
| body | `TypeScale::BODY` | `13.0` | Regular | Primary row labels, hero CTA, section actions |
| label | `TypeScale::LABEL` | `11.5` | Regular / SemiBold | Segmented tabs, option pills, card previews, buttons |
| caption | `TypeScale::CAPTION` | `10.5` | Regular / SemiBold | Metadata, tooltips, status pills, tags, secondary hints |

## Color

| Role | Token | Light | Dark | Usage |
| --- | --- | --- | --- | --- |
| canvas | `t.canvas` | `#F8FAFC` (98%) | `#0F172A` (97%) | Left navigation rail & window shell |
| surface | `t.surface` | `#FFFFFF` (98%) | `#131C2E` (95%) | Main workspace, cards, drawer |
| surface-subtle | `t.surface_subtle` | `#F1F5F9` | `#1E293B` (78%) | Row hover, pill tracks, inner preview wells |
| surface-hover | `t.surface_hover` | `#E2E8F0` | `#263449` | Action card hover fill |
| border | `t.border` | `#CBD5E1` (80%) | `#334155` (65%) | 1px card/control hairlines |
| border-strong | `t.border_strong` | `#94A3B8` | `#475569` | Inactive switch track, stronger dividers |
| text | `t.text_primary` | `#0F172A` | `#F1F5F9` | Primary headings, labels, values |
| text-muted | `t.text_muted` | `#475569` | `#94A3B8` | Subtitles, metadata, inactive icons |
| accent-fill | `t.accent_fill` | `#2563EB` | `#2563EB` | Active tabs/pills, active switches, primary CTA |
| accent-fill-hover | `t.accent_fill_hover` | `#1D4ED8` | `#3B82F6` | Hover state of Tech Blue filled buttons |
| accent-text | `t.accent_text` | `#1D4ED8` | `#60A5FA` | Accent text/icons on surface or tinted backgrounds |
| accent-tint | `t.accent_tint` | `#2563EB` (10%) | `#2563EB` (22%) | Subtle interactive hover fill |
| accent-border | `t.accent_border` | `#2563EB` (55%) | `#60A5FA` (55%) | Active/hover Tech Blue outline |
| status-ok | `t.status_ok_dot` / `t.status_ok_text` | `#10B981` / `#047857` | `#10B981` / `#34D399` | Running state (always paired with text) |
| status-warn | `t.status_warn_dot` / `t.status_warn_text` | `#F59E0B` / `#92400E` | `#F59E0B` / `#FBBF24` | Paused / pinned / rebinding state |
| danger | `t.danger_fill` / `t.danger_fill_hover` | `#DC2626` / `#B91C1C` | `#DC2626` / `#B91C1C` | Destructive clear/delete actions |
| tooltip | `t.tooltip_bg` / `t.tooltip_fg` | `#0F172A` (95%) / `#F8FAFC` | `#0F172A` (95%) / `#F8FAFC` | Floating hover tooltips for icon-only buttons |

Measured WCAG 2.2 contrast pairs:

| Pair | Theme | Ratio | Requirement |
| --- | --- | --- | --- |
| `#FFFFFF` on `accent_fill` (`#2563EB`) | Both | 5.17:1 | >= 4.5:1 (PASS) |
| `#FFFFFF` on `accent_fill_hover` (`#1D4ED8`) | Light | 6.70:1 | >= 4.5:1 (PASS) |
| `accent_text` (`#1D4ED8`) on `#EFF6FF` tint | Light | 6.16:1 | >= 4.5:1 (PASS) |
| `accent_text` (`#60A5FA`) on `#111827` surface | Dark | 6.98:1 | >= 4.5:1 (PASS) |
| `text_muted` (`#475569`) on `surface_subtle` | Light | 6.92:1 | >= 4.5:1 (PASS) |
| `status_ok_text` (`#047857`) on 15% ok tint | Light | 4.72:1 | >= 4.5:1 (PASS) |
| `status_warn_text` (`#92400E`) on 16% warn tint | Light | > 6.5:1 | >= 4.5:1 (PASS) |
| `#FFFFFF` on `danger_fill` (`#DC2626`) | Both | 4.83:1 | >= 4.5:1 (PASS) |

State never relies on color alone; status badges and icon-only controls pair color with text or hover tooltips.

## Spacing

4 DIP base scale (`ThemeSpace`): `4`, `8`, `12`, `16`, `20`, `24`.

- Inside a control (icon-to-label gap, tooltip padding): `4–8`
- Between sibling controls/pills: `8–12`
- Panel inner padding & inter-column gap: `18–24`

## Radii

Three stepped roles (`ThemeRadii`):

| Role | Token | Value (DIP) | Usage |
| --- | --- | --- | --- |
| control | `ThemeRadii::CONTROL` | `8.0` | Buttons, segmented pills, option chips, tooltips |
| card | `ThemeRadii::CARD` | `12.0` | Drawer cards, history item cards, inner containers |
| surface | `ThemeRadii::SURFACE` | `14.0` | Main window shell, left/right panels, slide-over drawer |

Pills with height `h` use `h * 0.5` (full capsule).

## Icons

- Set: Custom DPI-independent geometric vector icons in `crates/zui-widgets/src/lib.rs` (`IconKind`) and `main.rs` vector helpers.
- Sizes: `13–14` DIP in compact headers/chips, `16–18` DIP in buttons and toolbar controls.
- Every icon-only button must provide a floating tooltip (`theme::paint_tooltip`) on hover.

## Layout

- Control Center default window: `1120 × 720` DIP desktop App Shell — full-height `244` DIP Left Navigation Rail (brand, single Morandi Primary CTA, 5-item vertical navigation, 4 compact single-line service toggles, bottom drawer/theme/quit footer) + clean Right Workspace Canvas (`54` DIP workspace header + content area + `28` DIP quiet bottom status bar), separated by 1px hairlines without nested floating cards.
- Settings Slide-Over Drawer: `388` DIP wide, anchored to the right edge with a `180ms` cubic ease-out slide and translucent scrim.
- Download landing page (`web/index.html`): shares the exact Morandi Slate light/dark token palette, editorial left-aligned hero, 1px framed interactive SVG demos, zero neon glows or tracked-caps eyebrows.
- Floating overlays (Screenshot, Pin, Rack, Hardware Monitor, Screen Ruler) are independent topmost DirectComposition windows and maintain their own domain-specific surface palettes.

## Prohibited in this project

- Mixing uncoordinated high-saturation accent colors (`#0284C7`, `#38BDF8`, `#10B981`, `#7C3AED`) as active states inside the Control Center.
- Duplicate status indicators in the titlebar (keep a single text+color status pill).
- Unlabelled icon-only controls without hover tooltips.
- Background timers when idle (Control Center stays at 0 Hz unless a text input caret or active transition is running).

## Discrepancies and exceptions

| Rule | Scope | Reason | Source |
| --- | --- | --- | --- |
| Hardware telemetry colors (`#38BDF8` / `#10B981` / `#F59E0B` / `#EF4444`) | `monitor_ui.rs` | Semantic thermal & load thresholds | Existing telemetry convention |
| Gesture trail swatch colors | `gesture_ui.rs` | User-selectable desktop overlay trail colors | User preference |
