//! The pictures that move. They come from the older lock screen `reimu_on_starlit_water`.

mod clock;
mod rain;
mod spinner;

pub use clock::GlassClock;
pub use rain::RainDrops;
pub use spinner::FlowerSpinner;

pub fn ease_out_cubic(progress: f32) -> f32 {
    1.0 - (1.0 - progress).powi(3)
}

pub fn lerp(from: f32, to: f32, progress: f32) -> f32 {
    from + (to - from) * progress
}
