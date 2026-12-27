use super::*;

    fn patch(slot: u32, blas: u64) -> RayPatch {
        RayPatch {
            inst: RayInstance {
                transform: [0.0; 12],
                id_and_mask: slot | (3u32 << 24),
                flags: 0,
                blas,
            },
            bind: Binding {
                batch: blas,
                material: 1,
                tint: 0,
            },
        }
    }

    #[test]
    fn ray_slot_ops_deduplicate_patches_and_prevent_clear_from_wiping_reused_slots() {
        let mut pool = PersistentRayPool::default();
        pool.begin_frame(DVec3::ZERO);

        // Case 1: Wind restore followed by same-frame wind override on slot 10 -> 1 patch (pose).
        pool.push_patch(patch(10, 0x1000));
        pool.push_patch(patch(10, 0x2000));

        // Case 2: Wind restore followed by eviction (not reused) on slot 11 -> cleared, not patched.
        pool.push_patch(patch(11, 0x1100));
        pool.push_clear(11);

        // Case 3: Eviction followed by same-frame reuse on slot 12 -> patched with new BLAS, NOT cleared.
        pool.push_clear(12);
        pool.push_patch(patch(12, 0x1200));

        // Case 4: Wind restore -> eviction -> same-frame reuse on slot 13 -> patched with new BLAS only.
        pool.push_patch(patch(13, 0x1300));
        pool.push_clear(13);
        pool.push_patch(patch(13, 0x2300));

        pool.finalize_slot_ops();

        assert_eq!(pool.clear_slots, vec![11]);
        let mut got: Vec<(u32, u64)> = pool
            .patches
            .iter()
            .map(|p| (p.inst.id_and_mask & 0x00FF_FFFF, p.inst.blas))
            .collect();
        got.sort_unstable();
        assert_eq!(got, vec![(10, 0x2000), (12, 0x1200), (13, 0x2300)]);
    }

    #[test]
    fn dynamic_overflow_is_counted_and_static_budget_remains_ample() {
        let mut pool = PersistentRayPool::default();
        pool.begin_frame(DVec3::ZERO);
        let blas = Blas {
            address: 0x1000,
            data: 0x2000,
        };
        let surf = Surface {
            material: RayMaterial::default(),
            tint: 0,
            casts: true,
        };
        for _ in 0..(RAY_DYN_RESERVED + 5) {
            pool.emit_dynamic(Mat4::IDENTITY, blas, surf);
        }
        assert_eq!(
            pool.dyn_stats(),
            [RAY_DYN_RESERVED as u32, RAY_DYN_RESERVED as u32, 5]
        );
        const { assert!(MAX_RAY_INSTANCES - RAY_DYN_RESERVED >= 65_536) };
    }
