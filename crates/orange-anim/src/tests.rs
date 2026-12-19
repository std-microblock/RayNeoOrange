use std::collections::HashSet;

use crate::{
    AnimBank, AnimId, DefaultAnimBank, EaseKind, Spring1D, Spring2D, SpringPreset, TransitionKind,
    TransitionState, Tween, anim_id, clamp, clamp01, inv_lerp, lerp, remap, smoothstep,
};

// ---------------------------------------------------------------------------
// Spring1D & Spring2D tests
// ---------------------------------------------------------------------------

#[test]
fn spring_all_presets_converge_across_dt_variations() {
    let presets = [
        SpringPreset::Snappy,
        SpringPreset::Gentle,
        SpringPreset::Bouncy,
        SpringPreset::Critical,
        SpringPreset::Slow,
        SpringPreset::Custom {
            stiffness: 600.0,
            damping: 40.0,
        },
        SpringPreset::Custom {
            stiffness: 2500.0,
            damping: 120.0,
        },
        SpringPreset::critical_for(320.0),
    ];
    let dts = [0.004_f32, 0.008, 0.016, 0.025, 0.033, 0.05, 0.12, 1.0];

    for preset in presets {
        for &dt in &dts {
            let mut s = Spring1D::new(0.0, preset);
            s.set_target(100.0);
            assert!(!s.is_settled(1e-3));

            let mut sim_time = 0.0_f32;
            let effective_dt = dt.min(Spring1D::MAX_DT);
            for _ in 0..4000 {
                let v = s.step(dt);
                assert!(
                    v.is_finite() && s.velocity().is_finite(),
                    "non-finite state for preset={preset:?} dt={dt}"
                );
                assert!(
                    v.abs() < 10_000.0,
                    "diverged for preset={preset:?} dt={dt}: v={v}"
                );
                sim_time += effective_dt;
                if s.is_settled(1e-3) {
                    break;
                }
            }

            assert!(
                s.is_settled(1e-3),
                "did not settle for preset={preset:?} dt={dt} after {sim_time}s: val={}, vel={}",
                s.value(),
                s.velocity()
            );
            assert!((s.value() - 100.0).abs() <= 1e-3);
        }
    }
}

#[test]
fn spring_critical_has_no_overshoot_and_bouncy_overshoots() {
    // Critically damped spring must approach target monotonically without overshoot.
    let mut crit = Spring1D::with_target(0.0, 100.0, SpringPreset::Critical);
    let mut prev = crit.value();
    for _ in 0..300 {
        let v = crit.step(1.0 / 60.0);
        assert!(v <= 100.01, "critical spring overshot: {v}");
        assert!(v >= prev - 1e-4, "critical spring regressed: {prev} -> {v}");
        prev = v;
    }
    assert!(crit.is_settled(1e-3));

    // Bouncy spring should exhibit visible overshoot above 100.0.
    let mut bouncy = Spring1D::with_target(0.0, 100.0, SpringPreset::Bouncy);
    let mut peak = 0.0_f32;
    for _ in 0..300 {
        peak = peak.max(bouncy.step(1.0 / 60.0));
    }
    assert!(
        peak > 105.0,
        "bouncy spring should overshoot noticeably, got peak={peak}"
    );
    assert!(bouncy.is_settled(1e-3));
}

#[test]
fn spring_snap_impulse_and_bad_inputs() {
    let mut s = Spring1D::new(10.0, SpringPreset::Snappy);
    assert!(s.is_settled(1e-3));

    // Impulse disturbs settled spring, then returns to equilibrium.
    s.impulse(150.0);
    assert!(!s.is_settled(1e-3));
    let v1 = s.step(0.016);
    assert!(v1 > 10.0);

    // Snap immediately resets value, target, and velocity.
    s.snap(42.0);
    assert_eq!(s.value(), 42.0);
    assert_eq!(s.target(), 42.0);
    assert_eq!(s.velocity(), 0.0);
    assert!(s.is_settled(0.0));

    // Non-finite and non-positive inputs never corrupt state.
    s.set_target(f32::NAN);
    s.set_target(f32::INFINITY);
    s.impulse(f32::NAN);
    s.snap(f32::NEG_INFINITY);
    assert_eq!(s.step(0.0), 42.0);
    assert_eq!(s.step(-0.016), 42.0);
    assert_eq!(s.step(f32::NAN), 42.0);
    assert_eq!(s.step(f32::INFINITY), 42.0);
    assert!(s.value().is_finite() && s.velocity().is_finite());

    // Extreme adversarial custom spring never produces NaN.
    let mut extreme = Spring1D::with_target(
        0.0,
        10.0,
        SpringPreset::Custom {
            stiffness: 1e12,
            damping: 1e9,
        },
    );
    for _ in 0..10 {
        let v = extreme.step(0.05);
        assert!(v.is_finite() && extreme.velocity().is_finite());
    }
}

