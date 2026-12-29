//! World-space candidates and the local revisions used by lighting histories.
use crate::pipelines::shaders;
use anyhow::Result;
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderBlackboard, RenderContext,
    RenderSystem, demand,
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct WorldLightGridPush {
    camera: u64,
    count: u64,
}
engine_render_core::assert_push_abi!(WorldLightGridPush =>
    shaders::WORLD_LIGHT_GRID_COMP_PUSH_BYTES,
);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct WorldOccludersPush {
    camera: u64,
    instances: u64,
    packed_spans: u64,
}
engine_render_core::assert_push_abi!(WorldOccludersPush =>
    shaders::WORLD_OCCLUDERS_COMP_PUSH_BYTES,
);

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct OcclusionScanPush {
    camera: u64,
    _unused: u64,
    axis: u64,
}
engine_render_core::assert_push_abi!(OcclusionScanPush =>
    shaders::OCCLUSION_SCAN_COMP_PUSH_BYTES,
);

/// View-frustum froxels cannot supply lights for a hit behind the eye.
pub(crate) struct WorldLightGrid;
impl RenderSystem for WorldLightGrid {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.gpu_scene.world.rays.surface() != 0
            || env.has_demand::<demand::WorldLightsDemand>()
            || env.has_demand::<demand::OccluderRevisionsDemand>()
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        _bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let fb = env.frame_buffers();
        let cam_bda = fb.camera_buf.device_address;
        let grid = rdg.track_buffer(fb.world_light_grid.handle);
        rdg.fill_buffer_on_queue("WorldLightGridReset", RdgQueue::AsyncCompute, grid, 0);
        let count = env.snapshot.scene.secondary_lights.len() as u32;
        if count > 0 {
            let pipes = crate::pipelines::DirectPipelines::get(env)?;
            let camera = rdg.track_buffer(fb.camera_buf.handle);
            let lights = rdg.track_buffer(fb.world_lights.handle);
            let push = WorldLightGridPush {
                camera: cam_bda,
                count: u64::from(count),
            };
            rdg.add_system(
                "WorldLightGrid",
                RdgQueue::AsyncCompute,
                vec![],
                vec![
                    (camera, RdgBufferUsage::ComputeStorageRead),
                    (lights, RdgBufferUsage::ComputeStorageRead),
                    (grid, RdgBufferUsage::ComputeStorageReadWrite),
                ],
                GpuCommand::compute(pipes.world_light_grid, &push, [count, 1, 1]),
                false,
            );
        }
        Ok(())
    }
}

/// Include hidden casters in the spatial revision before any history
/// consumers run. A changed GPU slot order alone leaves this sum invariant.
pub(crate) struct WorldOccluders;
impl RenderSystem for WorldOccluders {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.has_demand::<demand::OccluderRevisionsDemand>()
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        _bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = &env.gpu_scene;
        let dispatch_span = scene.active_dispatch_span();
        if dispatch_span == 0 && env.snapshot.scene.secondary_lights.is_empty() {
            return Ok(());
        }
        let fb = env.frame_buffers();
        let grid = rdg.track_buffer(fb.world_light_grid.handle);
        let pipes = crate::pipelines::DirectPipelines::get(env)?;
        let camera = rdg.track_buffer(fb.camera_buf.handle);
        if dispatch_span > 0 {
            let instances = rdg.track_buffer(scene.world.instances_gpu_buf.handle);
            let packed_spans = u64::from(scene.world.active_dyn_span)
                | (u64::from(scene.world.active_static_low) << 32);
            let push = WorldOccludersPush {
                camera: fb.camera_buf.device_address,
                instances: scene.world.instances_gpu_buf.device_address,
                packed_spans,
            };
            rdg.add_system(
                "WorldOccluders",
                RdgQueue::AsyncCompute,
                vec![],
                vec![
                    (camera, RdgBufferUsage::ComputeStorageRead),
                    (instances, RdgBufferUsage::ComputeStorageRead),
                    (grid, RdgBufferUsage::ComputeStorageReadWrite),
                ],
                GpuCommand::compute(
                    pipes.world_occluders,
                    &push,
                    [dispatch_span.div_ceil(64), 1, 1],
                ),
                false,
            );
        }
        use engine_render_core::layout::draw_flags::{WORLD_LIGHT_XZ as XZ, WORLD_LIGHT_Y as Y};
        const _: () = assert!(XZ <= 64 && Y <= 64);
        let dims = [XZ, Y, XZ];
        for (axis, name) in ["OccluderScanX", "OccluderScanY", "OccluderScanZ"]
            .into_iter()
            .enumerate()
        {
            let scan = OcclusionScanPush {
                camera: fb.camera_buf.device_address,
                _unused: 0,
                axis: axis as u64,
            };
            rdg.add_system(
                name,
                RdgQueue::AsyncCompute,
                vec![],
                vec![
                    (camera, RdgBufferUsage::ComputeStorageRead),
                    (grid, RdgBufferUsage::ComputeStorageReadWrite),
                ],
                GpuCommand::compute(
                    pipes.occlusion_scan,
                    &scan,
                    [dims[(axis + 1) % 3], dims[(axis + 2) % 3], 1],
                ),
                false,
            );
        }
        Ok(())
    }
}
