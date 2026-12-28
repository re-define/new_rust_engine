//! UE6-modeled Nanite Tessellation GPU stages (`ClusterTessRast`, 6-level recursive `PatchSplit`,
//! and `PatchRasterize`) for both Main (Pass 1) and Disocclusion Recovery (Pass 2) phases.
//! All 5 patch queues are acquired from `TransientBufferPool` on demand (zero VRAM when unused).

use super::*;
use engine_render_core::RdgImageAccess;
use engine_render_core::layout::tess;

const SPLIT_NAMES_P1: [&str; tess::MAX_PATCH_SPLIT_LEVELS as usize] = [
    "TessPatchSplitP1_L0",
    "TessPatchSplitP1_L1",
    "TessPatchSplitP1_L2",
    "TessPatchSplitP1_L3",
    "TessPatchSplitP1_L4",
    "TessPatchSplitP1_L5",
];

const SPLIT_NAMES_P2: [&str; tess::MAX_PATCH_SPLIT_LEVELS as usize] = [
    "TessPatchSplitP2_L0",
    "TessPatchSplitP2_L1",
    "TessPatchSplitP2_L2",
    "TessPatchSplitP2_L3",
    "TessPatchSplitP2_L4",
    "TessPatchSplitP2_L5",
];

impl Geometry<'_> {
    fn tess_split_queue(&mut self, phase: Phase) -> Result<(ComputeBuffer, u32)> {
        let cap = phase.choose(
            tess::MAX_CANDIDATE_PATCHES_P1,
            tess::MAX_CANDIDATE_PATCHES_P2,
        );
        let key = phase.choose(buf::TESS_SPLIT_QUEUE_P1, buf::TESS_SPLIT_QUEUE_P2);
        Ok((self.transient(key, u64::from(cap))?, cap))
    }

    fn tess_visible_patches(&mut self, phase: Phase) -> Result<(ComputeBuffer, u32)> {
        let cap = phase.choose(tess::MAX_VISIBLE_PATCHES_P1, tess::MAX_VISIBLE_PATCHES_P2);
        let key = phase.choose(buf::TESS_VISIBLE_PATCHES_P1, buf::TESS_VISIBLE_PATCHES_P2);
        Ok((self.transient(key, u64::from(cap))?, cap))
    }

    fn tess_occluded_patches(&mut self) -> Result<ComputeBuffer> {
        self.transient(
            buf::TESS_OCCLUDED_PATCHES,
            u64::from(tess::MAX_OCCLUDED_PATCHES),
        )
    }

    /// Immediate Dice (`max(TessFactors) <= 8`) + `FClusterSplitTask` coarse patch seeding.
    /// In Recovery (Pass 2), first seeds `tess_split_queue_p2` from Pass-1 HZB-occluded patches.
    pub(super) fn tess_clusters(&mut self, phase: Phase, frame_slot: usize) -> Result<()> {
        let tess_pipes = crate::pipelines::TessPipelines::get(self.env)?;
        let (split_queue, max_split_patches) = self.tess_split_queue(phase)?;

        // Pass 2: Seed Pass-2 SplitWorkQueue from Pass-1 HZB-occluded patches before appending
        // newly-recovered Pass-2 clusters!
        if phase == Phase::Recovery {
            let occluded = self.tess_occluded_patches()?;
            let (fb, scene) = (self.fb, self.scene);
            let seed_pc = PatchSplitPush {
                camera_bda: fb.camera_buf.device_address,
                instances_bda: scene.world.instances_gpu_buf.device_address,
                materials_bda: scene.world.material_table_buf.device_address,
                skin_mats_bda: fb.skins_gpu_buf.device_address,
                soft_tri_p1_bda: fb.cluster_soft_tri_pass1_buf.device_address,
                soft_tri_p2_bda: fb.cluster_soft_tri_pass2_buf.device_address,
                split_queue_bda: split_queue.address,
                occluded_patches_bda: occluded.address,
                visible_patches_bda: 0,
                hiz_bda: scene.viewport.targets.hiz_pyramid_buf.device_address,
                cluster_args_bda: fb.cluster_args_buf.device_address,
                hiz_width: scene.viewport.targets.hiz_layout.mip0_width,
                hiz_height: scene.viewport.targets.hiz_layout.mip0_height,
                hiz_footer_offset: scene.viewport.targets.hiz_layout.footer_offset,
                level_pass_flags: 1 << 9,
                max_split_patches,
                max_visible_patches: 0,
            };
            let buffers = vec![
                (occluded.id, ComputeStorageRead),
                (split_queue.id, ComputeStorageWrite),
                (
                    self.gpu.track_buffer(fb.cluster_args_buf.handle),
                    ComputeStorageReadWrite,
                ),
            ];
            self.emit_ids(
                "TessSeedOccludedPatchesP2",
                tess_pipes.tess_seed_occluded,
                seed_pc,
                Direct([128, 1, 1]),
                buffers,
            );
        }

        let (fb, scene) = (self.fb, self.scene);
        let lists = phase.lists(fb);
        let word = phase.choose(
            cluster_args::TESS_CLUSTER_PASS1,
            cluster_args::TESS_CLUSTER_PASS2,
        );
        let pc = ClusterTessPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            materials_bda: scene.world.material_table_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            vt_table_bda: scene.world.vt.table_bda(),
            soft_tri_jobs_bda: lists.soft_triangles.device_address,
            split_queue_bda: split_queue.address,
            vis64_bda: scene.viewport.targets.vis64_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: word + 3,
            pass_bit: phase.bit(),
            max_split_patches,
            _pad0: 0,
        };

        let mut images: Vec<RdgImageAccess> = Vec::new();
        let mut buffers = vec![
            (
                self.gpu.track_buffer(scene.world.instances_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.world.material_table_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.skins_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.shared.tess_table.offsets_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu
                    .track_buffer(scene.shared.tess_table.verts_and_indices_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(lists.soft_triangles.handle),
                ComputeStorageRead,
            ),
            (split_queue.id, ComputeStorageReadWrite),
            (
                self.gpu.track_buffer(fb.cluster_args_buf.handle),
                ComputeStorageReadWrite,
            ),
            (
                self.gpu.track_buffer(scene.viewport.targets.vis64_buf.handle),
                ComputeAtomicOverlap,
            ),
        ];
        scene.rvt_read_accesses(
            frame_slot,
            self.gpu,
            &mut images,
            &mut buffers,
            ComputeStorageRead,
        );
        self.emit_raw(
            phase.choose("ClusterTessRastPass1", "ClusterTessRastPass2"),
            tess_pipes.cluster_tess_rast,
            pc,
            Indirect(word),
            images,
            buffers,
        );
        Ok(())
    }

    /// 6-level recursive UE6 `PatchSplit` with Nießner & Loop normal-cone `DisplaceBounds`,
    /// per-patch 5-plane frustum + Hi-Z occlusion culling, and Pass-1 `OccludedPatches` deferral.
    pub(super) fn tess_patch_split(&mut self, phase: Phase) -> Result<()> {
        let tess_pipes = crate::pipelines::TessPipelines::get(self.env)?;
        let (split_queue, max_split_patches) = self.tess_split_queue(phase)?;
        let (visible_patches, max_visible_patches) = self.tess_visible_patches(phase)?;
        let occluded = self.tess_occluded_patches()?;
        let (fb, scene) = (self.fb, self.scene);
        let t = &scene.viewport.targets;
        let layout = &t.hiz_layout;
        let split_args_base = phase.choose(
            cluster_args::TESS_SPLIT_ARGS_P1,
            cluster_args::TESS_SPLIT_ARGS_P2,
        );

        let base_pc = PatchSplitPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            materials_bda: scene.world.material_table_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            soft_tri_p1_bda: fb.cluster_soft_tri_pass1_buf.device_address,
            soft_tri_p2_bda: fb.cluster_soft_tri_pass2_buf.device_address,
            split_queue_bda: split_queue.address,
            occluded_patches_bda: occluded.address,
            visible_patches_bda: visible_patches.address,
            hiz_bda: t.hiz_pyramid_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            hiz_width: layout.mip0_width,
            hiz_height: layout.mip0_height,
            hiz_footer_offset: layout.footer_offset,
            level_pass_flags: phase.bit() << 9,
            max_split_patches,
            max_visible_patches,
        };

        self.emit(
            phase.choose("TessInitSplitArgsP1", "TessInitSplitArgsP2"),
            tess_pipes.tess_init_split_args,
            base_pc,
            Direct([1, 1, 1]),
            [(&fb.cluster_args_buf, ComputeStorageReadWrite)],
        );

        let names = phase.choose(&SPLIT_NAMES_P1, &SPLIT_NAMES_P2);
        let levels = tess::MAX_PATCH_SPLIT_LEVELS;
        for level in 0..levels {
            let is_last = u32::from(level + 1 == levels);
            let mut pc = base_pc;
            pc.level_pass_flags = level | (is_last << 8) | (phase.bit() << 9);
            let args_word = split_args_base + level * tess::PATCH_SPLIT_ARG_COUNT;

            let mut buffers = vec![
                (
                    self.gpu.track_buffer(scene.world.instances_gpu_buf.handle),
                    ComputeStorageRead,
                ),
                (
                    self.gpu.track_buffer(scene.world.material_table_buf.handle),
                    ComputeStorageRead,
                ),
                (
                    self.gpu.track_buffer(fb.skins_gpu_buf.handle),
                    ComputeStorageRead,
                ),
                (
                    self.gpu.track_buffer(scene.shared.tess_table.offsets_buf.handle),
                    ComputeStorageRead,
                ),
                (
                    self.gpu
                        .track_buffer(scene.shared.tess_table.verts_and_indices_buf.handle),
                    ComputeStorageRead,
                ),
                (
                    self.gpu.track_buffer(fb.cluster_soft_tri_pass1_buf.handle),
                    ComputeStorageRead,
                ),
                (
                    self.gpu.track_buffer(t.hiz_pyramid_buf.handle),
                    ComputeStorageRead,
                ),
                (split_queue.id, ComputeStorageReadWrite),
                (visible_patches.id, ComputeStorageWrite),
                (
                    self.gpu.track_buffer(fb.cluster_args_buf.handle),
                    ComputeStorageReadWrite,
                ),
            ];
            if phase == Phase::Main {
                buffers.push((occluded.id, ComputeStorageWrite));
            } else {
                buffers.push((
                    self.gpu.track_buffer(fb.cluster_soft_tri_pass2_buf.handle),
                    ComputeStorageRead,
                ));
            }

            self.emit_ids(
                names[level as usize],
                tess_pipes.tess_patch_split,
                pc,
                Indirect(args_word),
                buffers,
            );
        }
        Ok(())
    }

    /// UE6 `PatchRasterize`: 1 workgroup (64 threads) per visible leaf patch from `VisiblePatches`.
    pub(super) fn tess_patch_rasterize(&mut self, phase: Phase, frame_slot: usize) -> Result<()> {
        let tess_pipes = crate::pipelines::TessPipelines::get(self.env)?;
        let (split_queue, _) = self.tess_split_queue(phase)?;
        let (visible_patches, max_visible_patches) = self.tess_visible_patches(phase)?;
        let (fb, scene) = (self.fb, self.scene);
        let word = phase.choose(
            cluster_args::TESS_VISIBLE_PATCHES_P1,
            cluster_args::TESS_VISIBLE_PATCHES_P2,
        );

        let pc = PatchRastPush {
            camera_bda: fb.camera_buf.device_address,
            instances_bda: scene.world.instances_gpu_buf.device_address,
            materials_bda: scene.world.material_table_buf.device_address,
            skin_mats_bda: fb.skins_gpu_buf.device_address,
            vt_table_bda: scene.world.vt.table_bda(),
            soft_tri_p1_bda: fb.cluster_soft_tri_pass1_buf.device_address,
            soft_tri_p2_bda: fb.cluster_soft_tri_pass2_buf.device_address,
            split_queue_bda: split_queue.address,
            visible_patches_bda: visible_patches.address,
            vis64_bda: scene.viewport.targets.vis64_buf.device_address,
            cluster_args_bda: fb.cluster_args_buf.device_address,
            count_word_idx: word + 3,
            max_visible_patches,
        };

        let mut images: Vec<RdgImageAccess> = Vec::new();
        let mut buffers = vec![
            (
                self.gpu.track_buffer(scene.world.instances_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.world.material_table_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.skins_gpu_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.shared.tess_table.offsets_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu
                    .track_buffer(scene.shared.tess_table.verts_and_indices_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(fb.cluster_soft_tri_pass1_buf.handle),
                ComputeStorageRead,
            ),
            (split_queue.id, ComputeStorageRead),
            (visible_patches.id, ComputeStorageRead),
            (
                self.gpu.track_buffer(fb.cluster_args_buf.handle),
                ComputeStorageRead,
            ),
            (
                self.gpu.track_buffer(scene.viewport.targets.vis64_buf.handle),
                ComputeAtomicOverlap,
            ),
        ];
        if phase == Phase::Recovery {
            buffers.push((
                self.gpu.track_buffer(fb.cluster_soft_tri_pass2_buf.handle),
                ComputeStorageRead,
            ));
        }
        scene.rvt_read_accesses(
            frame_slot,
            self.gpu,
            &mut images,
            &mut buffers,
            ComputeStorageRead,
        );
        self.emit_raw(
            phase.choose("TessPatchRasterizePass1", "TessPatchRasterizePass2"),
            tess_pipes.tess_patch_rasterize,
            pc,
            Indirect(word),
            images,
            buffers,
        );
        Ok(())
    }
}
