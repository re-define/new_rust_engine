//! Declarative Render Dependency Graph (RDG) Builder & Compiler:
//! - Tracks every image resource's Vulkan layout, pipeline stage, and access mask automatically
//! - Performs Dead-Pass Culling from declared graph outputs (disabled modules cost zero!)
//! - Emits batched `vkCmdPipelineBarrier2` plans and stitches Worker Secondary Command Buffers
//!   into an `RhiFramePacket` ready for the dedicated RHI Thread.

use crate::blackboard::RenderImageResource;
use engine_rhi_vulkan::{
    BarrierPlan, BufferBarrierDesc, CompiledPassSubmit, DynamicRenderingPassDesc, ImageBarrierDesc,
    RhiFramePacket, StagingCopyCmd,
};
use ash::vk;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RdgImageId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RdgUsage {
    ColorAttachmentWrite,
    DepthAttachmentWrite,
    DepthAttachmentReadOnly,
    ShaderSampledRead,
    ComputeStorageWrite,
    ComputeStorageReadWrite,
    TransferSrc,
    TransferDst,
    Present,
}

impl RdgUsage {
    pub fn vk_state(self) -> (vk::ImageLayout, vk::PipelineStageFlags2, vk::AccessFlags2) {
        match self {
            Self::ColorAttachmentWrite => (
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags2::COLOR_ATTACHMENT_WRITE | vk::AccessFlags2::COLOR_ATTACHMENT_READ,
            ),
            Self::DepthAttachmentWrite => (
                vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL,
                vk::PipelineStageFlags2::EARLY_FRAGMENT_TESTS
                    | vk::PipelineStageFlags2::LATE_FRAGMENT_TESTS,
                vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_WRITE
                    | vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_READ,
            ),
            Self::DepthAttachmentReadOnly => (
                vk::ImageLayout::DEPTH_READ_ONLY_OPTIMAL,
                vk::PipelineStageFlags2::FRAGMENT_SHADER | vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_SAMPLED_READ,
            ),
            Self::ShaderSampledRead => (
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::PipelineStageFlags2::COMPUTE_SHADER | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                vk::AccessFlags2::SHADER_SAMPLED_READ,
            ),
            Self::ComputeStorageWrite => (
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            Self::ComputeStorageReadWrite => (
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags2::COMPUTE_SHADER,
                vk::AccessFlags2::SHADER_STORAGE_READ | vk::AccessFlags2::SHADER_STORAGE_WRITE,
            ),
            Self::TransferSrc => (
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                vk::PipelineStageFlags2::COPY,
                vk::AccessFlags2::TRANSFER_READ,
            ),
            Self::TransferDst => (
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::PipelineStageFlags2::COPY,
                vk::AccessFlags2::TRANSFER_WRITE,
            ),
            Self::Present => (
                vk::ImageLayout::PRESENT_SRC_KHR,
                vk::PipelineStageFlags2::BOTTOM_OF_PIPE,
                vk::AccessFlags2::NONE,
            ),
        }
    }

    pub fn is_write(self) -> bool {
        matches!(
            self,
            Self::ColorAttachmentWrite
                | Self::DepthAttachmentWrite
                | Self::ComputeStorageWrite
                | Self::ComputeStorageReadWrite
                | Self::TransferDst
        )
    }
}

pub enum RdgPassKind {
    GraphicsSecondary {
        rendering: DynamicRenderingPassDesc,
        secondary_cmds: Vec<vk::CommandBuffer>,
    },
    Compute {
        pipeline: vk::Pipeline,
        push_constants: Vec<u8>,
        groups: [u32; 3],
    },
    ComputeIndirect {
        pipeline: vk::Pipeline,
        push_constants: Vec<u8>,
        args_buffer: vk::Buffer,
        args_offset: vk::DeviceSize,
    },
    CopyImageToBuffer {
        src_image: RdgImageId,
        dst_buffer: vk::Buffer,
    },
    BufferBarrier {
        barriers: Vec<BufferBarrierDesc>,
    },
    FillBuffer {
        buffer: vk::Buffer,
        value: u32,
    },
    CopyBuffer {
        src: vk::Buffer,
        dst: vk::Buffer,
        size: vk::DeviceSize,
    },
}

struct RdgPassNode {
    name: &'static str,
    accesses: Vec<(RdgImageId, RdgUsage)>,
    kind: RdgPassKind,
    pinned: bool,
}

#[derive(Clone, Copy, Debug)]
struct ImageStateTrack {
    res: RenderImageResource,
    layout: vk::ImageLayout,
    stage: vk::PipelineStageFlags2,
    access: vk::AccessFlags2,
}

#[derive(Clone, Debug, Default)]
pub struct RdgCompileReport {
    pub total_declared_passes: usize,
    pub executed_passes: usize,
    pub culled_dead_passes: usize,
    pub generated_barriers: usize,
}

pub struct RdgBuilder {
    images: Vec<ImageStateTrack>,
    passes: Vec<RdgPassNode>,
    external_outputs: HashSet<RdgImageId>,
}

pub type RdgBuildContext<'a> = RdgBuilder;

impl Default for RdgBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl RdgBuilder {
    pub fn new() -> Self {
        Self {
            images: Vec::new(),
            passes: Vec::new(),
            external_outputs: HashSet::new(),
        }
    }