#[test]
fn spring_substepping_matches_fine_steps_closely() {
    // Stepping once with dt = 0.048 (which substeps 3x at 0.016) must match 3x 0.016 steps.
    let mut coarse = Spring1D::with_target(0.0, 100.0, SpringPreset::Snappy);
    let mut fine = Spring1D::with_target(0.0, 100.0, SpringPreset::Snappy);

    coarse.step(0.048);
    fine.step(0.016);
    fine.step(0.016);
    fine.step(0.016);

    assert!(
        (coarse.value() - fine.value()).abs() < 1e-4,
        "coarse={} vs fine={}",
        coarse.value(),
        fine.value()
    );
    assert!((coarse.velocity() - fine.velocity()).abs() < 1e-3);
}

#[test]
fn spring2d_moves_and_settles_independently() {
    let mut s2 = Spring2D::new(0.0, 0.0, SpringPreset::Gentle);
    assert!(s2.is_settled(1e-3));

    s2.set_target(200.0, -80.0);
    assert!(!s2.is_settled(1e-3));

    for _ in 0..400 {
        let (x, y) = s2.step(1.0 / 60.0);
        assert!(x.is_finite() && y.is_finite());
        if s2.is_settled(1e-3) {
            break;
        }
    }

    assert!(s2.is_settled(1e-3));
    let (x, y) = s2.value();
    assert!((x - 200.0).abs() <= 1e-3);
    assert!((y + 80.0).abs() <= 1e-3);

    s2.impulse(50.0, -30.0);
    assert!(!s2.is_settled(1e-3));
    let (vx, vy) = s2.velocity();
    assert!((vx - 50.0).abs() <= 1e-3);
    assert!((vy + 30.0).abs() <= 1e-3);

    s2.snap(12.0, 34.0);
    assert_eq!(s2.value(), (12.0, 34.0));
    assert_eq!(s2.target(), (12.0, 34.0));
    assert_eq!(s2.velocity(), (0.0, 0.0));
    assert!(s2.is_settled(0.0));

    s2.impulse(10.0, -20.0);
    assert_eq!(s2.velocity(), (10.0, -20.0));
}

// ---------------------------------------------------------------------------
// EaseKind & Tween tests
// ---------------------------------------------------------------------------

#[test]
fn ease_kind_boundary_conditions_and_properties() {
    for kind in EaseKind::ALL {
        assert_eq!(kind.sample(0.0), 0.0, "{kind:?} failed sample(0.0) == 0.0");
        assert_eq!(kind.sample(1.0), 1.0, "{kind:?} failed sample(1.0) == 1.0");
        assert_eq!(kind.sample(-0.5), 0.0, "{kind:?} failed negative clamp");
        assert_eq!(kind.sample(1.5), 1.0, "{kind:?} failed >1 clamp");
        assert_eq!(kind.sample(f32::NAN), 0.0, "{kind:?} failed NaN guard");

        // Sample densely across [0, 1] and confirm finite & continuous.
        let mut prev = kind.sample(0.0);
        let mut max_val = prev;
        for i in 1..=100 {
            let t = i as f32 / 100.0;
            let y = kind.sample(t);
            assert!(y.is_finite(), "{kind:?} produced non-finite at t={t}");
            if kind != EaseKind::EaseOutBack {
                assert!(
                    y >= prev - 1e-5,
                    "{kind:?} not monotonic at t={t}: {prev} -> {y}"
                );
                assert!(
                    (0.0..=1.0).contains(&y),
                    "{kind:?} out of [0,1] at t={t}: {y}"
                );
            }
            max_val = max_val.max(y);
            prev = y;
        }

        if kind == EaseKind::EaseOutBack {
            assert!(
                max_val > 1.05,
                "EaseOutBack should overshoot above 1.0, got max={max_val}"
            );
        }
    }

    // Check symmetric midpoint and Expo duality.
    assert!((EaseKind::EaseInOutCubic.sample(0.5) - 0.5).abs() < 1e-6);
    assert!((EaseKind::EaseInOutQuint.sample(0.5) - 0.5).abs() < 1e-6);
    for i in 0..=20 {
        let t = i as f32 / 20.0;
        let sum = EaseKind::EaseInExpo.sample(t) + EaseKind::EaseOutExpo.sample(1.0 - t);
        assert!(
            (sum - 1.0).abs() < 1e-5,
            "Expo duality broken at t={t}: sum={sum}"
        );
    }
}

