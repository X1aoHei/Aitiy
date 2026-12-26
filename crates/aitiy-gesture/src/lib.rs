use aitiy_config::{GestureBinding, GestureConfig};
use zui_core::Point;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

impl Direction {
    pub const fn as_char(self) -> char {
        match self {
            Self::Up => 'U',
            Self::Down => 'D',
            Self::Left => 'L',
            Self::Right => 'R',
        }
    }

    pub const fn as_arrow(self) -> char {
        match self {
            Self::Up => '↑',
            Self::Down => '↓',
            Self::Left => '←',
            Self::Right => '→',
        }
    }
}

/// Real-time stateful mouse gesture recognizer.
pub struct GestureRecognizer {
    active: bool,
    triggered: bool,
    start_point: Point,
    anchor_point: Point,
    points: Vec<Point>,
    directions: Vec<Direction>,
}

impl GestureRecognizer {
    pub fn new() -> Self {
        Self {
            active: false,
            triggered: false,
            start_point: Point::ZERO,
            anchor_point: Point::ZERO,
            points: Vec::new(),
            directions: Vec::new(),
        }
    }

    pub fn begin(&mut self, start: Point) {
        self.active = true;
        self.triggered = false;
        self.start_point = start;
        self.anchor_point = start;
        self.points.clear();
        self.points.push(start);
        self.directions.clear();
    }

    /// Push a new cursor sample. Returns `true` if the gesture has crossed the activation threshold.
    pub fn push_point(&mut self, pt: Point, cfg: &GestureConfig) -> bool {
        if !self.active {
            return false;
        }

        if let Some(&last) = self.points.last() {
            let dx = pt.x - last.x;
            let dy = pt.y - last.y;
            if dx * dx + dy * dy >= 4.0 {
                self.points.push(pt);
            }
        }

        if !self.triggered {
            let dx = pt.x - self.start_point.x;
            let dy = pt.y - self.start_point.y;
            if dx * dx + dy * dy >= cfg.activation_distance_px * cfg.activation_distance_px {
                self.triggered = true;
            }
        }

        if self.triggered {
            let dx = pt.x - self.anchor_point.x;
            let dy = pt.y - self.anchor_point.y;
            let seg = cfg.segment_distance_px.max(12.0);
            if dx * dx + dy * dy >= seg * seg {
                let dir = if dx.abs() > dy.abs() {
                    if dx > 0.0 {
                        Direction::Right
                    } else {
                        Direction::Left
                    }
                } else if dy > 0.0 {
                    Direction::Down
                } else {
                    Direction::Up
                };
                if self.directions.last() != Some(&dir) {
                    self.directions.push(dir);
                }
                self.anchor_point = pt;
            }
        }

        self.triggered
    }

    pub fn finish(&mut self) -> bool {
        let was_triggered = self.triggered;
        self.active = false;
        self.triggered = false;
        was_triggered
    }

    pub fn cancel(&mut self) {
        self.active = false;
        self.triggered = false;
        self.points.clear();
        self.directions.clear();
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn is_triggered(&self) -> bool {
        self.triggered
    }

    pub fn points(&self) -> &[Point] {
        &self.points
    }

    pub fn sequence_code(&self) -> String {
        self.directions.iter().map(|d| d.as_char()).collect()
    }

    pub fn arrow_display(&self) -> String {
        self.directions.iter().map(|d| d.as_arrow()).collect()
    }

    pub fn match_binding<'a>(&self, bindings: &'a [GestureBinding]) -> Option<&'a GestureBinding> {
        let code = self.sequence_code();
        if code.is_empty() {
            return None;
        }
        bindings.iter().find(|b| b.sequence == code)
    }
}

impl Default for GestureRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_down_right_close_tab() {
        let cfg = GestureConfig::default();
        let mut rec = GestureRecognizer::new();
        rec.begin(Point::new(100.0, 100.0));
        assert!(!rec.push_point(Point::new(102.0, 103.0), &cfg));
        assert!(rec.push_point(Point::new(100.0, 150.0), &cfg));
        assert!(rec.push_point(Point::new(160.0, 150.0), &cfg));
        assert_eq!(rec.sequence_code(), "DR");
        assert_eq!(rec.arrow_display(), "↓→");
        let matched = rec.match_binding(&cfg.bindings).unwrap();
        assert_eq!(matched.label, "关闭标签页");
    }
}
