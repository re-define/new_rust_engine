//! SVT physical atlas pools, tile sources, descriptor backing entries, and 1x1 placeholders.

use super::encoding::{GpuVtDescriptor, TILE_GRACE, next_bias, unpack_svt_tile_key};
use crate::paging::PageLru;
use anyhow::{Context, Result};
use engine_assets::{
    CompressedFormat, CompressedTexture, SVT_TILE_STRIDE, SvtMipDesc, SvtTiledData,
};
use engine_rhi::{
    AccessFlags, BarrierPlan, BufferImageCopy, BufferUsage, Extent3D, Format, ImageAspect,
    ImageBarrierDesc, ImageHandle, ImageLayout, ImageUsage, RhiImageBinding, StageFlags,
};
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, GpuImage, MemoryClass, MemoryLocation, StagingImageRegion,
    StagingRingBuffer, VulkanDevice,
};
use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// Tracks the GPU frame lease for each physical virtual page so pages are never
/// evicted while still referenced by an in-flight GPU frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct PageLease {
    pub physical_page: u32,
    pub pinned: bool,
    pub last_used_timeline: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PoolKind {
    ColorSrgb = 0,
    NormalBc5 = 1,
    LinearUnorm = 2,
}

pub(super) struct SvtPhysicalPool {
    pub(super) atlas: GpuImage,
    pub(super) atlas_slot: u32,
    pub(super) tiles_per_row: u32,
    pub(super) capacity: u32,
    pub(super) free_tiles: Vec<u32>,
    /// Physical pages retired by `unload_texture`, held until GPU reaches `retire_timeline`.
    pub(super) pending_free_tiles: VecDeque<(u64, u32)>,
    pub(super) resident: HashMap<u32, PageLease>,
    /// Pinned tiles never enter the timeline queue.
    pub(super) lru: PageLru,
    mip_bias: f32,
}

impl SvtPhysicalPool {
    pub(super) fn new_uninitialized(
        device: &Arc<VulkanDevice>,
        name: &str,
        tiles_per_row: u32,
        vk_format: Format,
    ) -> Result<Self> {
        let dim = tiles_per_row * SVT_TILE_STRIDE;
        let capacity = tiles_per_row * tiles_per_row;
        let atlas = GpuImage::new_2d(
            Arc::clone(device),
            engine_rhi::RhiImageDesc {
                name,
                width: dim,
                height: dim,
                format: vk_format,
                usage: ImageUsage::TRANSFER_DST | ImageUsage::SAMPLED,
                aspect: ImageAspect::COLOR,
                mip_levels: 1,
                memory_class: MemoryClass::TexturePool as u8,
            },
        )?;
        let free_tiles: Vec<u32> = (0..capacity).rev().collect();
        Ok(Self {
            atlas,
            atlas_slot: u32::MAX,
            tiles_per_row,
            capacity,
            free_tiles,
            pending_free_tiles: VecDeque::new(),
            resident: HashMap::new(),
            lru: PageLru::default(),
            mip_bias: 0.0,
        })
    }

    pub(super) fn reclaim_retired_tiles(&mut self, completed: u64) {
        while let Some(&(retire_tl, page)) = self.pending_free_tiles.front() {
            if retire_tl <= completed {
                self.pending_free_tiles.pop_front();
                self.free_tiles.push(page);
            } else {
                break;
            }
        }
    }

    pub(super) fn alloc_or_evict(&mut self, completed: u64) -> Option<(u32, Option<u32>)> {
        self.reclaim_retired_tiles(completed);
        if let Some(t) = self.free_tiles.pop() {
            return Some((t, None));
        }
        let key = self.lru.take_oldest(completed, |_| true)?;
        let evicted = self.resident.remove(&key)?;
        Some((
            evicted.physical_page,
            unpack_svt_tile_key(key).map(|(v, _, _, _)| v),
        ))
    }

    pub(super) fn update_residency(&mut self, frame: u64) -> f32 {
        // Each non-root tile has exactly one LRU entry. The bias is nonnegative
        // and monotone in visible tiles, so a zero upper bound needs no scan.
        let resident = self.resident.len();
        let locked = resident - self.lru.len();
        let upper = next_bias(self.mip_bias, resident, locked, self.capacity);
        self.mip_bias = if upper == 0.0 {
            upper
        } else {
            let recent = frame.saturating_sub(TILE_GRACE);
            let visible = self
                .resident
                .values()
                .filter(|lease| lease.last_used_timeline >= recent || lease.pinned)
                .count();
            next_bias(self.mip_bias, visible, locked, self.capacity)
        };
        self.mip_bias
    }

