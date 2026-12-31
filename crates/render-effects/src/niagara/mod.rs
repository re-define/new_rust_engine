//! UE6 Niagara GPU Compute Particle Simulator & Hardware HDR Sprite/Ribbon Rasterizer.
//!
//! - 64-byte cache-line-aligned `GpuVfxParticle` (`4.0 MiB` for 65,536 particles) indexing
//!   a persistent 1024-slot GPU emitter constant table (`256 KiB`).
//! - Ping-Pong alive particle lists + GPU indirect compute dispatch (`NiagaraSimulate`
//!   dispatches `ceil(alive_in / 64)` workgroups instead of scanning all 65,536 slots).
//! - 256-bucket back-to-front logarithmic depth sort for flicker-free `AlphaBlend` smoke/dust.

mod render;
mod simulate;
mod state;
mod upload;

use crate::pipelines::NiagaraPipelines;
use anyhow::{Context, Result};
use engine_render_core::{GpuSystemGraph, RenderBlackboard, RenderContext, RenderSystem};
use state::NiagaraGpuState;

pub(crate) enum NiagaraStage {
    Simulate,
    Render,
}

impl RenderSystem for NiagaraStage {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        env.snapshot
            .extensions
            .get::<engine_vfx::VfxFramePacket>()
            .is_some_and(|vfx| vfx.has_gpu_work())
    }

    fn record(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let vfx = env
            .snapshot
            .extensions
            .get::<engine_vfx::VfxFramePacket>()
            .context("Niagara requires a VfxFramePacket")?;
        // Simulation is the first consumer. Reject malformed extension packets
        // before creating a viewport pool, uploading data or advancing history.
        if matches!(self, Self::Simulate) {
            upload::validate_packet(vfx)?;
        }
        let state = NiagaraGpuState::get_or_init(env)?;
        let pipes = NiagaraPipelines::get(env)?;
        match *self {
            Self::Simulate => simulate::record(env, rdg, bb, vfx, &state, &pipes),
            Self::Render => render::record(env, rdg, bb, &state, &pipes),
        }
    }
}
