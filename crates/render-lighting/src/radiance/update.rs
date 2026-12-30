//! AsyncCompute probe scheduling, relocation/BRDF scatter, filtering, and
//! irradiance field integration passes shared by `ProbeUpdate<IRRADIANCE>`.
use super::{FieldAtlas, ProbePipelines, Push, Resources, pick};
use crate::gi::ScreenBrdf;
use anyhow::Result;
use bytemuck::Zeroable;
use engine_render_core::dispatch::dispatch_64;
use engine_render_core::layout::draw_flags::RC_MAX_UPDATES;
use engine_render_core::{
    DirectionalCache, DispatchSize, DispatchSize::Groups, GpuSystemGraph, RdgBufferId,
    RdgBufferUsage as Buffer, RdgImageAccess as Image, RdgQueue, RdgUsage, RenderBlackboard,
    RenderContext, ScreenProbeSeeds,
};

impl FieldAtlas {
    // Integration reads radiance rays and writes the irradiance map.
    // Occlusion reads depth and writes moments and validity. Both address
    // the same per-page allocation, so declare each read/write explicitly.
    pub(crate) fn finish(
        self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        occlusion: bool,
    ) -> Result<()> {
        use Buffer::{ComputeStorageRead as Read, ComputeStorageReadWrite as Both};
        let feedback = &env.frame_buffers().feedback_buf;
        let mut buffers = vec![(self.data.id, Both), (self.jobs.id, Read)];
        let pipes = crate::pipelines::IrradianceFieldPipelines::get(env)?;
        let (name, kernel) = if occlusion {
            buffers.push((
                rdg.track_buffer(feedback.handle),
                Buffer::ComputeAtomicOverlap,
            ));
            ("IrradianceOcclusion", pipes.field_occlusion)
        } else {
            ("IrradianceIntegrate", pipes.field_integrate)
        };
        let pc = Push {
            work: self.jobs.address,
            data: self.data.address,
            feedback: feedback.device_address,
            ..Push::zeroed()
        };
        let cmd = DispatchSize::indirect(self.jobs.id).command(kernel, &pc, false);
        rdg.add_system(
            name,
            RdgQueue::AsyncCompute,
            Vec::new(),
            buffers,
            cmd,
            false,
        );
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(super) enum AsyncStage {
    Begin,
    Mark,
    Rank,
    Budget,
    Compact,
    Guide,
    Tiles,
    Filter,
}

pub(super) struct AsyncStageInput<const IRRADIANCE: bool> {
    pub(super) stage: AsyncStage,
    pub(super) resources: Resources<IRRADIANCE>,
    pub(super) pipes: ProbePipelines,
    pub(super) pc: Push,
    pub(super) seeds: Option<ScreenProbeSeeds>,
    pub(super) brdf: Option<ScreenBrdf>,
}

impl<const IRRADIANCE: bool> AsyncStageInput<IRRADIANCE> {
    fn bind_mark_or_guide(
        &self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &RenderBlackboard,
        images: &mut Vec<Image>,
        buffers: &mut Vec<(RdgBufferId, Buffer)>,
    ) -> (&'static str, engine_rhi::PipelineHandle, DispatchSize) {
        use Buffer::ComputeStorageRead as Read;
        if let Some(s) = self.seeds {
            buffers.push((s.samples.id, Read));
        } else {
            let t = &env.gpu_scene.viewport.targets;
            buffers.push((rdg.track_buffer(t.vis64_buf.handle), Read));
            images.push(Image::all(bb.gbuf_normal, RdgUsage::ShaderSampledRead));
        }
        if IRRADIANCE && matches!(self.stage, AsyncStage::Guide) {
            (
                "IrradianceRelocate",
                self.pipes.guide,
                DispatchSize::indirect(self.resources.work.id),
            )
        } else if matches!(self.stage, AsyncStage::Guide) {
            if let Some(b) = self.brdf {
                buffers.push((b.0.id, Read));
            }
            (
                "RadianceScatterBrdf",
                self.pipes.guide,
                Groups(dispatch_64(self.pc.probe_count)),
            )
        } else {
            (
                pick::<IRRADIANCE>("RadianceMark", "IrradianceMark"),
                self.pipes.mark,
                Groups(dispatch_64(self.pc.probe_count)),
            )
        }
    }

    pub(super) fn record(
        self,
        env: &RenderContext,
        rdg: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) {
        use AsyncStage::*;
        use Buffer::{
            ComputeStorageRead as Read, ComputeStorageReadWrite as Both,
            ComputeStorageWrite as Write,
        };
        let Resources {
            data,
            work,
            tiles,
            scratch,
        } = self.resources;
        let f = env.frame_buffers();
        let mut images = Vec::new();
        let access = match self.stage {
            Begin => Write,
            Filter => Read,
            Guide if IRRADIANCE => Read,
            _ => Both,
        };
        let mut buffers = vec![
            (rdg.track_buffer(f.camera_buf.handle), Read),
            (work.id, access),
        ];
        let relocates = IRRADIANCE && matches!(self.stage, Guide);
        if relocates || matches!(self.stage, Begin | Rank | Compact | Filter) {
            buffers.push((data.id, Both));
        } else if matches!(self.stage, Budget) {
            buffers.push((data.id, Read));
        }
        if relocates || matches!(self.stage, Rank | Compact) {
            buffers.push((
                rdg.track_buffer(f.feedback_buf.handle),
                Buffer::ComputeAtomicOverlap,
            ));
        }
        let slots = Groups([Resources::<IRRADIANCE>::VOLUME.cells.div_ceil(128), 1, 1]);
        let (name, pipeline, size) = match self.stage {
            Begin => {
                buffers.push((tiles.id, Write));
                (
                    pick::<IRRADIANCE>("RadianceBegin", "IrradianceBegin"),
                    self.pipes.begin,
                    slots,
                )
            }
            Mark | Guide => self.bind_mark_or_guide(env, rdg, bb, &mut images, &mut buffers),
            Rank => {
                buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
                (
                    pick::<IRRADIANCE>("RadianceRank", "IrradianceRank"),
                    self.pipes.rank,
                    slots,
                )
            }
            Budget => (
                pick::<IRRADIANCE>("RadianceBudget", "IrradianceBudget"),
                self.pipes.budget,
                Groups([1; 3]),
            ),
            Compact => (
                pick::<IRRADIANCE>("RadianceCompact", "IrradianceCompact"),
                self.pipes.compact,
                slots,
            ),
            Tiles => {
                buffers.push((tiles.id, Both));
                (
                    pick::<IRRADIANCE>("RadianceBuildTiles", "IrradianceBuildTiles"),
                    self.pipes.tiles,
                    Groups(dispatch_64(RC_MAX_UPDATES)),
                )
            }
            Filter => {
                buffers.push((scratch.id, Read));
                buffers.push((rdg.track_buffer(f.world_light_grid.handle), Read));
                rdg.mark_external_buffer_output(data.id);
                if IRRADIANCE {
                    bb.insert_slot::<FieldAtlas>(FieldAtlas { data, jobs: work });
                } else {
                    bb.insert_slot::<DirectionalCache>(DirectionalCache(data));
                }
                (
                    pick::<IRRADIANCE>("RadianceFilter", "IrradianceFilter"),
                    self.pipes.filter,
                    DispatchSize::indirect(work.id),
                )
            }
        };
        let cmd = size.command(pipeline, &self.pc, false);
        rdg.add_system(name, RdgQueue::AsyncCompute, images, buffers, cmd, false);
    }
}
