//! Per-packet command stream and compiled pass auditing for [`ResourceFrame`].

use super::{Key, ResourceFrame, ResourceSite};
use crate::{CompiledPassSubmit, RhiFramePacket, mega::AccelerationBuild};
use anyhow::{Context, Result, ensure};
use engine_rhi::{ImageLayout, WHOLE_SIZE};

impl ResourceFrame {
    pub(super) fn inspect_commands(&mut self, packet: &RhiFramePacket) -> Result<()> {
        let copy = ResourceSite::new("Uploads", "BufferCopy", "Transfer");
        for c in &packet.transfer_copies {
            self.range(
                Key::Buffer(c.src_buffer.as_raw()),
                c.src_offset,
                c.size,
                copy,
                false,
            )?;
            self.range(
                Key::Buffer(c.dst_buffer.as_raw()),
                c.dst_offset,
                c.size,
                copy,
                true,
            )?;
        }
        for c in &packet.image_copies {
            let queue = if c.old_layout == ImageLayout::Undefined {
                "Transfer"
            } else {
                "Graphics"
            };
            let site = ResourceSite::new("Uploads", "ImageCopy", queue);
            self.image(c.dst_image, site, true)?;
            let layout = self.image_info(c.dst_image)?;
            ensure!(
                c.mip_levels <= layout.mips && !c.regions.is_empty(),
                "{site:?}: invalid mip range or empty upload"
            );
            for region in &c.regions {
                ensure!(
                    region.mip_level < c.mip_levels,
                    "{site:?}: invalid mip level {}",
                    region.mip_level
                );
                self.range(
                    Key::Buffer(c.src_buffer.as_raw()),
                    region.buffer_offset,
                    layout
                        .bytes(region.mip_level, region.dst_offset, region.extent)
                        .with_context(|| format!("{site:?} uploading {:?}", c.dst_image))?,
                    site,
                    false,
                )?;
            }
        }
        for batch in &packet.batches {
            for pass in &batch.passes {
                self.audit_compiled_pass(batch.queue, pass)?;
            }
        }
        if let Some((image, _)) = packet.present_blit_src {
            self.image(
                image,
                ResourceSite::new("Present", "Blit", "Graphics"),
                false,
            )?;
        }
        Ok(())
    }

    pub(crate) fn audit_compiled_pass(
        &mut self,
        queue_kind: crate::RhiQueueKind,
        pass: &CompiledPassSubmit,
    ) -> Result<()> {
        let queue = match queue_kind {
            crate::RhiQueueKind::Graphics => "Graphics",
            crate::RhiQueueKind::AsyncCompute => "Compute",
            crate::RhiQueueKind::Transfer => "Transfer",
        };
        let site = |name| ResourceSite::new("RHI", name, queue);
        use CompiledPassSubmit::*;
        match pass {
            External { name, images, .. } => {
                for &(image, view, write) in images {
                    self.image(image, site(name), write)?;
                    self.touch(Key::View(view.as_raw()), site(name), write)?;
                }
            }
            Acceleration { name, build, .. } => {
                let vk_build = build
                    .as_any()
                    .downcast_ref::<AccelerationBuild>()
                    .context("expected Vulkan AccelerationBuild")?;
                vk_build.validate(self, site(name))?;
            }
            GraphicsSecondary { rendering, .. } => {
                for a in rendering
                    .color_attachments
                    .iter()
                    .chain(rendering.depth_attachment.iter())
                {
                    self.touch(Key::View(a.view.as_raw()), site("Attachment"), true)?;
                }
            }
            ComputeDispatchIndirect {
                name,
                args_buffer,
                args_offset,
                ..
            } => {
                self.range(
                    Key::Buffer(args_buffer.as_raw()),
                    *args_offset,
                    12,
                    site(name),
                    false,
                )?;
            }
            CopyImageToBuffer {
                name,
                src_image,
                dst_buffer,
                extent,
                ..
            } => {
                self.image(*src_image, site(name), false)?;
                let bytes = self.image_info(*src_image)?.bytes(0, [0; 3], *extent)?;
                self.range(Key::Buffer(dst_buffer.as_raw()), 0, bytes, site(name), true)?;
            }
            ClearColorImage { name, image, .. } => {
                self.image(*image, site(name), true)?;
            }
            CopyBuffer {
                name,
                src,
                src_offset,
                dst,
                dst_offset,
                size,
                ..
            } => {
                self.range(
                    Key::Buffer(src.as_raw()),
                    *src_offset,
                    *size,
                    site(name),
                    false,
                )?;
                self.range(
                    Key::Buffer(dst.as_raw()),
                    *dst_offset,
                    *size,
                    site(name),
                    true,
                )?;
            }
            FillBuffer {
                name,
                buffer,
                offset,
                size,
                ..
            } => {
                if *offset == 0 && *size == WHOLE_SIZE {
                    self.buffer(*buffer, site(name), true)?;
                } else {
                    self.range(
                        Key::Buffer(buffer.as_raw()),
                        *offset,
                        *size,
                        site(name),
                        true,
                    )?;
                }
            }
            ComputeDispatch { .. }
            | ParallelSecondary { .. }
            | BarrierOnly { .. }
            | SetSplitEvent { .. }
            | WaitSplitEvent { .. } => {}
        }
        Ok(())
    }
}
