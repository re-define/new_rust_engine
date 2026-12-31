use super::*;
use crate::capture::audit::Audit;

const SHOTS: &[AuditShot] = &[
    ("front", 0.06, false),
    ("side", 0.45, false),
    ("overlook", 0.76, false),
];

const REFERENCE: QualityProfile = QualityProfile {
    builder: "test",
    shots: SHOTS,
    mean: [148., 172.],
    contrast: [55., 78.],
};

/// Small two-tone image with real RGBA/visibility words. The draw slot churns
/// even on a fixed projection. Only the depth bits encode a changing sample.
fn capture(case: Case, mut edit: impl FnMut(u32, &mut [u8], &mut [u64])) -> Measurement {
    let mut audit = Audit::new([8, 8], [8, 8], 0.065).unwrap();
    let mut frames = Vec::new();
    let mut phases = Vec::new();
    let warmup_jittered = (0..case.warmup())
        .filter(|&step| case.offset(step, SIZE) != [0.; 2])
        .count() as u32;
    for frame in 0..16 {
        let phase = case.offset(case.warmup() + frame, SIZE);
        if phase != [0.; 2] && !phases.contains(&phase) {
            phases.push(phase);
        }
        let mut rgba = [92, 92, 92, 255, 228, 228, 228, 255].repeat(32);
        if phase != [0.; 2] && !frame.is_multiple_of(2) {
            // Jitter changes 20 of 64 pixels by one level. This is already
            // above the absolute motion floor, as in the real market shot.
            for p in rgba.as_chunks_mut::<4>().0.iter_mut().rev().take(20) {
                let level = p[0] + 1;
                p[..3].fill(level);
            }
        }
        let z = 0.25 + phase[0];
        let mut vis = [(u64::from(z.to_bits()) << 32) | u64::from(frame); 64];
        edit(frame, &mut rgba, &mut vis);
        frames.push(audit.add(frame, &rgba, &vis).unwrap());
    }
    Measurement {
        case,
        progress: match case {
            Case::Authored("side") => 0.45,
            Case::Authored("overlook") => 0.76,
            _ => 0.06,
        },
        first_frame: 33,
        sample_game_s: if case.held() { [1., 1.] } else { [1., 1.5] },
        warmup_jittered,
        phases: phases.len(),
        frames,
        flicker: audit.flicker(),
    }
}

fn pulse(frame: u32, rgba: &mut [u8], _: &mut [u64]) {
    if frame == 7 {
        rgba[4..7].fill(0);
    }
}

#[test]
fn one_frozen_flash_fails_with_triplet_location_but_movement_is_separate() {
    let profile = REFERENCE;
    let flash = capture(Case::SteadyJitter, pulse);
    let failure = profile.check(&flash).unwrap_err().to_string();
    assert!(failure.contains("1 >22") && failure.contains("[1, 0]"));
    let json = evidence(&flash);
    assert_eq!(json["peak_end_sample"], 8);
    assert_eq!(json["peak_pixel"], json!([1, 0]));
    assert_eq!(json["over_22"], 1);
    assert!(profile.check(&capture(Case::SteadyMotion, pulse)).is_ok());
}

#[test]
fn repeated_colors_and_jitter_alone_do_not_prove_live_motion() {
    let profile = REFERENCE;
    for case in [
        Case::HeldJitter,
        Case::SteadyJitter,
        Case::SteadyMotion,
        Case::Authored("side"),
    ] {
        let mut previous = Vec::new();
        let repeated = capture(case, |f, pixels, _| match f {
            6 => previous.extend_from_slice(pixels),
            7 => pixels.copy_from_slice(&previous),
            _ => {}
        });
        let err = profile.check(&repeated).unwrap_err();
        assert!(err.to_string().contains("sample 7 repeated"));
    }
    let steady = capture(Case::SteadyJitter, |_, _, _| {});
    for motion in [
        capture(Case::SteadyMotion, |_, _, _| {}),
        capture(Case::SteadyMotion, pulse),
    ] {
        assert!(mean_delta(&motion) > MIN_MOTION_DELTA);
        let err = check_motion(&steady, &motion).unwrap_err();
        assert!(err.to_string().contains("appears frozen"));
    }
}

#[test]
fn startup_and_fixed_budgets_detect_moderate_reversals_without_severe_pixels() {
    let profile = REFERENCE;
    let moderate = |case, n| {
        capture(case, |f, pixels, _| {
            if f == 4 {
                for p in pixels.as_chunks_mut::<4>().0.iter_mut().take(n) {
                    let level = p[0] - 10;
                    p[..3].fill(level);
                }
            }
        })
    };
    assert!(profile.check(&moderate(Case::HeldNoJitter, 0)).is_ok());
    assert!(profile.check(&moderate(Case::HeldNoJitter, 1)).is_err());
    assert!(profile.check(&moderate(Case::HeldJitter, 1)).is_ok());
    let scattered = moderate(Case::HeldJitter, 6);
    assert_eq!(scattered.flicker.severe, 0);
    assert!(profile.check(&scattered).is_err());
}

