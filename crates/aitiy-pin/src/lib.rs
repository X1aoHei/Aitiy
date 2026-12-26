use aitiy_screenshot::ScreenshotImage;
use zui_core::Size;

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

    pub fn zoom_by(&mut self, wheel_delta: f32) {
        let factor = if wheel_delta > 0.0 { 1.1 } else { 0.9 };
        self.scale = (self.scale * factor).clamp(0.2, 5.0);
    }

    pub fn adjust_opacity(&mut self, wheel_delta: f32) {
        let step = if wheel_delta > 0.0 { 0.08 } else { -0.08 };
        self.opacity = (self.opacity + step).clamp(0.2, 1.0);
    }

    pub fn physical_size(&self) -> (u32, u32) {
        let w = (self.image.width as f32 * self.scale).round().max(48.0) as u32;
        let h = (self.image.height as f32 * self.scale).round().max(48.0) as u32;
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
