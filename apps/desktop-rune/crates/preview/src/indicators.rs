//! Presses belong to the video, so they are painted on a copy of the frame off the UI thread.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rune::text::{SystemFontStyle, SystemTextEngine};
use t3_prefs::client::ClientSettings;

#[derive(Clone)]
pub struct Presses {
    pub keys: bool,
    pub clicks: bool,
    latest: Arc<Mutex<Latest>>,
}

#[derive(Default)]
struct Latest {
    key: Option<(Instant, String)>,
    click: Option<(Instant, [f32; 2])>,
}

impl Presses {
    pub fn new(settings: &ClientSettings) -> Self {
        Self {
            keys: settings.browser_recording_show_key_presses,
            clicks: settings.browser_recording_show_mouse_presses,
            latest: Arc::default(),
        }
    }

    pub fn key(&self, label: String) {
        if self.keys && !label.is_empty() && label.len() <= 48 {
            self.latest.lock().unwrap_or_else(PoisonError::into_inner).key =
                Some((Instant::now(), label));
        }
    }

    pub fn click(&self, x: f32, y: f32) {
        if self.clicks && (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
            self.latest.lock().unwrap_or_else(PoisonError::into_inner).click =
                Some((Instant::now(), [x, y]));
        }
    }

    pub fn draw(
        &self,
        font: Option<&mut SystemTextEngine>,
        width: u32,
        height: u32,
        rgba: &mut [u8],
    ) {
        let latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        let key = latest
            .key
            .as_ref()
            .filter(|(at, _)| at.elapsed() < Duration::from_millis(950))
            .cloned();
        let click = latest.click.filter(|(at, _)| at.elapsed() < Duration::from_millis(500));
        drop(latest);

        let (width, height) = (width as i32, height as i32);
        let mut paint = |x: i32, y: i32, color: [u8; 4]| {
            if (0..width).contains(&x) && (0..height).contains(&y) {
                let offset = ((y * width + x) * 4) as usize;
                rgba[offset..offset + 4].copy_from_slice(&color);
            }
        };
        if let Some((_, [x, y])) = click {
            let (x, y) = ((x * width as f32) as i32, (y * height as f32) as i32);
            for dy in -16..=16 {
                for dx in -16..=16 {
                    match dx * dx + dy * dy {
                        100..=196 => paint(x + dx, y + dy, [37, 99, 235, 255]),
                        81..=99 | 197..=225 => paint(x + dx, y + dy, [255; 4]),
                        _ => {}
                    }
                }
            }
        }

        let (Some((_, label)), Some(font)) = (key, font) else { return };
        let style = SystemFontStyle::new(18.0);
        let Some(line) = font.shape_line(&label, style) else { return };
        let x = (width - line.width.ceil() as i32) / 2;
        let y = height - 28 - line.line_height.ceil() as i32;
        for row in y - 7..height - 21 {
            for col in x - 12..width - x + 12 {
                paint(col, row, [24, 24, 27, 255]);
            }
        }
        for glyph in &line.glyphs {
            let Some(mask) = font.rasterize_placement(glyph, style.size_px) else { continue };
            let left = x + glyph.x.round() as i32 + mask.left;
            let top = y + glyph.y.round() as i32 - mask.top;
            for (index, &coverage) in mask.pixels.iter().enumerate() {
                let col = left + (index as u32 % mask.width) as i32;
                let row = top + (index as u32 / mask.width) as i32;
                let light = 24 + (u16::from(coverage) * 231 / 255) as u8;
                paint(col, row, [light, light, light, 255]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_presses_never_change_the_recorded_pixels_and_clicks_clip_at_the_edge() {
        let mut settings = ClientSettings::default();
        let mut rgba = vec![0; 64 * 48 * 4];
        let hidden = Presses::new(&settings);
        hidden.key("Tab".into());
        hidden.click(0.5, 0.5);
        hidden.draw(None, 64, 48, &mut rgba);
        assert!(rgba.iter().all(|&byte| byte == 0));
        settings.browser_recording_show_mouse_presses = true;
        let clicks = Presses::new(&settings);
        clicks.click(0.0, 0.5);
        clicks.draw(None, 64, 48, &mut rgba);
        let offset = (24 * 64 + 12) * 4;
        assert_eq!(&rgba[offset..offset + 4], &[37, 99, 235, 255]);
        assert_eq!(rgba[(24 * 64 + 63) * 4], 0);
    }
}
