use super::*;
use glam::Vec3;

// Compare sampling and in-place blending to independent per-bone glam calls,
// including signed zero and rotations that straddle the nlerp threshold.
#[test]
fn batched_sampling_matches_single_bone_slerp_for_every_requested_lane() {
    let edge = 1.0 - f32::EPSILON;
    let boundary = |w: f32| Quat::from_xyzw((1.0 - w * w).sqrt(), 0., 0., w);
    let mut a = vec![Quat::IDENTITY; 8];
    let mut b = vec![
        Quat::IDENTITY,
        -Quat::IDENTITY,
        boundary(edge.next_up()),
        -boundary(edge.next_up()),
        boundary(edge),
        -boundary(edge.next_down()),
        Quat::from_xyzw(1., 0., 0., 0.),
        Quat::from_rotation_z(-1.7),
    ];
    for i in 0..251 {
        let x = i as f32 * 0.021;
        let start = Quat::from_scaled_axis(Vec3::new(x, 0.4 - x, x * 2.3));
        a.push(start);
        b.push(match i % 5 {
            0 => start,
            1 => -start,
            _ => Quat::from_scaled_axis(Vec3::new(2.0 - x, -x * 0.7, x * 0.5)),
        });
    }
    let table = MirrorBoneTable {
        paired_bone: (0..a.len()).rev().collect(),
    };
    let sparse: Vec<_> = (0..a.len()).filter(|i| i % 3 != 1).collect();
    let sentinel = Quat::from_rotation_x(-1.9);
    for channels in [
        None,
        Some(sparse.as_slice()),
        Some(&[0, 3, 5][..]),
        Some(&[]),
    ] {
        for mirror in [None, Some(&table)] {
            for t in [0., 0.001, 0.317, 0.5, 0.999, 1., 1.2] {
                let mut dst = vec![sentinel; a.len()];
                let demand = channels.map_or_else(BoneDemand::default, BoneDemand::sparse);
                sample(&a, &b, t, mirror, &mut dst, demand);
                if mirror.is_none() {
                    let mut right = b.clone();
                    blend(&a, &mut right, t, demand);
                    for (i, q) in right.iter().enumerate() {
                        let active = channels.is_none_or(|c| c.binary_search(&i).is_ok());
                        let expected = if active { dst[i] } else { b[i] };
                        assert_eq!(
                            q.to_array().map(f32::to_bits),
                            expected.to_array().map(f32::to_bits),
                            "in-place bone {i}, phase {t}"
                        );
                    }
                }
                for (i, q) in dst.into_iter().enumerate() {
                    let expected = if channels.is_none_or(|c| c.binary_search(&i).is_ok()) {
                        let j = if mirror.is_some() { a.len() - i - 1 } else { i };
                        MirrorBoneTable::mirror_rotation(a[j].slerp(b[j], t), mirror.is_some())
                    } else {
                        sentinel
                    };
                    assert_eq!(
                        q.to_array().map(f32::to_bits),
                        expected.to_array().map(f32::to_bits),
                        "bone {i}, phase {t}, mirrored {}, sparse {}",
                        mirror.is_some(),
                        channels.is_some()
                    );
                }
            }
        }
    }
}

#[test]
fn invalid_mirror_source_does_not_discard_valid_neighbors_or_truncated_tails() {
    let sentinel = Quat::from_rotation_y(1.4);
    let a = [Quat::IDENTITY; 12];
    let b = [Quat::from_rotation_z(1.); 9];
    let map = MirrorBoneTable {
        paired_bone: vec![0, 2, 1, 3, 4, usize::MAX, 7, 6, 8, 9, 10, 11],
    };
    let mut out = [sentinel; 10];
    sample(
        &a,
        &b,
        0.25,
        Some(&map),
        &mut out,
        BoneDemand::sparse(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11]),
    );
    let expected = Quat::from_rotation_z(-0.25);
    for (i, q) in out.into_iter().enumerate() {
        if i == 5 || i == 9 {
            assert_eq!(q, sentinel);
        } else {
            assert!(q.abs_diff_eq(expected, 1e-6));
        }
    }
}
