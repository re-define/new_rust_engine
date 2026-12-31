//! Build one transfer batch. Keep physical page ownership, uploads and
//! descriptor publication on the render thread. Disk jobs never own a slot.
use super::encoding::TILE_GRACE;
use super::pool::{TileFeedback, TileSource, TileStageSpec, VtBacking};
use super::{GpuVtDescriptor, VirtualTextureSystem, unpack_svt_tile_key};
use crate::paging::PageBudgets;
use anyhow::{Context, Result};
use engine_rhi::{BufferHandle, Extent3D, ImageLayout};
use engine_rhi_vulkan::{
    StagingCopyCmd, StagingImageCopyCmd, StagingImageRegion, StagingRingBuffer,
};
use std::borrow::Cow;

/// Leave room in the staging ring for all modified page tables and descriptors,
/// including alignment and one ring wrap.
const TABLE_STAGING_RESERVE: u64 = (VirtualTextureSystem::SVT_PAGE_TABLE_CAPACITY * 8
    + VirtualTextureSystem::MAX_VIRTUAL_TEXTURES * size_of::<GpuVtDescriptor>())
    as u64;

#[derive(Clone, Copy)]
enum Origin {
    Priority,
    Feedback { weight: u32, serial: u64 },
    Ready(u64),
}

struct TileUploads<'a> {
    staging: &'a mut StagingRingBuffer,
    budgets: PageBudgets,
    frame: u64,
    timeline: u64,
    completed: u64,
    regions: [Vec<StagingImageRegion>; 3],
    uploaded: u32,
    runtime: u32,
}

impl VirtualTextureSystem {
    pub fn tick_svt_feedback_and_uploads(
        &mut self,
        feedback: TileFeedback<'_>,
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        completed_tl: u64,
        budgets: PageBudgets,
    ) -> Result<(Vec<StagingCopyCmd>, Vec<StagingImageCopyCmd>)> {
        for pool in &mut self.pools {
            pool.reclaim_retired_tiles(completed_tl);
        }
        let mut images = self.stage_direct(staging)?;
        let mut tiles = TileUploads {
            staging,
            budgets,
            frame: feedback.frame,
            timeline: cur_tl,
            completed: completed_tl,
            regions: Default::default(),
            uploaded: 0,
            runtime: 0,
        };
        self.stats.misses = 0;
        self.stats.evicted = 0;

        // Give roots and runtime invalidations first access to staging.
        // Renew demand even if the upload budget is exhausted. Ready pages
        // can then install without waiting for the next sparse feedback hit.
        let ready = self.reads.poll(feedback.frame);
        for key in std::mem::take(&mut self.priority_svt_tiles) {
            self.stage_tile(key, Origin::Priority, &mut tiles)?;
        }
        for &(key, weight) in feedback.keys {
            self.stage_tile(
                key,
                Origin::Feedback {
                    weight,
                    serial: feedback.serial,
                },
                &mut tiles,
            )?;
        }
        for (key, generation) in ready {
            self.stage_tile(key, Origin::Ready(generation), &mut tiles)?;
        }
        self.reads.issue(feedback.frame, budgets.texture_uploads)?;
        self.stats.tiles_uploaded_this_frame = tiles.uploaded;
        for (pool, regions) in self.pools.iter().zip(tiles.regions) {
            if !regions.is_empty() {
                images.push(StagingImageCopyCmd {
                    src_buffer: tiles.staging.buffer.handle,
                    dst_image: pool.atlas.handle,
                    mip_levels: 1,
                    old_layout: ImageLayout::ShaderReadOnlyOptimal,
                    regions,
                });
            }
        }
        let buffers = self.stage_tables(staging, cur_tl)?;
        if !images.is_empty() || !buffers.is_empty() {
            staging.mark_submitted(cur_tl);
        }
        // Full but cold caches must not force permanently blurry mips.
        self.stats.residency_mip_bias = self
            .pools
            .iter_mut()
            .map(|p| p.update_residency(cur_tl))
            .fold(0.0f32, f32::max);
        self.stats.tiles_resident = self.pools.iter().map(|p| p.resident.len() as u32).sum();
        self.stats.feedback_unique_requests = feedback.keys.len() as u32;
        Ok((buffers, images))
    }

