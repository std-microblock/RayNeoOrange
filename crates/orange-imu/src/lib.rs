#![no_std]
//! 6-axis IMU drivers (TDK ICM45608 & ST LSM6DSR/LSM6DSO), mount-angle calibration,
//! 3DoF spring-damped spatial HUD anti-shake stabilizer, and head-up wake detection
//! for RayNeoOrange on BEST1700 / RayNeo iO smart glasses.

pub mod calibration;
pub mod driver;
pub mod headup;
pub mod stabilizer;

pub use calibration::{
    GyroBiasConfig, GyroBiasEstimator, MountMatrix, VENUS_DEFAULT_MOUNT_EULER_DEG,
};
pub use driver::{ImuDriver, ImuKind, RawImuSample, SimMotionProfile, SimulatedMotionSource};
pub use headup::{HeadGesture, HeadUpConfig, HeadUpDetector};
pub use stabilizer::{
    Attitude, HudOffset, SpatialStabilizer, StabilizerConfig, DEFAULT_FOV_H_DEG,
    DEFAULT_HW_ROW_CENTER, DEFAULT_HW_ROW_MAX, DEFAULT_PANEL_WIDTH_PX, DEFAULT_PX_PER_DEG,
};
