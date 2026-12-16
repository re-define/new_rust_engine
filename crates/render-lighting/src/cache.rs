//! The probe tracer offers at most four observations per 8×8 tile. A winning
//! index is selected atomically, then a separate dispatch copies whole records
//! into the next immutable snapshot. Readers never observe half-written colors.
use anyhow::{Context, Result};
use engine_render_core::{
    GpuCommand, GpuSystemGraph, LightingCacheFrame, RdgBufferUsage as Access, RdgQueue,
    RenderBlackboard, RenderContext, RenderSystem, layout::draw_flags::RADIANCE_SLOTS,
};

pub enum LightingCache {
    Prepare,
    Publish,
}

const SLOTS: u64 = RADIANCE_SLOTS as u64;
const RECORD: u64 = 32 + 32;
const _: () = assert!(RADIANCE_SLOTS.is_power_of_two() && RADIANCE_SLOTS >= 2);
impl RenderSystem for LightingCache {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.config.uses_radiance_cache()
    }
    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let t = &env.gpu_scene.targets;
        match self {
            Self::Prepare => {
                let tiles = u64::from(t.width.div_ceil(8)) * u64::from(t.height.div_ceil(8));
                // 24 low bits of a claim identify the candidate, reserving zero.
                anyhow::ensure!(tiles * 4 < 1 << 24, "probe candidate index overflow");
                let names = ["SurfaceRadianceA", "SurfaceRadianceB"];
                let ping = env.snapshot.time.frame_id as usize & 1;
                let previous = env.compute_buffer(rdg, names[ping ^ 1], 16 + SLOTS * RECORD)?;
                let current = env.compute_buffer(rdg, names[ping], 16 + SLOTS * RECORD)?;
                let claims = env.compute_buffer(rdg, "RadianceClaims", 4 * SLOTS)?;
                let candidates =
                    env.compute_buffer(rdg, "RadianceCandidates", tiles * 4 * RECORD)?;
                if previous.fresh {
                    previous.clear(rdg, "InitializeWorldCache");
                }
                claims.clear(rdg, "ResetRadianceClaims");
                bb.insert_custom(LightingCacheFrame {
                    previous,
                    current,
                    claims,
                    candidates,
                });
            }
            Self::Publish => {
                let cache = bb
                    .get_custom::<LightingCacheFrame>()
                    .context("missing cache preparation")?;
                let fb = &env.gpu_scene.frame_bufs[env.frame_slot];
                let input = [
                    fb.camera_buf.device_address,
                    cache.previous.address,
                    cache.current.address,
                    cache.claims.address,
                    cache.candidates.address,
                    fb.feedback_buf.device_address,
                ];
                let feedback = rdg.track_buffer(fb.feedback_buf.handle);
                rdg.add_system(
                    "PublishWorldCache",
                    RdgQueue::Graphics,
                    vec![],
                    vec![
                        (cache.previous.id, Access::ComputeStorageRead),
                        (cache.claims.id, Access::ComputeStorageRead),
                        (cache.candidates.id, Access::ComputeStorageRead),
                        (cache.current.id, Access::ComputeStorageWrite),
                        (feedback, Access::ComputeStorageReadWrite),
                    ],
                    GpuCommand::Compute {
                        pipeline: env.gpu_scene.pipelines.cache_publish,
                        push_constants: bytemuck::cast_slice(&input).to_vec(),
                        groups: [RADIANCE_SLOTS.div_ceil(128), 1, 1],
                    },
                    false,
                );
                rdg.mark_external_buffer_output(cache.current.id);
            }
        }
        Ok(())
    }
}