#[test]
fn tween_lifecycle_progress_and_edge_cases() {
    let mut tw = Tween::default();
    assert!(tw.is_done());
    assert_eq!(tw.progress(), 1.0);
    assert_eq!(tw.value(), 0.0);

    tw.start(10.0, 110.0, 0.5, EaseKind::EaseOutCubic);
    assert!(!tw.is_done());
    assert_eq!(tw.progress(), 0.0);
    assert_eq!(tw.value(), 10.0);

    // Invalid dt ignored.
    assert_eq!(tw.step(-0.1), 10.0);
    assert_eq!(tw.step(f32::NAN), 10.0);
    assert_eq!(tw.progress(), 0.0);

    // Halfway: EaseOutCubic(0.5) = 1 - 0.125 = 0.875 => 10 + 87.5 = 97.5.
    let mid = tw.step(0.25);
    assert!(!tw.is_done());
    assert!((tw.progress() - 0.5).abs() < 1e-6);
    assert!((mid - 97.5).abs() < 1e-4);

    // Finish past duration clamps cleanly to exact target.
    let end = tw.step(0.5);
    assert!(tw.is_done());
    assert_eq!(tw.progress(), 1.0);
    assert_eq!(end, 110.0);

    // Restart replays from start.
    tw.restart();
    assert!(!tw.is_done());
    assert_eq!(tw.value(), 10.0);

    // Zero duration finishes immediately at `to`.
    let instant = Tween::new(0.0, 77.0, 0.0, EaseKind::EaseOutExpo);
    assert!(instant.is_done());
    assert_eq!(instant.value(), 77.0);
}

// ---------------------------------------------------------------------------
// AnimId & anim_id! macro tests
// ---------------------------------------------------------------------------

#[test]
fn anim_id_fnv1a_vectors_and_uniqueness() {
    // Official 64-bit FNV-1a test vectors.
    assert_eq!(AnimId::from_str("").raw(), 0xcbf2_9ce4_8422_2325);
    assert_eq!(AnimId::from_str("a").raw(), 0xaf63_dc4c_8601_ec8c);
    assert_eq!(AnimId::from_str("foobar").raw(), 0x8594_4171_f739_67e8);

    // Compile-time macro equality.
    const CONST_ID: AnimId = anim_id!("hud_clock_x");
    const CONST_IDX: AnimId = anim_id!("hud_card", 3);
    assert_eq!(CONST_ID, AnimId::from_str("hud_clock_x"));
    assert_eq!(CONST_IDX, AnimId::indexed("hud_card", 3));

    // Runtime macro forms.
    let dyn_key = "hud_card";
    let dyn_idx: usize = 3;
    assert_eq!(anim_id!(dyn_key), AnimId::from_str("hud_card"));
    assert_eq!(anim_id!(dyn_key, dyn_idx), CONST_IDX);
    assert_eq!(anim_id!("hud_card", dyn_idx), CONST_IDX);

    // Collision-free check across hundreds of distinct string & indexed IDs.
    let mut seen = HashSet::new();
    let bases = [
        "nav_pill_x",
        "nav_pill_w",
        "clock_opacity",
        "clock_scale",
        "battery_bar_l",
        "battery_bar_r",
        "glance_card_y",
        "glance_card_alpha",
        "imu_horizon_pitch",
        "imu_horizon_roll",
        "toast_offset",
        "modal_scale",
    ];
    for base in bases {
        let plain = AnimId::from_str(base);
        assert!(seen.insert(plain), "collision on plain key {base}");
        let tagged = plain.with_tag("alpha");
        assert!(seen.insert(tagged), "collision on tagged key {base}");

        for i in 0..64u32 {
            let idx_id = AnimId::indexed(base, i);
            assert!(
                seen.insert(idx_id),
                "collision on indexed key {base}[{i}]"
            );
        }
    }

    // Domain separation: indexed("item", 1) != from_str("item1") != indexed("item1", 0).
    assert_ne!(AnimId::indexed("item", 1), AnimId::from_str("item1"));
    assert_ne!(AnimId::indexed("item", 1), AnimId::indexed("item1", 0));
    assert_ne!(AnimId::indexed("a", 0), AnimId::from_str("a").with_tag("0"));
}