    fn stage_direct(
        &mut self,
        staging: &mut StagingRingBuffer,
    ) -> Result<Vec<StagingImageCopyCmd>> {
        let mut img_copies = Vec::new();
        while let Some(front) = self.pending_direct.front() {
            let Some(alloc) = staging.allocate_and_write(&front.compressed.data, 16)? else {
                break;
            };
            let up = self.pending_direct.pop_front().unwrap();
            let regions: Vec<StagingImageRegion> = up
                .compressed
                .mips
                .iter()
                .enumerate()
                .map(|(mip_idx, m)| StagingImageRegion {
                    buffer_offset: alloc.offset + m.byte_offset,
                    mip_level: mip_idx as u32,
                    dst_offset: [0, 0, 0],
                    extent: Extent3D {
                        width: m.width.max(1),
                        height: m.height.max(1),
                        depth: 1,
                    },
                })
                .collect();
            let mip_levels = regions.len().max(1) as u32;
            img_copies.push(StagingImageCopyCmd {
                src_buffer: alloc.buffer,
                dst_image: up.image,
                mip_levels,
                old_layout: ImageLayout::Undefined,
                regions,
            });
            if let Some(Some(entry)) = self.entries.get_mut(up.vt_id as usize) {
                entry.desc.physical_slot = up.target_slot;
                entry.desc.flags = up.target_flags;
                self.dirty_vt_descs.insert(up.vt_id);
            }
        }

        Ok(img_copies)
    }

    fn stage_tile(
        &mut self,
        key: u32,
        origin: Origin,
        uploads: &mut TileUploads<'_>,
    ) -> Result<()> {
        let from_gpu = matches!(origin, Origin::Feedback { .. });
        let Some((vt_id, mip, tx, ty)) = unpack_svt_tile_key(key) else {
            return Ok(());
        };
        let Some(Some(entry)) = self.entries.get(vt_id as usize) else {
            return Ok(());
        };
        let VtBacking::Tiled { pool, source, .. } = &entry.backing else {
            return Ok(());
        };
        match origin {
            Origin::Feedback { serial, .. } if entry.registered > serial => return Ok(()),
            Origin::Ready(g) if entry.registered != g => return Ok(()),
            _ => {}
        }
        // Priority requests have no external producer to resubmit them.
        // Ready bytes stay in TileReads until installed, retired or expired.
        let mut defer = || {
            if matches!(origin, Origin::Priority) {
                self.priority_svt_tiles.push_back(key);
            }
            Ok(())
        };
        let cur_tl = uploads.timeline;
        let completed_tl = uploads.completed;
        let pool_idx = *pool as usize;
        let root_mip = source.mips().len() as u32 - 1;
        let pin_this = mip == root_mip;

        let refresh = self.runtime_refresh.contains(&key);
        if !refresh && let Some(lease) = self.pools[pool_idx].resident.get_mut(&key) {
            let previous = std::mem::replace(&mut lease.last_used_timeline, cur_tl);
            if !pin_this {
                self.pools[pool_idx]
                    .lru
                    .touch(key, mip, Some(previous), cur_tl);
            }
            if from_gpu {
                self.stats.cache_hits += 1;
            }
            return Ok(());
        }

        self.stats.misses += u32::from(from_gpu);
        if !matches!(origin, Origin::Ready(_))
            && let TileSource::Baked(t) = source
            && let Some(location) = t.file_block(mip, tx, ty)
        {
            let priority = match origin {
                Origin::Feedback { weight, .. } => 32u32.saturating_add(weight),
                _ => 1,
            };
            self.reads
                .request(key, entry.registered, location, priority, uploads.frame);
            return Ok(());
        }
        let runtime = matches!(source, TileSource::Runtime { .. });
        let full = if runtime {
            uploads.runtime >= uploads.budgets.runtime_texture_uploads
        } else {
            uploads.uploaded - uploads.runtime >= uploads.budgets.texture_uploads
        };
        if (!pin_this || refresh) && full {
            return defer();
        }

        let outcome = {
            let tile_bytes = match origin {
                Origin::Ready(g) => self.reads.ready(key, g).map(Cow::Borrowed),
                _ => source.tile(mip, tx, ty),
            };
            let Some(tile_bytes) = tile_bytes else {
                return defer();
            };
            if uploads.staging.available_bytes()
                < TABLE_STAGING_RESERVE + 2 * tile_bytes.len() as u64
            {
                return defer();
            }
            let oldest_evict_tl = if pin_this {
                completed_tl
            } else {
                completed_tl.min(cur_tl.saturating_sub(TILE_GRACE))
            };
            self.pools[pool_idx].stage_tile_slot(
                TileStageSpec {
                    key,
                    mip,
                    pin: pin_this,
                    cur_tl,
                    oldest_evict_tl,
                },
                &tile_bytes,
                uploads.staging,
                &mut uploads.regions[pool_idx],
            )?
        };
        if let Some(ev) = outcome.evicted_vt {
            self.stats.evicted += 1;
            self.dirty_pt_vts.insert(ev);
        }
        if !outcome.staged {
            return defer();
        }

        if matches!(origin, Origin::Ready(_)) {
            self.reads.installed(key, uploads.frame);
        }
        self.runtime_refresh.remove(&key);
        self.dirty_pt_vts.insert(vt_id);
        uploads.uploaded += 1;
        uploads.runtime += u32::from(runtime);

        Ok(())
    }

