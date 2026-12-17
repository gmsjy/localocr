use image::RgbaImage;
use image::imageops::crop_imm;

#[derive(Clone)]
pub struct MonitorFrame {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub scale_factor: f32,
    pub image: RgbaImage,
}

impl MonitorFrame {
    pub fn physical_width(&self) -> u32 {
        self.image.width()
    }

    pub fn physical_height(&self) -> u32 {
        self.image.height()
    }
}

pub fn capture_monitors() -> Result<Vec<MonitorFrame>, String> {
    let monitors = xcap::Monitor::all().map_err(|error| format!("枚举显示器失败：{error}"))?;
    if monitors.is_empty() {
        return Err("没有找到可捕获的显示器".to_string());
    }

    let mut frames = Vec::with_capacity(monitors.len());
    for (index, monitor) in monitors.into_iter().enumerate() {
        let x = monitor
            .x()
            .map_err(|error| format!("读取显示器坐标失败：{error}"))?;
        let y = monitor
            .y()
            .map_err(|error| format!("读取显示器坐标失败：{error}"))?;
        let scale_factor = monitor.scale_factor().unwrap_or(1.0).max(0.1);
        let name = monitor
            .friendly_name()
            .ok()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| format!("显示器 {}", index + 1));
        let image = monitor
            .capture_image()
            .map_err(|error| format!("捕获 {name} 失败：{error}"))?;
        frames.push(MonitorFrame {
            name,
            x,
            y,
            scale_factor,
            image,
        });
    }

    Ok(frames)
}

pub fn crop_logical_selection(
    frame: &MonitorFrame,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    logical_width: f32,
    logical_height: f32,
) -> Option<RgbaImage> {
    if width < 2.0 || height < 2.0 || logical_width <= 0.0 || logical_height <= 0.0 {
        return None;
    }

    let image_width = frame.image.width();
    let image_height = frame.image.height();
    if image_width < 2 || image_height < 2 {
        return None;
    }

    let scale_x = image_width as f32 / logical_width;
    let scale_y = image_height as f32 / logical_height;
    let x0 = (x * scale_x).floor().clamp(0.0, image_width as f32) as u32;
    let y0 = (y * scale_y).floor().clamp(0.0, image_height as f32) as u32;
    let x1 = ((x + width) * scale_x)
        .ceil()
        .clamp(0.0, image_width as f32) as u32;
    let y1 = ((y + height) * scale_y)
        .ceil()
        .clamp(0.0, image_height as f32) as u32;

    if x1.saturating_sub(x0) < 2 || y1.saturating_sub(y0) < 2 {
        return None;
    }

    Some(crop_imm(&frame.image, x0, y0, x1 - x0, y1 - y0).to_image())
}

#[cfg(test)]
mod tests {
    use super::{MonitorFrame, crop_logical_selection};
    use image::{Rgba, RgbaImage};

    #[test]
    fn logical_selection_is_scaled_to_physical_pixels() {
        let mut image = RgbaImage::new(200, 100);
        for pixel in image.pixels_mut() {
            *pixel = Rgba([10, 20, 30, 255]);
        }
        let frame = MonitorFrame {
            name: "test".into(),
            x: 0,
            y: 0,
            scale_factor: 2.0,
            image,
        };

        let crop = crop_logical_selection(&frame, 10.0, 5.0, 30.0, 20.0, 100.0, 50.0)
            .expect("selection should be valid");
        assert_eq!(crop.dimensions(), (60, 40));
    }

    #[test]
    fn empty_selection_is_rejected() {
        let frame = MonitorFrame {
            name: "test".into(),
            x: 0,
            y: 0,
            scale_factor: 1.0,
            image: RgbaImage::new(10, 10),
        };
        assert!(crop_logical_selection(&frame, 0.0, 0.0, 0.0, 0.0, 10.0, 10.0).is_none());
    }
}
