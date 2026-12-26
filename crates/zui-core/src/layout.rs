use crate::Size;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxConstraints {
    pub min_width: f32,
    pub max_width: f32,
    pub min_height: f32,
    pub max_height: f32,
}

impl BoxConstraints {
    pub const fn tight(size: Size) -> Self {
        Self {
            min_width: size.width,
            max_width: size.width,
            min_height: size.height,
            max_height: size.height,
        }
    }

    pub const fn loose(size: Size) -> Self {
        Self {
            min_width: 0.0,
            max_width: size.width,
            min_height: 0.0,
            max_height: size.height,
        }
    }

    pub const fn new(min_width: f32, max_width: f32, min_height: f32, max_height: f32) -> Self {
        Self {
            min_width,
            max_width,
            min_height,
            max_height,
        }
    }

    pub fn loosen(self) -> Self {
        Self {
            min_width: 0.0,
            min_height: 0.0,
            ..self
        }
    }

    pub fn constrain(self, size: Size) -> Size {
        Size::new(
            size.width.clamp(self.min_width, self.max_width),
            size.height.clamp(self.min_height, self.max_height),
        )
    }

    pub fn deflate(self, dx: f32, dy: f32) -> Self {
        let max_w = (self.max_width - dx).max(0.0);
        let max_h = (self.max_height - dy).max(0.0);
        Self {
            min_width: (self.min_width - dx).clamp(0.0, max_w),
            max_width: max_w,
            min_height: (self.min_height - dy).clamp(0.0, max_h),
            max_height: max_h,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MainAxisAlignment {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CrossAxisAlignment {
    #[default]
    Start,
    Center,
    End,
    Stretch,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Alignment {
    /// -1.0 = left, 0.0 = center, 1.0 = right
    pub x: f32,
    /// -1.0 = top, 0.0 = center, 1.0 = bottom
    pub y: f32,
}

impl Alignment {
    pub const TOP_LEFT: Self = Self { x: -1.0, y: -1.0 };
    pub const TOP_CENTER: Self = Self { x: 0.0, y: -1.0 };
    pub const TOP_RIGHT: Self = Self { x: 1.0, y: -1.0 };
    pub const CENTER_LEFT: Self = Self { x: -1.0, y: 0.0 };
    pub const CENTER: Self = Self { x: 0.0, y: 0.0 };
    pub const CENTER_RIGHT: Self = Self { x: 1.0, y: 0.0 };
    pub const BOTTOM_LEFT: Self = Self { x: -1.0, y: 1.0 };
    pub const BOTTOM_CENTER: Self = Self { x: 0.0, y: 1.0 };
    pub const BOTTOM_RIGHT: Self = Self { x: 1.0, y: 1.0 };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Color, EdgeInsets, Point, Rect};

    #[test]
    fn box_constraints_deflate_and_constrain() {
        let c = BoxConstraints::new(100.0, 400.0, 50.0, 200.0).deflate(20.0, 10.0);
        assert_eq!(c.constrain(Size::new(50.0, 500.0)), Size::new(80.0, 190.0));
    }

    #[test]
    fn rect_inset_and_contains() {
        let r = Rect::new(10.0, 20.0, 100.0, 80.0).inset(EdgeInsets::all(10.0));
        assert_eq!(r, Rect::new(20.0, 30.0, 80.0, 60.0));
        assert!(r.contains(Point::new(50.0, 50.0)));
        assert!(!r.contains(Point::new(15.0, 50.0)));
    }

    #[test]
    fn color_from_hex_and_alpha() {
        let c = Color::from_hex(0x3B82F6).with_alpha(0.5);
        assert!((c.r - 0x3B as f32 / 255.0).abs() < 1e-5);
        assert!((c.a - 0.5).abs() < 1e-5);
    }
}