// ---------------------------------------------------------------------------
// AnimBank tests (power-saving has_active, first-sight init, entrance, GC & reuse)
// ---------------------------------------------------------------------------

#[test]
fn anim_bank_first_sight_no_jump_and_has_active_power_gating() {
    let mut bank = DefaultAnimBank::new();
    let id = anim_id!("nav_pill_x");

    assert!(!bank.has_active());
    assert_eq!(bank.occupied_count(), 0);

    // Frame 1: first sight initializes directly to 120.0 (no jump from 0.0!).
    bank.begin_frame(1.0 / 60.0);
    let x = bank.spring(id, 120.0, SpringPreset::Snappy);
    bank.end_frame();

    assert_eq!(x, 120.0);
    assert_eq!(bank.occupied_count(), 1);
    assert!(
        !bank.has_active(),
        "first-sight spring should start settled so display can stay asleep"
    );

    // Frame 2: target moves to 240.0 -> immediately activates.
    bank.begin_frame(1.0 / 60.0);
    let x2 = bank.spring(id, 240.0, SpringPreset::Snappy);
    bank.end_frame();
    assert_eq!(x2, 120.0);
    assert!(
        bank.has_active(),
        "target change must flip has_active() to true"
    );

    // Run frames until settled.
    let mut frames = 0;
    let mut last_val = x2;
    while bank.has_active() && frames < 300 {
        bank.begin_frame(1.0 / 60.0);
        last_val = bank.spring(id, 240.0, SpringPreset::Snappy);
        bank.end_frame();
        frames += 1;
    }

    assert!(
        !bank.has_active(),
        "has_active() must flip back to false after settling"
    );
    assert!(frames > 10 && frames < 150, "unexpected frame count {frames}");
    assert_eq!(last_val, 240.0, "settled slot must snap cleanly to target");
    assert_eq!(bank.occupied_count(), 1);
}

#[test]
fn anim_bank_spring_from_entrance_and_impulse_and_snap() {
    let mut bank = DefaultAnimBank::new();
    let id = anim_id!("toast_y");

    // Frame 1: entrance from -40.0 -> 0.0.
    bank.begin_frame(1.0 / 60.0);
    let v0 = bank.spring_from(id, -40.0, 0.0, SpringPreset::Snappy);
    bank.end_frame();
    assert_eq!(v0, -40.0);
    assert!(bank.has_active());

    // Frame 2: spring_from ignores `initial` on existing slot and moves smoothly.
    bank.begin_frame(1.0 / 60.0);
    let v1 = bank.spring_from(id, -40.0, 0.0, SpringPreset::Snappy);
    bank.end_frame();
    assert!(v1 > -40.0 && v1 < 0.0, "expected smooth progress, got {v1}");
    assert!(bank.has_active());

    // Snap settles immediately.
    bank.snap(id, 0.0);
    assert!(!bank.has_active());
    assert_eq!(bank.get(id), Some(0.0));

    // Impulse wakes settled slot again.
    bank.impulse(id, 80.0);
    assert!(bank.has_active());

    let mut frames = 0;
    while bank.has_active() && frames < 300 {
        bank.begin_frame(1.0 / 60.0);
        let _ = bank.spring(id, 0.0, SpringPreset::Snappy);
        bank.end_frame();
        frames += 1;
    }
    assert!(!bank.has_active());
    assert_eq!(bank.get(id), Some(0.0));
}