#[test]
fn black_flat_or_sky_only_readbacks_cannot_pass_as_stable() {
    let profile = REFERENCE;
    for (level, reason) in [(0, "mean luma"), (160, "standard deviation")] {
        let blank = capture(Case::SteadyJitter, |f, pixels, _| {
            if f == 15 {
                pixels.fill(level);
            }
        });
        assert_eq!(blank.flicker.changes, 0);
        let failure = profile.check(&blank).unwrap_err().to_string();
        assert!(failure.contains("sample 15") && failure.contains(reason));
    }
    let empty = capture(Case::SteadyJitter, |_, _, vis| vis.fill(0));
    assert!(
        profile
            .check(&empty)
            .unwrap_err()
            .to_string()
            .contains("geometry")
    );
}

#[test]
fn depth_noise_and_jitter_phases_require_real_reverse_z_change() {
    let profile = REFERENCE;
    let alternate = |case, step| {
        capture(case, |frame, _, vis| {
            let z = 0.25f32.to_bits() + (frame % 2) * step;
            vis.fill(u64::from(z) << 32);
        })
    };
    let fixed = alternate(Case::HeldNoJitter, 1);
    assert_eq!(fixed.frames[1].depth_bit_change_fraction, 1.);
    assert_eq!(fixed.frames[1].depth_change_fraction, 0.);
    profile.check(&fixed).unwrap();
    for changed in [
        alternate(Case::HeldNoJitter, 2),
        alternate(Case::HeldJitter, 1),
        alternate(Case::SteadyMotion, 1),
        alternate(Case::Authored("overlook"), 1),
        capture(Case::HeldNoJitter, |f, _, vis| {
            vis[0] = u64::from(f % 2) << 32;
        }),
    ] {
        assert!(
            profile
                .check(&changed)
                .unwrap_err()
                .to_string()
                .contains("reverse-Z")
        );
    }

    let mut jittered = capture(Case::SteadyJitter, |_, _, _| {});
    profile.check(&jittered).unwrap();
    jittered.phases = 0;
    assert!(profile.check(&jittered).is_err());
    let unchanged = capture(Case::SteadyJitter, |frame, _, vis| {
        vis.fill((u64::from(0.25f32.to_bits()) << 32) | u64::from(frame));
    });
    assert!(
        profile
            .check(&unchanged)
            .unwrap_err()
            .to_string()
            .contains("reverse-Z")
    );
}

#[test]
fn evidence_labels_cannot_overwrite_a_shot_or_control() {
    let invalid: [&[AuditShot]; 5] = [
        &[("front", 0.1, false), ("FRONT", 0.5, true)],
        &[("steady_motion", 0.2, false)],
        &[("  ", 0.2, false)],
        &[("nested/../front", 0.2, false)],
        &[("outside", 1.1, false)],
    ];
    for shots in invalid {
        let profile = QualityProfile { shots, ..REFERENCE };
        assert!(
            QualityProfile::for_tour(&[profile], "test", shots).is_err(),
            "accepted ambiguous evidence for {shots:?}"
        );
    }
}

#[test]
fn invalid_depth_bits_cannot_substitute_for_visible_geometry() {
    for z in [f32::NAN, f32::INFINITY, -0.25, 1.5] {
        let mut audit = Audit::new([2, 1], [2, 1], 0.065).unwrap();
        let vis = [
            u64::from(1f32.to_bits()) << 32,
            u64::from(z.to_bits()) << 32,
        ];
        let err = audit.add(0, &[125; 8], &vis).unwrap_err();
        assert!(err.to_string().contains("reverse-Z"), "depth {z}: {err}");
    }
}

#[test]
fn wrong_tour_missing_controls_and_partial_readbacks_are_rejected() {
    assert!(QualityProfile::for_tour(&[REFERENCE], "unknown", SHOTS).is_err());
    assert!(QualityProfile::for_tour(&[REFERENCE], "test", &[]).is_err());
    assert!(QualityProfile::for_tour(&[REFERENCE; 2], "test", SHOTS).is_err());
    let mut reordered = SHOTS.to_vec();
    reordered.swap(0, 1);
    assert!(QualityProfile::for_tour(&[REFERENCE], "test", &reordered).is_err());
    let profile = QualityProfile::for_tour(&[REFERENCE], "test", SHOTS).unwrap();
    let mut route: Vec<_> = SHOTS
        .iter()
        .map(|s| Case::Authored(s.0))
        .chain(Case::CONTROLS)
        .map(|case| {
            capture(case, |f, rgba, _| {
                if case == Case::SteadyMotion {
                    rgba[..3].fill(40 + (f % 2) as u8 * 64);
                }
            })
        })
        .collect();
    let mut failures = Vec::new();
    check_sequence(&profile, &route, &mut failures);
    assert!(failures.is_empty(), "{failures:?}");
    // A moving camera or animated color alone cannot prove the sim clock advanced.
    let mut stopped = capture(Case::SteadyMotion, pulse);
    stopped.sample_game_s = [2., 2.];
    assert!(
        profile
            .check(&stopped)
            .unwrap_err()
            .to_string()
            .contains("game clock")
    );
    let mut drifting = capture(Case::HeldNoJitter, |_, _, _| {});
    drifting.sample_game_s = [1.0, 1.01];
    assert!(
        profile
            .check(&drifting)
            .unwrap_err()
            .to_string()
            .contains("game clock")
    );
    route.truncate(route.len() - 1);
    route.last_mut().unwrap().frames.truncate(15);
    check_sequence(&profile, &route, &mut failures);
    assert!(failures.iter().any(|error| error.contains("incomplete")));
    assert!(
        failures
            .iter()
            .any(|error| error.contains("steady_jitter") && error.contains("15"))
    );
}
