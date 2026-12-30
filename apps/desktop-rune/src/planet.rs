//! The Planet theme's backdrop: the dark side of a world with a rim of light along its horizon.
//! It is drawn once by the code here, stands still, and is only made when the theme is on.

use std::cell::OnceCell;
use std::f32::consts::FRAC_PI_2;

use rune::{El, Pixels, SurfaceFit, el, row};
use t3_core::App;
use t3_prefs::client::{self, ChatWidth};

const THEME: &str = "planet";
const WIDTH: u32 = 960;
const HEIGHT: u32 = 600;
/// The theme's dark canvas, which the picture has to meet without an edge.
const CANVAS: [f32; 3] = [12.0, 13.0, 15.0];
/// The top of the world, and how large it is.
const HORIZON: f32 = 425.0;
const RADIUS: f32 = 1800.0;
/// How far the calmer middle behind the words fades out on each side.
const FEATHER: f32 = 200.0;

#[derive(Default)]
struct Planet(OnceCell<Pixels>);

pub fn register(app: &mut App) {
    app.insert(Planet::default());
}

/// Behind a conversation. `calm` darkens the middle, where the words are.
pub fn backdrop(app: &App, calm: bool) -> Option<El> {
    let planet = app.try_get::<Planet>()?;
    if !app.colors.is_dark() || t3_settings_appearance::library::current(app).0.id != THEME {
        return None;
    }
    let pixels = planet.0.get_or_init(|| Pixels::from_rgba(WIDTH, HEIGHT, picture()));
    let layer = || el().absolute(0.0, 0.0).w_full().h_full();
    let calm = calm.then(|| {
        let words = match client::settings(app).chat_width {
            ChatWidth::Comfortable => 736.0,
            ChatWidth::Wide | ChatWidth::Full => 1152.0,
        };
        let width = words + 2.0 * FEATHER;
        let edge = FEATHER / width;
        let canvas = app.colors.canvas;
        let (clear, dim) = (canvas.alpha(0.0), canvas.alpha(0.8));
        let stops = [(0.0, clear), (edge, dim), (1.0 - edge, dim), (1.0, clear)];
        row()
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .justify_center()
            .child(el().w(width).shrink_by(0.0).h_full().linear_gradient(FRAC_PI_2, stops))
    });
    let picture = layer().pixels_fit(pixels, SurfaceFit::Fill);
    Some(layer().key("planet").a11y_hidden().child(picture).children(calm))
}

fn picture() -> Vec<u8> {
    let mut random = Random(0x9e37_79b9);
    let mut light = vec![0.0_f32; (WIDTH * HEIGHT) as usize];
    let center = (WIDTH as f32 / 2.0, HORIZON + RADIUS);
    for (index, light) in light.iter_mut().enumerate() {
        let x = (index as u32 % WIDTH) as f32;
        let y = (index as u32 / WIDTH) as f32;
        let (dx, dy) = (x - center.0, y - center.1);
        // Above the ground is positive.
        let height = dx.hypot(dy) - RADIUS;
        // The light comes from behind both sides, a little more from the right.
        let side = dx / center.0;
        let rim = 0.15 + 0.09 * side * side + 0.02 * side;
        *light = if height > 0.0 {
            rim * (-height / 15.0).exp() + 0.022 * (-height / 85.0).exp()
        } else {
            rim * (height / 11.0).exp() + 0.012 * (height / 60.0).exp()
        };
    }
    for _ in 0..70 {
        let x = random.below(WIDTH);
        let y = random.below(HORIZON as u32 - 60);
        light[(y * WIDTH + x) as usize] += 0.03 + 0.12 * random.unit().powi(3);
    }
    let mut out = Vec::with_capacity(light.len() * 4);
    for light in light {
        // Less than one step of noise, so the soft light shows no bands.
        let noise = random.unit() - 0.5;
        let shade = |base: f32| (base + (255.0 - base) * light + noise).round().clamp(0.0, 255.0);
        out.extend([shade(CANVAS[0]) as u8, shade(CANVAS[1]) as u8, shade(CANVAS[2]) as u8, 255]);
    }
    out
}

/// The same sky every time.
struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }

    fn unit(&mut self) -> f32 {
        (self.next() >> 8) as f32 / (1 << 24) as f32
    }

    fn below(&mut self, end: u32) -> u32 {
        self.next() % end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sky_meets_the_canvas_and_the_rim_is_lit() {
        let picture = picture();
        assert_eq!(picture.len(), (WIDTH * HEIGHT * 4) as usize);
        let row = |y: u32| {
            let at = (y * WIDTH * 4) as usize;
            let row = &picture[at..at + (WIDTH * 4) as usize];
            row.chunks(4).map(|pixel| f32::from(pixel[0])).sum::<f32>() / WIDTH as f32
        };
        assert!((row(10) - CANVAS[0]).abs() < 1.5);
        assert!(row(HORIZON as u32 + 20) > CANVAS[0] + 10.0);
    }
}