#[test]
fn anim_bank_gc_and_fixed_capacity_slot_reuse() {
    let mut bank: AnimBank<4> = AnimBank::new();

    // Fill all 4 slots with settled animations.
    bank.begin_frame(1.0 / 60.0);
    for i in 0..4u32 {
        assert_eq!(
            bank.spring(anim_id!("gen0", i), (i * 10) as f32, SpringPreset::Snappy),
            (i * 10) as f32
        );
    }
    bank.end_frame();
    assert_eq!(bank.occupied_count(), 4);
    assert!(!bank.has_active());

    // Next frame: touch only slot 0 -> slots 1, 2, 3 are untouched & settled and must be GC'd.
    bank.begin_frame(1.0 / 60.0);
    let _ = bank.spring(anim_id!("gen0", 0), 0.0, SpringPreset::Snappy);
    bank.end_frame();
    assert_eq!(bank.occupied_count(), 1);
    assert!(bank.get(anim_id!("gen0", 0)).is_some());
    assert!(bank.get(anim_id!("gen0", 1)).is_none());

    // Churn through 25 generations of 4 IDs each on capacity-4 bank -> zero leaks!
    for generation in 1..=25u32 {
        // First settle all slots from previous gen while not touching them so GC frees them.
        bank.begin_frame(1.0 / 60.0);
        bank.end_frame();
        assert_eq!(
            bank.occupied_count(),
            0,
            "generation {generation} leaked settled slots"
        );

        // Allocate 4 new entrance springs for this generation.
        bank.begin_frame(1.0 / 60.0);
        for slot in 0..4u32 {
            let id = AnimId::indexed("churn", generation * 10 + slot);
            let v = bank.spring_from(id, 0.0, 10.0, SpringPreset::Snappy);
            assert_eq!(v, 0.0);
        }
        bank.end_frame();
        assert_eq!(bank.occupied_count(), 4);
        assert!(bank.has_active());

        // Let them settle WITHOUT touching them: unsettled untouched slots stay alive
        // until settled, then GC frees all 4 automatically!
        let mut guard = 0;
        while bank.has_active() && guard < 300 {
            bank.begin_frame(1.0 / 60.0);
            bank.end_frame();
            guard += 1;
        }
        assert!(!bank.has_active());
        assert_eq!(
            bank.occupied_count(),
            0,
            "untouched slots should be GC'd once settled (generation {generation})"
        );
    }

    // Overflow safety: touching 6 distinct IDs in one frame on capacity-4 bank never panics.
    bank.begin_frame(1.0 / 60.0);
    for i in 0..6u32 {
        let target = (i + 1) as f32 * 5.0;
        let v = bank.spring(anim_id!("overflow", i), target, SpringPreset::Snappy);
        assert_eq!(v, target);
    }
    bank.end_frame();
    assert_eq!(bank.occupied_count(), 4);
}

#[test]
fn anim_bank_tween_and_2d_helpers() {
    let mut bank = DefaultAnimBank::new();
    let tw_id = anim_id!("fade_alpha");
    let pos_id = anim_id!("cursor_pos");

    bank.begin_frame(0.016);
    let a0 = bank.tween(tw_id, 0.0, 1.0, 0.2, EaseKind::EaseOutCubic);
    let p0 = bank.spring_2d_from(pos_id, (0.0, 0.0), (50.0, 100.0), SpringPreset::Snappy);
    bank.end_frame();
    assert_eq!(a0, 0.0);
    assert_eq!(p0, (0.0, 0.0));
    assert!(bank.has_active());
    assert_eq!(bank.active_count(), 3); // 1 tween + 2 spring axes

    // Advance 0.25s -> tween completes, springs still settling.
    bank.begin_frame(0.25);
    let a1 = bank.tween(tw_id, 0.0, 1.0, 0.2, EaseKind::EaseOutCubic);
    bank.end_frame();
    assert_eq!(a1, 1.0);

    // Run until everything settles.
    for _ in 0..200 {
        bank.begin_frame(1.0 / 60.0);
        let _ = bank.tween(tw_id, 0.0, 1.0, 0.2, EaseKind::EaseOutCubic);
        let _ = bank.spring_2d_from(pos_id, (0.0, 0.0), (50.0, 100.0), SpringPreset::Snappy);
        bank.end_frame();
        if !bank.has_active() {
            break;
        }
    }
    assert!(!bank.has_active());
    assert_eq!(
        bank.spring_2d(pos_id, (50.0, 100.0), SpringPreset::Snappy),
        (50.0, 100.0)
    );
}

// ---------------------------------------------------------------------------
// TransitionKind & TransitionState tests
// ---------------------------------------------------------------------------

