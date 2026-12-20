//! 1-cycle Armv8-M Cortex-M55 hardware FPv5-SP math intrinsics with `libm` host fallbacks.
//!
//! Calling `libm::floorf` / `ceilf` / `roundf` / `fabsf` / `sqrtf` on `thumbv8m.main-none-eabihf`
//! jumps into software IEEE-754 bit-manipulation routines in NOR XIP flash. On Cortex-M55 (and
//! Renode `cortex-m55`), these map directly to single-instruction FPU opcodes (`vrintm.f32`,
//! `vrintp.f32`, `vrinta.f32`, `vabs.f32`, `vsqrt.f32`).

/// Hardware `floorf(x)` (`vrintm.f32`, round toward -infinity).
#[inline(always)]
pub fn floorf(x: f32) -> f32 {
    #[cfg(target_arch = "arm")]
    {
        let out: f32;
        unsafe {
            core::arch::asm!(
                "vrintm.f32 {out}, {inp}",
                out = lateout(sreg) out,
                inp = in(sreg) x,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        out
    }
    #[cfg(not(target_arch = "arm"))]
    {
        libm::floorf(x)
    }
}

/// Hardware `ceilf(x)` (`vrintp.f32`, round toward +infinity).
#[inline(always)]
pub fn ceilf(x: f32) -> f32 {
    #[cfg(target_arch = "arm")]
    {
        let out: f32;
        unsafe {
            core::arch::asm!(
                "vrintp.f32 {out}, {inp}",
                out = lateout(sreg) out,
                inp = in(sreg) x,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        out
    }
    #[cfg(not(target_arch = "arm"))]
    {
        libm::ceilf(x)
    }
}

/// Hardware `roundf(x)` (`vrinta.f32`, round to nearest with ties away from zero — exact `libm::roundf`).
#[inline(always)]
pub fn roundf(x: f32) -> f32 {
    #[cfg(target_arch = "arm")]
    {
        let out: f32;
        unsafe {
            core::arch::asm!(
                "vrinta.f32 {out}, {inp}",
                out = lateout(sreg) out,
                inp = in(sreg) x,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        out
    }
    #[cfg(not(target_arch = "arm"))]
    {
        libm::roundf(x)
    }
}

/// Hardware `fabsf(x)` (`vabs.f32`).
#[inline(always)]
pub fn fabsf(x: f32) -> f32 {
    #[cfg(target_arch = "arm")]
    {
        let out: f32;
        unsafe {
            core::arch::asm!(
                "vabs.f32 {out}, {inp}",
                out = lateout(sreg) out,
                inp = in(sreg) x,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        out
    }
    #[cfg(not(target_arch = "arm"))]
    {
        libm::fabsf(x)
    }
}

/// Hardware `sqrtf(x)` (`vsqrt.f32`).
#[inline(always)]
pub fn sqrtf(x: f32) -> f32 {
    #[cfg(target_arch = "arm")]
    {
        let out: f32;
        unsafe {
            core::arch::asm!(
                "vsqrt.f32 {out}, {inp}",
                out = lateout(sreg) out,
                inp = in(sreg) x,
                options(pure, nomem, nostack, preserves_flags),
            );
        }
        out
    }
    #[cfg(not(target_arch = "arm"))]
    {
        libm::sqrtf(x)
    }
}
