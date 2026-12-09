//! Decoupled Virtual Texture Subsystem (`VirtualTextureSystem` + `GpuVtDescriptor`).
//!
//! Strictly separates:
//! 1. **Logical Texture Assets** (`AssetId` -> opaque `VirtualTextureId` stored inside `GpuMaterial`)
//! 2. **GPU Virtual Texture Descriptor Table** (`GpuVtDescriptor[MAX_VIRTUAL_TEXTURES]` via BDA)
//! 3. **Physical Texture Cache & Hardware Mipmap Storage** (`GpuImage` + `BindlessHeap` sampled slots)
//!
//! Geometry shaders NEVER reference textures (except thin optional alpha-cutout checks).
//! Material shaders (`render-material::material_resolve.slang`) sample exclusively through
//! `virtual_texture.slang` using opaque `VirtualTextureId` handles and analytic `ddx/ddy` gradients,
//! emitting 8×8 subsampled SVT residency feedback into the 64 KiB physical tile pool!

use anyhow::Result;
use ash::vk;
use bytemuck::{Pod, Zeroable};
use engine_assets::{AssetRegistry, TextureAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi_vulkan::{BindlessHeap, GpuBuffer, GpuImage, VulkanDevice};
use gpu_allocator::MemoryLocation;
use std::collections::HashMap;
use std::sync::Arc;

pub const VT_FLAG_SRGB: u32 = 1 << 0;
pub const VT_FLAG_NORMAL_MAP: u32 = 1 << 1;
pub const VT_FLAG_SURFACE_PALETTE: u32 = 1 << 2;
pub const VT_FLAG_RESIDENT: u32 = 1 << 3;

/// 32-byte GPU Virtual Texture Descriptor matching `GpuVtDescriptor` in `shaders/virtual_texture.slang`.
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuVtDescriptor {
    /// Physical sampled image index inside `BindlessHeap` (`u32::MAX` if not yet resident).
    pub physical_slot: u32,
    pub width: u32,
    pub height: u32,
    pub mip_levels: u32,
    /// Virtual tile grid & SVT page base for streaming virtual texture feedback!
    pub vt_page_base: u32,
    pub tile_grid_x: u32,
    pub tile_grid_y: u32,
    pub flags: u32,
}
const _: () = assert!(std::mem::size_of::<GpuVtDescriptor>() == 32);

pub struct VirtualTextureEntry {
    pub asset_id: AssetId,
    pub image: GpuImage,
    pub desc: GpuVtDescriptor,
}

/// Decoupled Virtual Texture & Physical Cache Manager owned by the Render Thread.
pub struct VirtualTextureSystem {
    device: Arc<VulkanDevice>,
    bindless: Arc<BindlessHeap>,
    asset_to_vt: HashMap<AssetId, u32>,
    entries: Vec<VirtualTextureEntry>,
    /// Persistent host-visible BDA descriptor table (`GpuVtDescriptor[MAX_VIRTUAL_TEXTURES]`).
    pub vt_table_buf: GpuBuffer,
}

impl VirtualTextureSystem {
    pub const MAX_VIRTUAL_TEXTURES: usize = 2_048;

    pub fn new(device: Arc<VulkanDevice>, bindless: Arc<BindlessHeap>) -> Result<Self> {
        let table_bytes = (Self::MAX_VIRTUAL_TEXTURES * std::mem::size_of::<GpuVtDescriptor>()) as u64;
        let mut vt_table_buf = GpuBuffer::new(
            Arc::clone(&device),
            "VirtualTextureDescTable",
            table_bytes,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        let empty = vec![
            GpuVtDescriptor {
                physical_slot: u32::MAX,
                ..Default::default()
            };
            Self::MAX_VIRTUAL_TEXTURES
        ];
        vt_table_buf.write_mapped(0, bytemuck::cast_slice(&empty))?;

        Ok(Self {
            device,
            bindless,
            asset_to_vt: HashMap::new(),
            entries: Vec::new(),
            vt_table_buf,
        })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn table_bda(&self) -> u64 {
        self.vt_table_buf.device_address
    }

    /// Resolve a logical texture `AssetId` into an opaque `VirtualTextureId` (`0..MAX_VIRTUAL_TEXTURES`),
    /// uploading its physical mip-chained `GpuImage` and publishing its `GpuVtDescriptor` on first use.
    pub fn resolve_or_upload(
        &mut self,
        id: AssetId,
        assets: &AssetRegistry,
        flags: u32,
    ) -> Result<u32> {
        if let Some(&vt_id) = self.asset_to_vt.get(&id) {
            return Ok(vt_id);
        }
        let Some(tex) = assets.get(AssetHandle::<TextureAsset>::new(id)) else {
            return Ok(u32::MAX);
        };
        if self.entries.len() >= Self::MAX_VIRTUAL_TEXTURES {
            return Ok(u32::MAX);
        }

        let mut stage = GpuBuffer::new(
            Arc::clone(&self.device),
            "StageVtTex",
            tex.rgba8.len() as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            MemoryLocation::CpuToGpu,
        )?;
        stage.write_mapped(0, &tex.rgba8)?;

        let gen_mips = tex.width > 8 && tex.height > 8 && (flags & VT_FLAG_SURFACE_PALETTE) == 0;
        let mip_levels = if gen_mips {
            (tex.width.max(tex.height) as f32).log2().floor() as u32 + 1
        } else {
            1
        };

        let img = GpuImage::new_2d(
            Arc::clone(&self.device),
            &tex.name,
            tex.width,
            tex.height,
            vk::Format::R8G8B8A8_UNORM,
            vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::SAMPLED,
            vk::ImageAspectFlags::COLOR,
            mip_levels,
        )?;

        self.device.immediate_submit(|cmd| {
            let b1 = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::TOP_OF_PIPE)
                .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .image(img.handle)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: mip_levels,
                    base_array_layer: 0,
                    layer_count: 1,
                })];
            let dep1 = vk::DependencyInfo::default().image_memory_barriers(&b1);
            let region = [vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(img.extent)];
            unsafe {
                self.device.device.cmd_pipeline_barrier2(cmd, &dep1);
                self.device.device.cmd_copy_buffer_to_image(
                    cmd,
                    stage.handle,
                    img.handle,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &region,
                );
            }

            let mut mip_w = tex.width as i32;
            let mut mip_h = tex.height as i32;
            for mip in 1..mip_levels {
                let b_src = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(vk::PipelineStageFlags2::BLIT)
                    .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .image(img.handle)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: mip - 1,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    })];
                let dep_src = vk::DependencyInfo::default().image_memory_barriers(&b_src);
                let next_w = (mip_w / 2).max(1);
                let next_h = (mip_h / 2).max(1);
                let blit = [vk::ImageBlit::default()
                    .src_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: mip - 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .src_offsets([
                        vk::Offset3D { x: 0, y: 0, z: 0 },
                        vk::Offset3D { x: mip_w, y: mip_h, z: 1 },
                    ])
                    .dst_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: mip,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .dst_offsets([
                        vk::Offset3D { x: 0, y: 0, z: 0 },
                        vk::Offset3D { x: next_w, y: next_h, z: 1 },
                    ])];
                let b_done = [vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::BLIT)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_READ)
                    .dst_stage_mask(
                        vk::PipelineStageFlags2::COMPUTE_SHADER
                            | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                    )
                    .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                    .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .image(img.handle)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: mip - 1,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 1,
                    })];
                let dep_done = vk::DependencyInfo::default().image_memory_barriers(&b_done);
                unsafe {
                    self.device.device.cmd_pipeline_barrier2(cmd, &dep_src);
                    self.device.device.cmd_blit_image(
                        cmd,
                        img.handle,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        img.handle,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &blit,
                        vk::Filter::LINEAR,
                    );
                    self.device.device.cmd_pipeline_barrier2(cmd, &dep_done);
                }
                mip_w = next_w;
                mip_h = next_h;
            }

            let b_last = [vk::ImageMemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::ALL_TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(
                    vk::PipelineStageFlags2::COMPUTE_SHADER
                        | vk::PipelineStageFlags2::FRAGMENT_SHADER,
                )
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .image(img.handle)
                .subresource_range(vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: mip_levels - 1,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                })];
            let dep_last = vk::DependencyInfo::default().image_memory_barriers(&b_last);
            unsafe {
                self.device.device.cmd_pipeline_barrier2(cmd, &dep_last);
            }
        })?;

        let physical_slot = self
            .bindless
            .register_sampled_image(img.view, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        let vt_id = self.entries.len() as u32;
        let tile_grid_x = (tex.width / 256).max(1);
        let tile_grid_y = (tex.height / 256).max(1);
        let desc = GpuVtDescriptor {
            physical_slot,
            width: tex.width,
            height: tex.height,
            mip_levels,
            vt_page_base: vt_id,
            tile_grid_x,
            tile_grid_y,
            flags: flags | VT_FLAG_RESIDENT,
        };
        let byte_off = (vt_id as usize) * std::mem::size_of::<GpuVtDescriptor>();
        self.vt_table_buf
            .write_mapped(byte_off, bytemuck::bytes_of(&desc))?;
        self.entries.push(VirtualTextureEntry {
            asset_id: id,
            image: img,
            desc,
        });
        self.asset_to_vt.insert(id, vt_id);
        Ok(vt_id)
    }
}