    /// Acquire or reuse a physical slot, copy bordered tile bytes into `staging`, append the
    /// atlas upload region, and update residency/pinning/LRU state.
    pub(super) fn stage_tile_slot(
        &mut self,
        spec: TileStageSpec,
        tile_bytes: &[u8],
        staging: &mut StagingRingBuffer,
        regions: &mut Vec<StagingImageRegion>,
    ) -> Result<TileStageOutcome> {
        let existing = self.resident.get(&spec.key).copied();
        let Some((phys_tile, evicted_vt)) = existing
            .map(|p| (p.physical_page, None))
            .or_else(|| self.alloc_or_evict(spec.oldest_evict_tl))
        else {
            return Ok(TileStageOutcome {
                staged: false,
                evicted_vt: None,
            });
        };
        let Some(alloc) = staging.allocate_and_write(tile_bytes, 16)? else {
            if existing.is_none() {
                self.free_tiles.push(phys_tile);
            }
            return Ok(TileStageOutcome {
                staged: false,
                evicted_vt,
            });
        };

        let atlas_x = ((phys_tile % self.tiles_per_row) * SVT_TILE_STRIDE) as i32;
        let atlas_y = ((phys_tile / self.tiles_per_row) * SVT_TILE_STRIDE) as i32;
        regions.push(StagingImageRegion {
            buffer_offset: alloc.offset,
            mip_level: 0,
            dst_offset: [atlas_x, atlas_y, 0],
            extent: Extent3D {
                width: SVT_TILE_STRIDE,
                height: SVT_TILE_STRIDE,
                depth: 1,
            },
        });

        self.resident.insert(
            spec.key,
            PageLease {
                physical_page: phys_tile,
                pinned: spec.pin,
                last_used_timeline: spec.cur_tl,
            },
        );
        if !spec.pin {
            self.lru.touch(
                spec.key,
                spec.mip,
                existing.map(|p| p.last_used_timeline),
                spec.cur_tl,
            );
        }
        Ok(TileStageOutcome {
            staged: true,
            evicted_vt,
        })
    }
}

pub(super) struct TileStageSpec {
    pub(super) key: u32,
    pub(super) mip: u32,
    pub(super) pin: bool,
    pub(super) cur_tl: u64,
    pub(super) oldest_evict_tl: u64,
}

pub(super) struct TileStageOutcome {
    pub(super) staged: bool,
    pub(super) evicted_vt: Option<u32>,
}

/// Render-thread request for one bordered 136x136 tile, in the target atlas format.
/// A producer should return immediately. Returning None keeps the parent visible.
#[derive(Clone, Copy, Debug)]
pub struct RuntimeTileRequest {
    pub mip: u32,
    pub x: u32,
    pub y: u32,
    pub format: CompressedFormat,
}

pub type RuntimeTileProducer = Box<dyn Fn(RuntimeTileRequest) -> Option<Vec<u8>> + Send + Sync>;

pub(super) enum TileSource {
    Baked(SvtTiledData),
    Runtime {
        mips: Vec<SvtMipDesc>,
        format: CompressedFormat,
        produce: RuntimeTileProducer,
    },
}

impl TileSource {
    pub(super) fn mips(&self) -> &[SvtMipDesc] {
        match self {
            Self::Baked(t) => &t.mips,
            Self::Runtime { mips, .. } => mips,
        }
    }

    pub(super) fn tile(&self, mip: u32, x: u32, y: u32) -> Option<Cow<'_, [u8]>> {
        let m = self.mips().get(mip as usize)?;
        if x >= m.tiles_x || y >= m.tiles_y {
            return None;
        }
        match self {
            Self::Baked(t) => t.tile_bytes(mip, x, y).map(Cow::Borrowed),
            Self::Runtime {
                format, produce, ..
            } => {
                let data = produce(RuntimeTileRequest {
                    mip,
                    x,
                    y,
                    format: *format,
                })?;
                (data.len() == format.svt_tile_bytes()).then_some(Cow::Owned(data))
            }
        }
    }
}

pub(super) enum VtBacking {
    Direct {
        image: GpuImage,
        target_slot: u32,
    },
    Tiled {
        pool: PoolKind,
        source: TileSource,
        page_base: u32,
        page_count: u32,
    },
}

pub(super) struct VirtualTextureEntry {
    pub(super) registered: u64,
    pub(super) backing: VtBacking,
    pub(super) desc: GpuVtDescriptor,
}

pub(super) struct PendingDirectUpload {
    pub(super) vt_id: u32,
    pub(super) target_slot: u32,
    pub(super) image: ImageHandle,
    pub(super) target_flags: u32,
    pub(super) compressed: CompressedTexture,
}

/// Retired GPU demand and the consuming simulation frame.
pub struct TileFeedback<'a> {
    pub keys: &'a [(u32, u32)],
    /// Registration serial saved when the GPU produced these requests.
    pub serial: u64,
    /// Consumer frame, independent of the GPU submission timeline.
    pub frame: u64,
}

