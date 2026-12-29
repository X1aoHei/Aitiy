use std::collections::VecDeque;
use std::time::{Duration, Instant};

use zui_core::Point;

#[derive(Debug, Clone)]
pub struct KeyEchoEntry {
    pub label: String,
    pub count: u32,
    pub updated_at: Instant,
}

/// Manages on-screen keystroke echo entries with repeat coalescing and smooth fade-out.
pub struct KeyEchoState {
    entries: VecDeque<KeyEchoEntry>,
    max_entries: usize,
    hold_duration: Duration,
    fade_duration: Duration,
}

impl KeyEchoState {
    pub fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            max_entries: 4,
            hold_duration: Duration::from_millis(1500),
            fade_duration: Duration::from_millis(450),
        }
    }

    pub fn push_key(&mut self, label: String, now: Instant) {
        if let Some(last) = self.entries.back_mut() {
            if last.label == label && now.duration_since(last.updated_at) < Duration::from_millis(900)
            {
                last.count += 1;
                last.updated_at = now;
                return;
            }
        }
        self.entries.push_back(KeyEchoEntry {
            label,
            count: 1,
            updated_at: now,
        });
        while self.entries.len() > self.max_entries {
            self.entries.pop_front();
        }
    }

    /// Prune expired entries. Returns `true` if any visible entries remain.
    pub fn tick(&mut self, now: Instant) -> bool {
        self.tick_with_change(now).0
    }

    /// Prune expired entries and report `(alive, needs_repaint)`.
    /// During the static `hold_duration` where all entries have `alpha == 1.0`,
    /// `needs_repaint` is `false` so the HUD skips redundant D2D repaints.
    pub fn tick_with_change(&mut self, now: Instant) -> (bool, bool) {
        let total = self.hold_duration + self.fade_duration;
        let prev_len = self.entries.len();
        while let Some(front) = self.entries.front() {
            if now.duration_since(front.updated_at) >= total {
                self.entries.pop_front();
            } else {
                break;
            }
        }
        let alive = !self.entries.is_empty();
        let any_fading = self
            .entries
            .iter()
            .any(|e| now.duration_since(e.updated_at) > self.hold_duration);
        (alive, self.entries.len() != prev_len || any_fading)
    }

    /// Returns visible entries as `(display_text, opacity_0_to_1)`.
    pub fn visible_items(&self, now: Instant) -> Vec<(String, f32)> {
        let total = self.hold_duration + self.fade_duration;
        self.entries
            .iter()
            .filter_map(|e| {
                let age = now.duration_since(e.updated_at);
                if age >= total {
                    return None;
                }
                let alpha = if age <= self.hold_duration {
                    1.0
                } else {
                    let fade_elapsed = (age - self.hold_duration).as_secs_f32();
                    (1.0 - fade_elapsed / self.fade_duration.as_secs_f32()).clamp(0.0, 1.0)
                };
                let text = if e.count > 1 {
                    format!("{} ×{}", e.label, e.count)
                } else {
                    e.label.clone()
                };
                Some((text, alpha))
            })
            .collect()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

impl Default for KeyEchoState {
    fn default() -> Self {
        Self::new()
    }
}

/// Detects rapid mouse shaking and drives the FindMouse spotlight/ripple animation.
pub struct FindMouseState {
    active_since: Option<Instant>,
    duration: Duration,
    cursor: Point,
    last_x: Option<f32>,
    last_dir: i8,
    anchor_x: f32,
    reversals: VecDeque<Instant>,
}

impl FindMouseState {
    pub fn new() -> Self {
        Self {
            active_since: None,
            duration: Duration::from_millis(900),
            cursor: Point::ZERO,
            last_x: None,
            last_dir: 0,
            anchor_x: 0.0,
            reversals: VecDeque::new(),
        }
    }

    pub fn trigger(&mut self, cursor: Point, now: Instant) {
        self.cursor = cursor;
        self.active_since = Some(now);
        self.reversals.clear();
        self.last_x = Some(cursor.x);
        self.anchor_x = cursor.x;
        self.last_dir = 0;
    }

    /// Feed a global mouse move sample. Returns `true` if a shake just triggered FindMouse.
    pub fn on_mouse_move(&mut self, pt: Point, now: Instant) -> bool {
        self.cursor = pt;

        let Some(prev_x) = self.last_x else {
            self.last_x = Some(pt.x);
            self.anchor_x = pt.x;
            return false;
        };
        let dx = pt.x - prev_x;

        let dir = if dx > 4.0 {
            1
        } else if dx < -4.0 {
            -1
        } else {
            0
        };

        if dir != 0 {
            // Only advance last_x once displacement exceeds 4px so 500–1000 Hz mice accumulate cleanly
            self.last_x = Some(pt.x);
            if self.last_dir == 0 {
                self.anchor_x = pt.x;
                self.last_dir = dir;
            } else if dir == self.last_dir {
                // Track the farthest peak reached in the current stroke direction
                if (dir > 0 && pt.x > self.anchor_x) || (dir < 0 && pt.x < self.anchor_x) {
                    self.anchor_x = pt.x;
                }
            } else if (pt.x - self.anchor_x).abs() >= 45.0 {
                // Accept reversal only after traveling >= 45px back from the stroke peak
                self.reversals.push_back(now);
                self.anchor_x = pt.x;
                self.last_dir = dir;
            }
        }

        let window = Duration::from_millis(550);
        while let Some(&t) = self.reversals.front() {
            if now.duration_since(t) > window {
                self.reversals.pop_front();
            } else {
                break;
            }
        }

        if self.reversals.len() >= 4 {
            self.trigger(pt, now);
            return true;
        }
        false
    }

    /// Returns `Some((cursor, progress_0_to_1))` while active, or `None` once finished.
    pub fn progress(&mut self, now: Instant) -> Option<(Point, f32)> {
        let start = self.active_since?;
        let elapsed = now.duration_since(start);
        if elapsed >= self.duration {
            self.active_since = None;
            return None;
        }
        let p = (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        Some((self.cursor, p))
    }

    pub fn is_active(&self) -> bool {
        self.active_since.is_some()
    }
}

impl Default for FindMouseState {
    fn default() -> Self {
        Self::new()
    }
}

/// Converts a Win32 virtual key code + modifier flags into a readable HUD label.
pub fn format_vk_label(vk: u32, ctrl: bool, alt: bool, shift: bool, win: bool) -> Option<String> {
    // Ignore standalone modifier key presses to keep HUD clean
    if matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5) {
        return None;
    }

    let key_name: String = match vk {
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
        0x2C => "PrtSc".into(),
        0x2D => "Ins".into(),
        0x2E => "Del".into(),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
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
        _ => return None,
    };

    let mut parts = Vec::new();
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift && (key_name.len() > 1 || ctrl || alt || win) {
        parts.push("Shift");
    }
    if win {
        parts.push("Win");
    }
    parts.push(&key_name);
    Some(parts.join(" + "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_echo_coalesces_and_fades() {
        let mut ke = KeyEchoState::new();
        let t0 = Instant::now();
        ke.push_key("Ctrl + C".into(), t0);
        ke.push_key("Ctrl + C".into(), t0 + Duration::from_millis(200));
        let items = ke.visible_items(t0 + Duration::from_millis(300));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, "Ctrl + C ×2");
        assert!((items[0].1 - 1.0).abs() < 1e-4);
        assert!(!ke.tick(t0 + Duration::from_secs(3)));
    }

    #[test]
    fn find_mouse_detects_rapid_shake() {
        let mut fm = FindMouseState::new();
        let t0 = Instant::now();
        let xs = [500.0, 600.0, 500.0, 600.0, 500.0, 600.0];
        let mut triggered = false;
        for (i, &x) in xs.iter().enumerate() {
            if fm.on_mouse_move(Point::new(x, 400.0), t0 + Duration::from_millis(i as u64 * 40)) {
                triggered = true;
            }
        }
        assert!(triggered);
        assert!(fm.progress(t0 + Duration::from_millis(300)).is_some());
    }

    #[test]
    fn find_mouse_works_on_high_polling_rate_and_ignores_micro_jitter() {
        // 1000 Hz mouse moving in 2px increments across 100px reversals
        let mut fm = FindMouseState::new();
        let t0 = Instant::now();
        let mut x = 500.0f32;
        let mut ms = 0u64;
        let mut triggered = false;
        for step_dir in [2.0f32, -2.0, 2.0, -2.0, 2.0] {
            for _ in 0..45 {
                x += step_dir;
                ms += 1;
                if fm.on_mouse_move(Point::new(x, 400.0), t0 + Duration::from_millis(ms)) {
                    triggered = true;
                }
            }
        }
        assert!(triggered, "should trigger on 1000Hz 2px-step shake");

        // Unidirectional movement with tiny 6px micro-jitters must NOT trigger
        let mut fm2 = FindMouseState::new();
        let mut x2 = 100.0f32;
        let mut false_trigger = false;
        for i in 0..20u64 {
            x2 += 30.0;
            false_trigger |= fm2.on_mouse_move(Point::new(x2, 400.0), t0 + Duration::from_millis(i * 10));
            x2 -= 6.0;
            false_trigger |= fm2.on_mouse_move(Point::new(x2, 400.0), t0 + Duration::from_millis(i * 10 + 5));
        }
        assert!(!false_trigger, "unidirectional micro-jitter must not trigger");
    }

    #[test]
    fn formats_modifier_combos() {
        assert_eq!(
            format_vk_label(0x43, true, false, false, false).as_deref(),
            Some("Ctrl + C")
        );
        assert_eq!(format_vk_label(0x11, true, false, false, false), None);
    }
}
