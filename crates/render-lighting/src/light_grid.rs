//! Stable, camera-relative candidates for the direct and volume passes.
use anyhow::Result;
use engine_render_core::{
    CameraLightGrid, GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue, RenderBlackboard,
    RenderContext, RenderSystem,
};

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub struct LightGridPush {
    pub camera_bda: u64,
    pub light_grid_bda: u64,
    /// 1 bypasses the parent mask.
    pub parent_width: u32,
    pub build_parent: u32,
}
engine_render_core::assert_push_abi!(LightGridPush =>
    crate::pipelines::shaders::LIGHT_GRID_CULL_COMP_PUSH_BYTES,
);

/// Compiled SPIR-V for `shaders/lighting/direct/light_grid_cull.slang` (used by `engine-gpu-tests`).
pub const LIGHT_GRID_CULL_SPIRV: &[u8] = crate::pipelines::shaders::LIGHT_GRID_CULL_COMP;

pub struct LightGrid;
impl RenderSystem for LightGrid {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.has_demand::<engine_render_core::demand::CameraLightGridDemand>()
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        use RdgBufferUsage::{ComputeStorageReadWrite, ComputeStorageWrite};
        use engine_render_core::layout::{LIGHT_GRID, LIGHT_PARENT_WIDTH, LIGHT_PARENTS};
        let fb = env.frame_buffers();
        let grid = rdg.track_buffer(fb.light_grid_buf.handle);
        let camera = rdg.track_buffer(fb.camera_buf.handle);
        let lights = rdg.track_buffer(fb.lights_buf.handle);
        let accesses = |usage| {
            vec![
                (camera, RdgBufferUsage::ComputeStorageRead),
                (lights, RdgBufferUsage::ComputeStorageRead),
                (grid, usage),
            ]
        };
        let pipeline = crate::pipelines::DirectPipelines::get(env)?.light_grid_cull;
        let light_grid_bda = fb.light_grid_buf.device_address;
        if !crate::direct::has_local_lights(env) {
            // Fast path for sun/sky-only scenes: write only the 16-word global header (`build_parent = 2`).
            let pc = LightGridPush {
                camera_bda: fb.camera_buf.device_address,
                light_grid_bda,
                parent_width: 1,
                build_parent: 2,
            };
            rdg.add_system(
                "ClusteredLightGridCullPass",
                RdgQueue::AsyncCompute,
                vec![],
                accesses(ComputeStorageWrite),
                GpuCommand::compute(pipeline, &pc, [1, 1, 1]),
                false,
            );
        } else {
            let two_level = env.gpu_scene.world.active_light_count > 128;
            let pc = LightGridPush {
                camera_bda: fb.camera_buf.device_address,
                light_grid_bda,
                parent_width: if two_level { LIGHT_PARENT_WIDTH } else { 1 },
                build_parent: 0,
            };
            if two_level {
                rdg.add_system(
                    "ClusteredLightGridParents",
                    RdgQueue::AsyncCompute,
                    vec![],
                    accesses(ComputeStorageWrite),
                    GpuCommand::compute(
                        pipeline,
                        &LightGridPush {
                            build_parent: 1,
                            ..pc
                        },
                        LIGHT_PARENTS,
                    ),
                    false,
                );
            }
            let usage = if two_level {
                ComputeStorageReadWrite
            } else {
                ComputeStorageWrite
            };
            rdg.add_system(
                "ClusteredLightGridCullPass",
                RdgQueue::AsyncCompute,
                vec![],
                accesses(usage),
                GpuCommand::compute(pipeline, &pc, LIGHT_GRID),
                false,
            );
        }
        bb.insert_slot::<CameraLightGrid>(CameraLightGrid {
            id: grid,
            address: light_grid_bda,
        });
        Ok(())
    }
}
