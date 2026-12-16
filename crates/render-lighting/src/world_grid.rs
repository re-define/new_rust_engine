//! World-space candidates and the local revisions used by lighting histories.
use anyhow::Result;
use engine_render_core::{
    DenoiseMode, GpuCommand, GpuSystemGraph, IndirectMode, RdgBufferUsage, RdgQueue,
    RenderBlackboard, RenderContext, RenderSystem, SurfaceMode,
};

// An occluder can move off screen while the receiver has zero motion.
// Direct and reflected histories need this information even with IBL and
// screen-only light proposals. Include every revision consumer here.
fn needs_occluders(env: &RenderContext) -> bool {
    let config = env.config;
    config.options.indirect == IndirectMode::Gi12
        || crate::light_guide::uses_light_guide(env)
        || (config.filter_direct_samples() && config.local_shadows_enabled())
        || (config.denoiser() != DenoiseMode::Off && config.options.reflections != SurfaceMode::Off)
}

/// View-frustum froxels cannot supply lights for a hit behind the eye.
pub struct WorldLightGrid;
impl RenderSystem for WorldLightGrid {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.gpu_scene.rays.surface() != 0
            || needs_occluders(env)
            || env.config.filter_direct_samples()
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        _bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let fb = &env.gpu_scene.frame_bufs[env.frame_slot];
        let cam_bda = fb.camera_buf.device_address;
        let grid = rdg.track_buffer(fb.world_light_grid.handle);
        rdg.fill_buffer("WorldLightGridReset", grid, 0);
        let count = env.snapshot.scene.secondary_lights.len() as u32;
        if count > 0 {
            let lights = rdg.track_buffer(fb.world_lights.handle);
            let push = [cam_bda, u64::from(count)];
            rdg.add_system(
                "WorldLightGrid",
                RdgQueue::Graphics,
                vec![],
                vec![
                    (lights, RdgBufferUsage::ComputeStorageRead),
                    (grid, RdgBufferUsage::ComputeStorageReadWrite),
                ],
                GpuCommand::Compute {
                    pipeline: env.gpu_scene.pipelines.world_light_grid,
                    push_constants: bytemuck::cast_slice(&push).to_vec(),
                    groups: [count, 1, 1],
                },
                false,
            );
        }
        Ok(())
    }
}

/// Include hidden casters in the spatial revision before any history
/// consumers run. A changed GPU slot order alone leaves this sum invariant.
pub struct WorldOccluders;
impl RenderSystem for WorldOccluders {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        needs_occluders(env)
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        _bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = &env.gpu_scene;
        let count = scene.active_instance_count;
        if count == 0 {
            return Ok(());
        }
        let fb = &scene.frame_bufs[env.frame_slot];
        let grid = rdg.track_buffer(fb.world_light_grid.handle);
        let instances = rdg.track_buffer(scene.instances_gpu_buf.handle);
        let push = [
            fb.camera_buf.device_address,
            scene.instances_gpu_buf.device_address,
            u64::from(count),
        ];
        rdg.add_system(
            "WorldOccluders",
            RdgQueue::Graphics,
            vec![],
            vec![
                (instances, RdgBufferUsage::ComputeStorageRead),
                (grid, RdgBufferUsage::ComputeStorageReadWrite),
            ],
            GpuCommand::Compute {
                pipeline: scene.pipelines.world_occluders,
                push_constants: bytemuck::cast_slice(&push).to_vec(),
                groups: [count.div_ceil(64), 1, 1],
            },
            false,
        );
        use engine_render_core::layout::draw_flags::{WORLD_LIGHT_XZ as XZ, WORLD_LIGHT_Y as Y};
        const _: () = assert!(XZ <= 64 && Y <= 64);
        let dims = [XZ, Y, XZ];
        for (axis, name) in ["OccluderScanX", "OccluderScanY", "OccluderScanZ"]
            .into_iter()
            .enumerate()
        {
            let scan = [fb.camera_buf.device_address, 0, axis as u64];
            rdg.add_system(
                name,
                RdgQueue::Graphics,
                vec![],
                vec![(grid, RdgBufferUsage::ComputeStorageReadWrite)],
                GpuCommand::Compute {
                    pipeline: scene.pipelines.occlusion_scan,
                    push_constants: bytemuck::cast_slice(&scan).to_vec(),
                    groups: [dims[(axis + 1) % 3], dims[(axis + 2) % 3], 1],
                },
                false,
            );
        }
        Ok(())
    }
}
