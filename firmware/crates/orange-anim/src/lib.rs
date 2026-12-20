#![cfg_attr(not(test), no_std)]
//! Production-grade `no_std` nonlinear animation & spring physics engine for RayNeoOrange OS.
//!
//! Designed for zero-allocation embedded AR smart-glasses UIs (ARM Cortex-M55 / `thumbv8m`):
//! - **Damped harmonic springs** ([`SpringPreset`], [`Spring1D`], [`Spring2D`]) using
//!   semi-implicit Euler integration with automatic frame-time clamping (`dt <= 0.05 s`)
//!   and sub-stepping (`dt > 0.016 s`).
//! - **Nonlinear easing curves & timed tweens** ([`EaseKind`], [`Tween`]).
//! - **Compile-time FNV-1a animation IDs** ([`AnimId`], [`anim_id!`]).
//! - **Zero-alloc fixed-capacity retained bank** ([`AnimBank`], [`DefaultAnimBank`]) with
//!   automatic untouched-slot GC and power-saving [`AnimBank::has_active`] detection so the
//!   display/GPU loop sleeps with zero redraws once animations settle.
//! - **Spatial view transition choreography** ([`TransitionKind`], [`TransitionState`]).

pub mod bank;
pub mod ease;
pub mod id;
pub mod spring;
pub mod transition;

pub use bank::{AnimBank, DefaultAnimBank};
pub use ease::{EaseKind, Tween};
pub use id::{AnimId, FNV1A_OFFSET_BASIS, FNV1A_PRIME};
pub use spring::{Spring1D, Spring2D, SpringPreset};
pub use transition::{TransitionKind, TransitionState};

/// Clamp `x` to `[min, max]`, mapping non-finite inputs to `min`.
#[inline]
pub fn clamp(x: f32, min: f32, max: f32) -> f32 {
    if !x.is_finite() || x < min {
        min
    } else if x > max {
        max
    } else {
        x
    }
}

/// Clamp `x` to the unit interval `[0.0, 1.0]`, mapping non-finite inputs to `0.0`.
#[inline]
pub fn clamp01(x: f32) -> f32 {
    clamp(x, 0.0, 1.0)
}

/// Linear interpolation between `a` and `b` at factor `t` (`a + (b - a) * t`).
#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Inverse linear interpolation returning normalized position of `v` between `a` and `b`,
/// clamped to `[0.0, 1.0]`. Returns `0.0` when `a == b`.
#[inline]
pub fn inv_lerp(a: f32, b: f32, v: f32) -> f32 {
    let span = b - a;
    if !span.is_finite() || libm::fabsf(span) <= 1e-12 {
        0.0
    } else {
        clamp01((v - a) / span)
    }
}

/// Remap `v` from `[in_min, in_max]` into `[out_min, out_max]` (clamped to endpoints).
#[inline]
pub fn remap(in_min: f32, in_max: f32, out_min: f32, out_max: f32, v: f32) -> f32 {
    lerp(out_min, out_max, inv_lerp(in_min, in_max, v))
}

/// Hermite smoothstep interpolation (`3t^2 - 2t^3`) over `[edge0, edge1]`.
#[inline]
pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = inv_lerp(edge0, edge1, x);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests;
