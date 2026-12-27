use aitiy_screenshot::ScreenshotImage;
use zui_core::Size;

const MAX_PIN_EDGE_PX: f32 = 3840.0;

/// State for a floating pinned image (`Aitiy.Pin`).
pub struct PinItemState {
    pub image: ScreenshotImage,
    pub scale: f32,
    pub opacity: f32,
}

impl PinItemState {
    pub fn new(image: ScreenshotImage) -> Self {
        Self {
            image,
            scale: 1.0,
            opacity: 1.0,
        }
    }

    /// Creates a pin whose initial scale automatically fits within `(max_w, max_h)` while
    /// preserving the original full-resolution `image` for `Ctrl+C` copy.
    pub fn new_fitted(image: ScreenshotImage, max_w: f32, max_h: f32) -> Self {
        let iw = image.width.max(1) as f32;
        let ih = image.height.max(1) as f32;
        let fit = (max_w / iw).min(max_h / ih).min(1.0).clamp(0.08, 1.0);
        Self {
            image,
            scale: fit,
            opacity: 1.0,
        }
    }

    pub fn max_scale(&self) -> f32 {
        let max_dim = self.image.width.max(self.image.height).max(1) as f32;
        (MAX_PIN_EDGE_PX / max_dim).clamp(0.15, 5.0)
    }

    pub fn zoom_by(&mut self, wheel_delta: f32) {
        let factor = if wheel_delta > 0.0 { 1.1 } else { 0.9 };
        let hi = self.max_scale();
        let lo = (48.0 / self.image.width.max(self.image.height).max(1) as f32).clamp(0.06, 0.2);
        self.scale = (self.scale * factor).clamp(lo, hi);
    }

    pub fn adjust_opacity(&mut self, wheel_delta: f32) {
        let step = if wheel_delta > 0.0 { 0.08 } else { -0.08 };
        self.opacity = (self.opacity + step).clamp(0.2, 1.0);
    }

    pub fn physical_size(&self) -> (u32, u32) {
        let max_s = self.max_scale();
        let s = self.scale.min(max_s);
        let w = (self.image.width as f32 * s)
            .round()
            .clamp(48.0, MAX_PIN_EDGE_PX) as u32;
        let h = (self.image.height as f32 * s)
            .round()
            .clamp(48.0, MAX_PIN_EDGE_PX) as u32;
        (w, h)
    }

    pub fn logical_size(&self, dpi_scale: f32) -> Size {
        let (pw, ph) = self.physical_size();
        Size::new(pw as f32 / dpi_scale, ph as f32 / dpi_scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_zoom_and_opacity_clamped() {
        let img = ScreenshotImage::new(200, 100, vec![255; 200 * 100 * 4]);
        let mut pin = PinItemState::new(img);
        pin.zoom_by(1.0);
        assert!(pin.scale > 1.05);
        for _ in 0..20 {
            pin.adjust_opacity(-1.0);
        }
        assert!((pin.opacity - 0.2).abs() < 1e-4);
    }
}