#[test]
fn transition_state_all_kinds_and_anchor() {
    // TransitionKind::None is immediately inactive.
    let tr_none = TransitionState::with_defaults(TransitionKind::None, (270.0, 110.0));
    assert!(!tr_none.is_active());
    assert_eq!(tr_none.outgoing_progress(), 1.0);
    assert_eq!(tr_none.incoming_progress(), 1.0);
    assert_eq!(tr_none.anchor(), (270.0, 110.0));

    let animated_kinds = [
        TransitionKind::GlanceSplit,
        TransitionKind::SpatialZoom,
        TransitionKind::CrossFade,
        TransitionKind::SlideHorizontal,
        TransitionKind::ScaleCollapse,
    ];

    for kind in animated_kinds {
        let mut tr = TransitionState::with_defaults(kind, (270.0, 110.0));
        assert!(tr.is_active(), "{kind:?} should start active");
        assert_eq!(tr.kind(), kind);
        assert_eq!(tr.anchor(), (270.0, 110.0));
        assert_eq!(tr.outgoing_progress(), 0.0);
        assert_eq!(tr.incoming_progress(), 0.0);
        assert_eq!(tr.outgoing_alpha(), 1.0);
        assert_eq!(tr.incoming_alpha(), 0.0);

        let mut prev_out = 0.0_f32;
        let mut prev_in = 0.0_f32;
        let mut steps = 0;
        while tr.is_active() && steps < 100 {
            tr.step(0.016);
            let op = tr.outgoing_progress();
            let ip = tr.incoming_progress();
            assert!((0.0..=1.0).contains(&op), "{kind:?} outgoing out of bounds: {op}");
            assert!((0.0..=1.0).contains(&ip), "{kind:?} incoming out of bounds: {ip}");
            assert!(op >= prev_out - 1e-6);
            assert!(ip >= prev_in - 1e-6);
            prev_out = op;
            prev_in = ip;
            steps += 1;
        }

        assert!(!tr.is_active(), "{kind:?} should complete");
        assert_eq!(tr.outgoing_progress(), 1.0);
        assert_eq!(tr.incoming_progress(), 1.0);
        assert_eq!(tr.outgoing_alpha(), 0.0);
        assert_eq!(tr.incoming_alpha(), 1.0);
    }
}

#[test]
fn transition_crossfade_stagger_and_directional_slide() {
    // CrossFade staggers outgoing ahead of incoming to prevent double-image ghosting.
    let mut cf = TransitionState::new(
        TransitionKind::CrossFade,
        1.0,
        EaseKind::Linear,
        (270.0, 110.0),
    );
    cf.step(0.2);
    assert!(cf.outgoing_progress() > 0.3);
    assert_eq!(cf.incoming_progress(), 0.0);

    cf.step(0.45); // t = 0.65: outgoing done, incoming halfway.
    assert_eq!(cf.outgoing_progress(), 1.0);
    assert_eq!(cf.outgoing_alpha(), 0.0);
    assert!(cf.incoming_progress() > 0.5 && cf.incoming_progress() < 0.6);

    // Directional horizontal slide reverses sign for backward navigation.
    let mut slide = TransitionState::idle();
    slide.start_directional(
        TransitionKind::SlideHorizontal,
        0.4,
        EaseKind::EaseOutQuart,
        (270.0, 110.0),
        -1.0,
    );
    assert_eq!(slide.direction(), -1.0);
    assert_eq!(slide.incoming_offset_x(540.0), -540.0);
    slide.step(0.2);
    assert!(slide.outgoing_offset_x(540.0) > 0.0);
    assert!(slide.incoming_offset_x(540.0) < 0.0 && slide.incoming_offset_x(540.0) > -540.0);
    slide.finish();
    assert!(!slide.is_active());
    assert_eq!(slide.incoming_offset_x(540.0), 0.0);
}

#[test]
fn scalar_math_helpers() {
    assert_eq!(clamp(5.0, 0.0, 10.0), 5.0);
    assert_eq!(clamp(-2.0, 0.0, 10.0), 0.0);
    assert_eq!(clamp(15.0, 0.0, 10.0), 10.0);
    assert_eq!(clamp(f32::NAN, 1.0, 2.0), 1.0);
    assert_eq!(clamp01(0.4), 0.4);
    assert_eq!(lerp(10.0, 20.0, 0.25), 12.5);
    assert_eq!(inv_lerp(10.0, 20.0, 15.0), 0.5);
    assert_eq!(inv_lerp(5.0, 5.0, 5.0), 0.0);
    assert_eq!(remap(0.0, 100.0, -1.0, 1.0, 50.0), 0.0);
    assert_eq!(smoothstep(0.0, 1.0, 0.0), 0.0);
    assert_eq!(smoothstep(0.0, 1.0, 0.5), 0.5);
    assert_eq!(smoothstep(0.0, 1.0, 1.0), 1.0);
}
