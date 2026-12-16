//! Proposal hints for direct lighting. No radiance or final visibility is cached here.
use anyhow::Result;
use engine_render_core::{
    ComputeBuffer, GpuCommand, GpuSystemGraph, LightGuideMode, RdgBufferUsage, RdgQueue,
    RenderBlackboard, RenderContext, RenderSystem, layout::draw_flags::GUIDE_CELLS,
};

/// Independent of the indirect surface and directional caches. The producer
/// owns allocation and retirement, consumers only read the published column
/// and emit votes into the staging column.
#[derive(Clone, Copy)]
pub struct WorldVisibility(pub ComputeBuffer);

#[derive(Clone, Copy)]
pub enum LightGuide {
    Prepare,
    Commit,
}
pub(crate) fn uses_light_guide(env: &RenderContext) -> bool {
    let options = env.config.options;
    options.direct.sampled()
        && options.light_guide != LightGuideMode::Off
        && env.config.local_shadows_enabled()
}

impl RenderSystem for LightGuide {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        uses_light_guide(env)
            && env.config.options.light_guide == LightGuideMode::World
            && env.gpu_scene.rays.local() != 0
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        match self {
            Self::Prepare => {
                // SoA: key+frame, pending key, two (tested, visible) mask pairs.
                const STRIDE: u64 = 8 + 4 + 32 * 2;
                const _: () = assert!(GUIDE_CELLS >= 2 && GUIDE_CELLS.is_power_of_two());
                let table =
                    env.compute_buffer(rdg, "WorldVisibility", u64::from(GUIDE_CELLS) * STRIDE)?;
                if table.fresh {
                    table.clear(rdg, "InitWorldVisibility");
                }
                bb.insert_custom(WorldVisibility(table));
            }
            Self::Commit => {
                let Some(WorldVisibility(table)) = bb.get_custom::<WorldVisibility>() else {
                    return Ok(());
                };
                let push = [table.address, env.snapshot.time.frame_id];
                rdg.add_system(
                    "CommitLightGuide",
                    RdgQueue::Graphics,
                    vec![],
                    vec![(table.id, RdgBufferUsage::ComputeStorageReadWrite)],
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.commit_light_guide,
                        push_constants: bytemuck::cast_slice(&push).to_vec(),
                        groups: [GUIDE_CELLS.div_ceil(64), 1, 1],
                    },
                    false,
                );
                rdg.mark_external_buffer_output(table.id);
            }
        }
        Ok(())
    }
}
