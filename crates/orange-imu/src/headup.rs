//! Head-up / head-down nod gesture detector implementing RayNeo iO's
//! 3-sample rising-nod wake rule.
//!
//! Wake (`HeadGesture::HeadUp`) conditions across the last 3 consecutive samples:
//! 1. `pitch_deg > up_threshold_deg` (default `20.0°`)
//! 2. Strictly rising pitch across 3 samples (`p[0] < p[1] < p[2]`)
//! 3. Mean `|wx| >= 2.3 dps` (brisk nodding motion, not slow drift)
//! 4. More nodding than turning (`mean |wx| > mean |wz|`)
//! 5. Level head roll (`|roll_deg| < 20.0°`)
//! 6. 2-second cooldown elapsed since the previous `HeadUp` event

use libm::fabsf;

use crate::driver::RawImuSample;
use crate::stabilizer::Attitude;

/// Detected vertical head nod gesture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadGesture {
    /// Wearer briskly pitched head up past the wake threshold.
    HeadUp,
    /// Wearer briskly pitched head back down (or nodded down past the negative threshold).
    HeadDown,
}

/// Configuration parameters for `HeadUpDetector`.
#[derive(Debug, Clone, Copy)]
pub struct HeadUpConfig {
    /// Pitch angle threshold in degrees required to emit `HeadUp` (default: `20.0`).
    pub up_threshold_deg: f32,
    /// Pitch angle hysteresis threshold in degrees to emit `HeadDown` when returning
    /// from `HeadUp` (default: `8.0`).
    pub down_threshold_deg: f32,
    /// Minimum mean `|wx|` (pitch angular rate in dps) across the 3-sample window (default: `2.3`).
    pub min_mean_abs_wx_dps: f32,
    /// Maximum allowed `|roll_deg|` in degrees (default: `20.0`).
    pub max_abs_roll_deg: f32,
    /// Minimum cooldown between repeated gestures in microseconds (default: `2_000_000` = 2 s).
    pub cooldown_us: u64,
}

