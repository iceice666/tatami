//! Numbers that move: with a spring, or together with the fingers on the touchpad.
//!
//! `Swipe` and `RubberBand` come from niri 26.04 (`swipe_tracker.rs` and `rubber_band.rs`).
//! Copyright of these parts: Ivan Molodetskikh and the niri contributors, GPL-3.0-or-later.

use std::collections::VecDeque;
use std::time::Duration;

/// A movement that is less than this is not visible. The unit is a pixel or a workspace.
const EPSILON: f64 = 0.0005;
/// How fast each spring is, in 1/s.
const RATE: f64 = 30.0;

/// A spring that goes to its target as fast as possible, without going past it and back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    to: f64,
    /// The distance from the target at the start.
    distance: f64,
    velocity: f64,
    start: Duration,
    /// How fast the spring is, in 1/s.
    rate: f64,
}

impl Spring {
    /// The distance from the target, and the velocity per second.
    fn at(&self, now: Duration) -> (f64, f64) {
        let time = now.saturating_sub(self.start).as_secs_f64();
        let slope = self.velocity + self.rate * self.distance;
        let decay = (-self.rate * time).exp();
        let distance = (self.distance + slope * time) * decay;
        (distance, slope * decay - self.rate * distance)
    }

    fn is_done(&self, now: Duration) -> bool {
        let (distance, velocity) = self.at(now);
        distance.abs() < EPSILON && velocity.abs() < EPSILON * self.rate
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Motion {
    Rest(f64),
    /// The fingers hold the value.
    Fingers(f64),
    Spring(Spring),
}

impl Motion {
    pub fn value(&self, now: Duration) -> f64 {
        match self {
            Self::Rest(value) | Self::Fingers(value) => *value,
            Self::Spring(spring) => spring.to + spring.at(now).0,
        }
    }

    /// The value at the end of the movement.
    pub fn target(&self) -> f64 {
        match self {
            Self::Rest(value) | Self::Fingers(value) => *value,
            Self::Spring(spring) => spring.to,
        }
    }

    /// Changes the scale of the numbers, and moves nothing.
    pub fn shift(&mut self, by: f64) {
        match self {
            Self::Rest(value) | Self::Fingers(value) => *value += by,
            Self::Spring(spring) => spring.to += by,
        }
    }

    /// Starts a spring that continues the current movement.
    pub fn go_to(&mut self, to: f64, now: Duration) {
        let velocity = match self {
            Self::Spring(spring) => spring.at(now).1,
            Self::Rest(_) | Self::Fingers(_) => 0.0,
        };
        self.release(to, velocity, now);
    }

    /// Starts a spring with the velocity of the fingers.
    pub fn release(&mut self, to: f64, velocity: f64, now: Duration) {
        *self = Self::from_to(self.value(now), to, velocity, now);
    }

    pub fn from_to(from: f64, to: f64, velocity: f64, now: Duration) -> Self {
        let spring = Spring {
            to,
            distance: from - to,
            velocity,
            start: now,
            rate: RATE,
        };
        if spring.is_done(now) {
            Self::Rest(to)
        } else {
            Self::Spring(spring)
        }
    }

    /// Goes from 0 to 1 for a new window. It is fast at the start, so the user sees the window
    /// immediately.
    pub fn open(now: Duration) -> Self {
        Self::from_to(0.0, 1.0, RATE, now)
    }

    /// Stops a spring that is at its target. Returns whether the value still moves.
    pub fn settle(&mut self, now: Duration) -> bool {
        match self {
            Self::Spring(spring) if spring.is_done(now) => {
                *self = Self::Rest(spring.to);
                false
            }
            Self::Spring(_) => true,
            Self::Rest(_) | Self::Fingers(_) => false,
        }
    }
}

const HISTORY: Duration = Duration::from_millis(150);
const DECELERATION: f64 = 0.997;

/// The movement of the fingers along one axis.
#[derive(Debug, Clone, Default)]
pub struct Swipe {
    history: VecDeque<(f64, Duration)>,
    position: f64,
}

impl Swipe {
    pub fn push(&mut self, delta: f64, time: Duration) {
        if self.history.back().is_some_and(|(_, last)| time < *last) {
            return;
        }
        self.history.push_back((delta, time));
        self.position += delta;
        while let Some((_, first)) = self.history.front()
            && time > *first + HISTORY
        {
            self.history.pop_front();
        }
    }

    pub fn position(&self) -> f64 {
        self.position
    }

    /// The movement per second.
    pub fn velocity(&self) -> f64 {
        let (Some((_, first)), Some((_, last))) = (self.history.front(), self.history.back())
        else {
            return 0.0;
        };
        let time = (*last - *first).as_secs_f64();
        if time == 0.0 {
            return 0.0;
        }
        self.history.iter().map(|(delta, _)| delta).sum::<f64>() / time
    }

    /// The position where the movement would stop if the fingers slide on.
    pub fn end(&self) -> f64 {
        self.position - self.velocity() / (1000.0 * DECELERATION.ln())
    }
}

/// Makes a movement past a limit slower and slower.
#[derive(Debug, Clone, Copy)]
pub struct RubberBand {
    pub stiffness: f64,
    pub limit: f64,
}

impl RubberBand {
    pub fn clamp(&self, min: f64, max: f64, value: f64) -> f64 {
        let clamped = value.clamp(min, max);
        let past = (value - clamped).abs();
        let band = (1.0 - 1.0 / (past * self.stiffness / self.limit + 1.0)) * self.limit;
        clamped + band.copysign(value - clamped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn ms(time: u64) -> Duration {
        Duration::from_millis(time)
    }

    #[test]
    fn the_spring_stops_at_its_target() {
        let mut motion = Motion::from_to(0.0, 100.0, 0.0, ms(0));
        let values: Vec<_> = (0..60).map(|i| motion.value(ms(i * 10))).collect();
        assert_eq!(values[0], 0.0);
        // It never goes back.
        assert!(values.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!(values.iter().all(|value| *value <= 100.0));
        assert!(motion.settle(ms(50)));
        assert!(!motion.settle(ms(1000)));
        assert_eq!(motion, Motion::Rest(100.0));
    }

    #[test]
    fn a_window_opens_fast_at_the_start() {
        let motion = Motion::open(ms(0));
        let values: Vec<_> = (0..60).map(|i| motion.value(ms(i * 10))).collect();
        assert_eq!(values[0], 0.0);
        assert!(values[3] > 0.5 && values[10] > 0.9);
        // Each step is smaller than the one before, and the window never gets too large.
        let steps: Vec<_> = values.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert!(steps.windows(2).all(|pair| pair[1] < pair[0]));
        assert!(values.iter().all(|value| *value <= 1.0));
    }

    #[test]
    fn a_new_target_keeps_the_velocity() {
        let mut motion = Motion::from_to(0.0, 100.0, 0.0, ms(0));
        let before = motion.value(ms(41)) - motion.value(ms(40));
        motion.go_to(300.0, ms(41));
        let after = motion.value(ms(42)) - motion.value(ms(41));
        // The target is further, so the value moves a bit faster, but it does not jump.
        assert!(after >= before * 0.9 && after < before * 1.5);
    }

    #[test]
    fn a_fast_swipe_ends_further_away() {
        let mut slow = Swipe::default();
        let mut fast = Swipe::default();
        for i in 0..10 {
            slow.push(5.0, ms(i * 40));
            fast.push(5.0, ms(i * 8));
        }
        assert_eq!((slow.position(), fast.position()), (50.0, 50.0));
        assert!(fast.end() > slow.end());
        // Fingers that stop before they leave the touchpad do not slide on.
        fast.push(0.0, ms(500));
        assert_eq!(fast.end(), 50.0);
    }

    #[test]
    fn the_rubber_band_has_a_limit() {
        let band = RubberBand {
            stiffness: 0.5,
            limit: 0.05,
        };
        assert_eq!(band.clamp(0.0, 1.0, 0.5), 0.5);
        assert!(band.clamp(0.0, 1.0, 1.5) > 1.0);
        assert!(band.clamp(0.0, 1.0, 100.0) < 1.05);
        assert!(band.clamp(0.0, 1.0, -100.0) > -0.05);
    }
}