    pub fn register_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: vk::ImageLayout,
    ) -> RdgImageId {
        let id = RdgImageId(self.images.len() as u32);
        self.images.push(ImageStateTrack {
            res,
            layout: initial_layout,
            stage: vk::PipelineStageFlags2::TOP_OF_PIPE,
            access: vk::AccessFlags2::NONE,
        });
        id
    }

    pub fn image_info(&self, id: RdgImageId) -> RenderImageResource {
        self.images[id.0 as usize].res
    }

    pub fn mark_external_output(&mut self, id: RdgImageId) {
        self.external_outputs.insert(id);
    }

    pub fn add_pass(
        &mut self,
        name: &'static str,
        accesses: Vec<(RdgImageId, RdgUsage)>,
        kind: RdgPassKind,
        pinned: bool,
    ) {
        self.passes.push(RdgPassNode {
            name,
            accesses,
            kind,
            pinned,
        });
    }

    /// Compile the declared RDG:
    /// 1. Backward reachability Dead-Pass Culling from `external_outputs` & `pinned` passes.
    /// 2. Automatic Vulkan 1.3 `vkCmdPipelineBarrier2` & `ImageLayout` transition synthesis.
    /// 3. Emits a ready-to-submit `RhiFramePacket` + diagnostic `RdgCompileReport`.
    pub fn compile(
        mut self,
        frame_index: u64,
        transfer_copies: Vec<StagingCopyCmd>,
        present_swapchain_image: Option<u32>,
    ) -> (RhiFramePacket, RdgCompileReport) {
        let total = self.passes.len();
        // 1. Dead-Pass Culling: trace backwards from external outputs & pinned passes
        let mut live_resources: HashSet<RdgImageId> = self.external_outputs.clone();
        let mut live_pass = vec![false; total];
        for i in (0..total).rev() {
            let p = &self.passes[i];
            let produces_live = p.pinned
                || p.accesses
                    .iter()
                    .any(|(id, u)| u.is_write() && live_resources.contains(id));
            if produces_live {
                live_pass[i] = true;
                for &(id, _) in &p.accesses {
                    live_resources.insert(id);
                }
            }
        }

        // 2. Synthesize exact Synchronization2 barriers for every surviving pass
        let mut compiled = Vec::new();
        let mut generated_barriers = 0usize;
        let mut executed = 0usize;
        let mut final_layouts: HashMap<RdgImageId, vk::ImageLayout> = HashMap::new();

        for (idx, pass) in self.passes.into_iter().enumerate() {
            if !live_pass[idx] {
                continue;
            }
            executed += 1;
            let mut barriers = BarrierPlan::default();
            for &(img_id, usage) in &pass.accesses {
                let track = &mut self.images[img_id.0 as usize];
                let (dst_layout, dst_stage, dst_access) = usage.vk_state();
                let needs_barrier = track.layout != dst_layout
                    || track.access != vk::AccessFlags2::NONE
                    || usage.is_write();
                if needs_barrier {
                    barriers.image_barriers.push(ImageBarrierDesc {
                        image: track.res.image,
                        aspect: track.res.aspect,
                        src_stage: track.stage,
                        src_access: track.access,
                        dst_stage,
                        dst_access,
                        old_layout: track.layout,
                        new_layout: dst_layout,
                    });
                    generated_barriers += 1;
                }
                track.layout = dst_layout;
                track.stage = dst_stage;
                track.access = dst_access;
                final_layouts.insert(img_id, dst_layout);
            }

            match pass.kind {
                RdgPassKind::GraphicsSecondary {
                    rendering,
                    secondary_cmds,
                } => compiled.push(CompiledPassSubmit::GraphicsSecondary {
                    name: pass.name,
                    barriers,
                    rendering,
                    secondary_cmds,
                }),
                RdgPassKind::Compute {
                    pipeline,
                    push_constants,
                    groups,
                } => compiled.push(CompiledPassSubmit::ComputeDispatch {
                    name: pass.name,
                    barriers,
                    pipeline,
                    push_constants,
                    groups,
                }),
                RdgPassKind::ComputeIndirect {
                    pipeline,
                    push_constants,
                    args_buffer,
                    args_offset,
                } => compiled.push(CompiledPassSubmit::ComputeDispatchIndirect {
                    name: pass.name,
                    barriers,
                    pipeline,
                    push_constants,
                    args_buffer,
                    args_offset,
                }),
                RdgPassKind::CopyImageToBuffer {
                    src_image,
                    dst_buffer,
                } => {
                    let info = self.images[src_image.0 as usize].res;
                    compiled.push(CompiledPassSubmit::CopyImageToBuffer {
                        name: pass.name,
                        barriers,
                        src_image: info.image,
                        src_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        dst_buffer,
                        extent: info.extent,
                    });
                }
                RdgPassKind::BufferBarrier {
                    barriers: buf_barriers,
                } => {
                    barriers.buffer_barriers.extend(buf_barriers);
                    compiled.push(CompiledPassSubmit::BarrierOnly {
                        name: pass.name,
                        barriers,
                    });
                }
                RdgPassKind::FillBuffer { buffer, value } => {
                    compiled.push(CompiledPassSubmit::FillBuffer {
                        name: pass.name,
                        barriers,
                        buffer,
                        value,
                    });
                }
                RdgPassKind::CopyBuffer { src, dst, size } => {
                    compiled.push(CompiledPassSubmit::CopyBuffer {
                        name: pass.name,
                        barriers,
                        src,
                        dst,
                        size,
                    });
                }
            }
        }

        let report = RdgCompileReport {
            total_declared_passes: total,
            executed_passes: executed,
            culled_dead_passes: total - executed,
            generated_barriers,
        };
        let packet = RhiFramePacket {
            frame_index,
            transfer_copies,
            image_copies: Vec::new(),
            passes: compiled,
            present_swapchain_image,
            present_blit_src: None,
        };
        (packet, report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rdg_dead_pass_culling_and_barrier_synthesis() {
        let mut rdg = RdgBuilder::new();
        let dummy = |handle: u64| RenderImageResource {
            image: vk::Image::from_raw(handle),
            view: vk::ImageView::null(),
            format: vk::Format::R16G16B16A16_SFLOAT,
            aspect: vk::ImageAspectFlags::COLOR,
            extent: vk::Extent3D { width: 64, height: 64, depth: 1 },
            sampled_slot: 0,
            storage_slot: 0,
        };
        use ash::vk::Handle;
        let a = rdg.register_image(dummy(1), vk::ImageLayout::UNDEFINED);
        let b = rdg.register_image(dummy(2), vk::ImageLayout::UNDEFINED);
        let dead = rdg.register_image(dummy(3), vk::ImageLayout::UNDEFINED);

        rdg.add_pass(
            "produce_a",
            vec![(a, RdgUsage::ComputeStorageWrite)],
            RdgPassKind::Compute { pipeline: vk::Pipeline::null(), push_constants: vec![], groups: [1, 1, 1] },
            false,
        );
        rdg.add_pass(
            "unused_debug_pass",
            vec![(dead, RdgUsage::ComputeStorageWrite)],
            RdgPassKind::Compute { pipeline: vk::Pipeline::null(), push_constants: vec![], groups: [1, 1, 1] },
            false,
        );
        rdg.add_pass(
            "consume_a_produce_b",
            vec![(a, RdgUsage::ShaderSampledRead), (b, RdgUsage::ComputeStorageWrite)],
            RdgPassKind::Compute { pipeline: vk::Pipeline::null(), push_constants: vec![], groups: [1, 1, 1] },
            false,
        );
        rdg.mark_external_output(b);

        let (packet, report) = rdg.compile(1, vec![], None);
        assert_eq!(report.total_declared_passes, 3);
        assert_eq!(report.executed_passes, 2);
        assert_eq!(report.culled_dead_passes, 1);
        assert!(report.generated_barriers >= 3);
        assert_eq!(packet.passes.len(), 2);
    }
}