impl Default for HeadUpConfig {
    fn default() -> Self {
        Self {
            up_threshold_deg: 20.0,
            down_threshold_deg: 8.0,
            min_mean_abs_wx_dps: 2.3,
            max_abs_roll_deg: 20.0,
            cooldown_us: 2_000_000,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct SamplePoint {
    pitch_deg: f32,
    roll_deg: f32,
    wx_dps: f32,
    wz_dps: f32,
}

/// Stateful 3-sample head-up wake and head-down return detector.
#[derive(Debug, Clone, Copy)]
pub struct HeadUpDetector {
    config: HeadUpConfig,
    window: [SamplePoint; 3],
    count: u8,
    is_head_up: bool,
    last_up_us: Option<u64>,
    last_down_us: Option<u64>,
}

impl Default for HeadUpDetector {
    fn default() -> Self {
        Self::new(HeadUpConfig::default())
    }
}

impl HeadUpDetector {
    /// Create a new detector with the specified configuration.
    pub const fn new(config: HeadUpConfig) -> Self {
        Self {
            config,
            window: [
                SamplePoint {
                    pitch_deg: 0.0,
                    roll_deg: 0.0,
                    wx_dps: 0.0,
                    wz_dps: 0.0,
                },
                SamplePoint {
                    pitch_deg: 0.0,
                    roll_deg: 0.0,
                    wx_dps: 0.0,
                    wz_dps: 0.0,
                },
                SamplePoint {
                    pitch_deg: 0.0,
                    roll_deg: 0.0,
                    wx_dps: 0.0,
                    wz_dps: 0.0,
                },
            ],
            count: 0,
            is_head_up: false,
            last_up_us: None,
            last_down_us: None,
        }
    }

    /// Feed the latest `Attitude`, body-frame gyroscope rates `[wx, wy, wz]` (dps),
    /// and monotonic `timestamp_us`.
    ///
    /// Returns `Some(HeadGesture::HeadUp)` or `Some(HeadGesture::HeadDown)` on trigger.
    pub fn update(
        &mut self,
        attitude: Attitude,
        gyro_dps: [f32; 3],
        timestamp_us: u64,
    ) -> Option<HeadGesture> {
        let point = SamplePoint {
            pitch_deg: attitude.pitch_deg,
            roll_deg: attitude.roll_deg,
            wx_dps: gyro_dps[0],
            wz_dps: gyro_dps[2],
        };

        if self.count < 3 {
            self.window[self.count as usize] = point;
            self.count += 1;
            if self.count < 3 {
                return None;
            }
        } else {
            self.window[0] = self.window[1];
            self.window[1] = self.window[2];
            self.window[2] = point;
        }

        let s0 = self.window[0];
        let s1 = self.window[1];
        let s2 = self.window[2];

        let mean_abs_wx = (fabsf(s0.wx_dps) + fabsf(s1.wx_dps) + fabsf(s2.wx_dps)) / 3.0;
        let mean_abs_wz = (fabsf(s0.wz_dps) + fabsf(s1.wz_dps) + fabsf(s2.wz_dps)) / 3.0;
        let roll_ok = fabsf(s2.roll_deg) < self.config.max_abs_roll_deg;
        let brisk_nod =
            mean_abs_wx >= self.config.min_mean_abs_wx_dps && mean_abs_wx > mean_abs_wz;

        let rising_3 = s2.pitch_deg > s1.pitch_deg && s1.pitch_deg > s0.pitch_deg;
        let falling_3 = s2.pitch_deg < s1.pitch_deg && s1.pitch_deg < s0.pitch_deg;

        // 1. Check HeadUp wake rule when not currently in head-up state.
        if !self.is_head_up
            && rising_3
            && s2.pitch_deg > self.config.up_threshold_deg
            && brisk_nod
            && roll_ok
            && self.cooldown_ready(self.last_up_us, timestamp_us)
        {
            self.is_head_up = true;
            self.last_up_us = Some(timestamp_us);
            return Some(HeadGesture::HeadUp);
        }

        // 2. Check HeadDown when returning from HeadUp or doing a deliberate downward nod.
        if self.is_head_up {
            if falling_3
                && s2.pitch_deg < self.config.down_threshold_deg
                && brisk_nod
                && roll_ok
                && self.cooldown_ready(self.last_down_us, timestamp_us)
            {
                self.is_head_up = false;
                self.last_down_us = Some(timestamp_us);
                return Some(HeadGesture::HeadDown);
            }
            // If the wearer gently lowered their head below the hysteresis threshold across
            // all 3 samples without a brisk snap, silently re-arm HeadUp detection.
            if s0.pitch_deg < self.config.down_threshold_deg
                && s1.pitch_deg < self.config.down_threshold_deg
                && s2.pitch_deg < self.config.down_threshold_deg
            {
                self.is_head_up = false;
            }
        } else if falling_3
            && s2.pitch_deg < -self.config.up_threshold_deg
            && brisk_nod
            && roll_ok
            && self.cooldown_ready(self.last_down_us, timestamp_us)
        {
            self.last_down_us = Some(timestamp_us);
            return Some(HeadGesture::HeadDown);
        }

        None
    }

    /// Convenience wrapper accepting `Attitude` and `SpatialStabilizer::last_body_sample()`.
    #[inline]
    pub fn update_from_sample(
        &mut self,
        attitude: Attitude,
        body_sample: &RawImuSample,
    ) -> Option<HeadGesture> {
        self.update(attitude, body_sample.gyro_vec(), body_sample.timestamp_us)
    }

    /// Returns `true` if the detector is currently latched in the head-up state.
    #[inline]
    pub const fn is_head_up(&self) -> bool {
        self.is_head_up
    }

    /// Clear sample history, head-up latch, and cooldown timers.
    pub fn reset(&mut self) {
        self.count = 0;
        self.is_head_up = false;
        self.last_up_us = None;
        self.last_down_us = None;
    }

    /// Current detector configuration.
    #[inline]
    pub const fn config(&self) -> &HeadUpConfig {
        &self.config
    }

    /// Update detector thresholds/cooldown live.
    #[inline]
    pub fn set_config(&mut self, config: HeadUpConfig) {
        self.config = config;
    }

    #[inline]
    fn cooldown_ready(&self, last_us: Option<u64>, now_us: u64) -> bool {
        match last_us {
            None => true,
            Some(prev) => now_us.saturating_sub(prev) >= self.config.cooldown_us,
        }
    }
}