    // A material can reference a recycled VT id immediately. Publish its
    // descriptor and fresh page table in the same batch, even before the root fits.
    fn stage_tables(
        &mut self,
        staging: &mut StagingRingBuffer,
        timeline: u64,
    ) -> Result<Vec<StagingCopyCmd>> {
        let mut pending_pts = std::mem::take(&mut self.dirty_pt_vts);
        let result = self.stage_table_batch(staging, timeline, &pending_pts);
        if result.is_ok() {
            self.dirty_vt_descs.clear();
        } else {
            self.dirty_pt_vts.append(&mut pending_pts);
        }
        result
    }

    fn stage_table_batch(
        &mut self,
        staging: &mut StagingRingBuffer,
        timeline: u64,
        pending_pts: &std::collections::BTreeSet<u32>,
    ) -> Result<Vec<StagingCopyCmd>> {
        let mut copies = Vec::with_capacity(pending_pts.len() + self.dirty_vt_descs.len());
        // At most one overflow allocation per submission. Slices are disjoint,
        // and only page-table writes need padding before the next 16-byte start.
        let spill_limit = u64::from(self.page_ranges.used()) * 4
            + pending_pts.len() as u64 * 16
            + (self.dirty_vt_descs.len() * size_of::<GpuVtDescriptor>()) as u64;
        let mut spill = None;
        let mut copy = |dst_buffer: BufferHandle, dst_offset: u64, bytes: &[u8]| -> Result<()> {
            let alloc = if let Some(alloc) = staging.allocate_and_write(bytes, 16)? {
                alloc
            } else {
                let extra = match &mut spill {
                    Some(extra) => extra,
                    None => spill.insert(StagingRingBuffer::new(
                        staging.buffer.device.clone(),
                        spill_limit,
                    )?),
                };
                extra
                    .allocate_and_write(bytes, 16)?
                    .context("VT table spill exceeded reserved space")?
            };
            copies.push(StagingCopyCmd {
                src_buffer: alloc.buffer,
                src_offset: alloc.offset,
                dst_buffer,
                dst_offset,
                size: alloc.size,
            });
            Ok(())
        };
        for &vt_id in pending_pts {
            if let Some((base, count)) = self.rebuild_vt_page_table_slice(vt_id) {
                let slice = &self.svt_page_table_cpu[base as usize..(base + count) as usize];
                copy(
                    self.svt_page_table_buf.handle,
                    u64::from(base) * 4,
                    bytemuck::cast_slice(slice),
                )?;
            }
        }

        for &vt_id in &self.dirty_vt_descs {
            let desc = self
                .entries
                .get(vt_id as usize)
                .and_then(|o| o.as_ref())
                .map(|e| e.desc)
                .unwrap_or(GpuVtDescriptor {
                    physical_slot: u32::MAX,
                    ..Default::default()
                });
            copy(
                self.vt_table_buf.handle,
                u64::from(vt_id) * (size_of::<GpuVtDescriptor>() as u64),
                bytemuck::bytes_of(&desc),
            )?;
        }
        if let Some(extra) = spill {
            self.deletions.push(timeline, extra.buffer);
        }
        Ok(copies)
    }
}