/// Create all 3 startup 1×1 placeholders + transition all 3 SVT physical pools in ONE batched
/// GPU submission (eliminating 6 redundant startup `immediate_submit` fence stalls!).
pub(super) fn init_pools_and_placeholders(
    device: &Arc<VulkanDevice>,
    bindless: &BindlessHeap,
    pools: &mut [SvtPhysicalPool; 3],
    vt_table: (engine_rhi::BufferHandle, u64),
    svt_pt: (engine_rhi::BufferHandle, u64),
    specs: [(&str, [u8; 4]); 3],
) -> Result<[(GpuImage, u32); 3]> {
    let mut stage = GpuBuffer::new(
        Arc::clone(device),
        MemoryClass::Upload,
        "Stage1x1Batch",
        48,
        BufferUsage::TRANSFER_SRC,
        MemoryLocation::CpuToGpu,
    )?;
    let mut imgs = Vec::with_capacity(3);
    for (i, (name, rgba)) in specs.into_iter().enumerate() {
        stage.write_mapped(i * 16, &rgba)?;
        imgs.push(GpuImage::new_2d(
            Arc::clone(device),
            engine_rhi::RhiImageDesc {
                name,
                width: 1,
                height: 1,
                format: Format::R8G8B8A8Unorm,
                usage: ImageUsage::TRANSFER_DST | ImageUsage::SAMPLED,
                aspect: ImageAspect::COLOR,
                mip_levels: 1,
                memory_class: MemoryClass::Texture as u8,
            },
        )?);
    }
    device.immediate_submit(|enc| {
        enc.fill_buffer(vt_table.0, 0, vt_table.1, 0xFFFF_FFFF);
        enc.fill_buffer(svt_pt.0, 0, svt_pt.1, 0);
        let mut pre_barriers = Vec::with_capacity(6);
        for p in pools.iter() {
            pre_barriers.push(ImageBarrierDesc::full_range(
                p.atlas.handle,
                ImageAspect::COLOR,
                (
                    StageFlags::TOP_OF_PIPE,
                    AccessFlags::NONE,
                    ImageLayout::Undefined,
                ),
                (
                    StageFlags::COMPUTE_SHADER | StageFlags::FRAGMENT_SHADER,
                    AccessFlags::SHADER_SAMPLED_READ,
                    ImageLayout::ShaderReadOnlyOptimal,
                ),
            ));
        }
        for img in &imgs {
            pre_barriers.push(ImageBarrierDesc::full_range(
                img.handle,
                ImageAspect::COLOR,
                (
                    StageFlags::TOP_OF_PIPE,
                    AccessFlags::NONE,
                    ImageLayout::Undefined,
                ),
                (
                    StageFlags::COPY,
                    AccessFlags::TRANSFER_WRITE,
                    ImageLayout::TransferDstOptimal,
                ),
            ));
        }
        enc.pipeline_barrier(&BarrierPlan {
            image_barriers: pre_barriers,
            ..Default::default()
        });
        for (i, img) in imgs.iter().enumerate() {
            enc.copy_buffer_to_image(
                stage.handle,
                img.handle,
                ImageLayout::TransferDstOptimal,
                &[BufferImageCopy::color_2d((i * 16) as u64, 1, 1)],
            );
        }
        let post_barriers = imgs
            .iter()
            .map(|img| {
                ImageBarrierDesc::full_range(
                    img.handle,
                    ImageAspect::COLOR,
                    (
                        StageFlags::COPY,
                        AccessFlags::TRANSFER_WRITE,
                        ImageLayout::TransferDstOptimal,
                    ),
                    (
                        StageFlags::COMPUTE_SHADER | StageFlags::FRAGMENT_SHADER,
                        AccessFlags::SHADER_SAMPLED_READ,
                        ImageLayout::ShaderReadOnlyOptimal,
                    ),
                )
            })
            .collect();
        enc.pipeline_barrier(&BarrierPlan {
            image_barriers: post_barriers,
            ..Default::default()
        });
    })?;
    let sampled =
        |img: &GpuImage| RhiImageBinding::sampled(img.view, ImageLayout::ShaderReadOnlyOptimal);
    let mut bindings = [
        sampled(&pools[0].atlas),
        sampled(&pools[1].atlas),
        sampled(&pools[2].atlas),
        sampled(&imgs[0]),
        sampled(&imgs[1]),
        sampled(&imgs[2]),
    ];
    bindless
        .register_images(&mut bindings)
        .context("registering SVT pools and placeholders")?;
    let mut slots = bindings.into_iter().map(|b| b.sampled_slot);
    for pool in pools {
        pool.atlas_slot = slots.next().unwrap();
    }
    let mut it = imgs.into_iter().zip(slots);
    Ok([it.next().unwrap(), it.next().unwrap(), it.next().unwrap()])
}
