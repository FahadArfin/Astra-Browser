//! Timing shared by Astra's native dropdown surfaces.

use std::time::Duration;

pub const TICK_MS: u32 = 12;
pub const REVEAL: Duration = Duration::from_millis(180);
pub const DISMISS: Duration = Duration::from_millis(110);

pub fn progress(elapsed: Duration, duration: Duration) -> f32 {
    (elapsed.as_secs_f32() / duration.as_secs_f32()).min(1.0)
}

pub fn ease(progress: f32) -> f32 {
    let t = progress.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
