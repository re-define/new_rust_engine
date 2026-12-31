//! Virtual texture registration, prefetching, invalidation, retirement, and page-table rebuilds.

use super::VirtualTextureSystem;
use super::encoding::{
    FADE_SHIFT, GpuVtDescriptor, VT_FLAG_BC5, VT_FLAG_HW_SRGB, VT_FLAG_NORMAL_MAP,
    VT_FLAG_RESIDENT, VT_FLAG_SRGB, VT_FLAG_TILED_SVT, advance_refinement, pack_svt_page_entry,
    pack_svt_tile_key, pack_vt_flags, unpack_svt_tile_key,
};
use super::pool::{
    PendingDirectUpload, PoolKind, RuntimeTileProducer, TileSource, VirtualTextureEntry, VtBacking,
};
use anyhow::{Context, Result};
use engine_assets::{
    AssetRegistry, CompressedFormat, SvtMipDesc, TextureAsset, TextureUsage,
    load_or_compress_texture,
};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::{Format, ImageAspect, ImageLayout, ImageUsage};
use engine_rhi_vulkan::{GpuImage, MemoryClass};
use std::sync::Arc;

impl VirtualTextureSystem {
    /// Register a generated tile source. It shares descriptors, root pinning,
    /// feedback and ancestor fallback with baked textures, with a separate budget.
    pub fn register_runtime_texture(
        &mut self,
        id: AssetId,
        width: u32,
        height: u32,
        usage: TextureUsage,
        srgb: bool,
        produce: RuntimeTileProducer,
    ) -> Result<u32> {
        let mips = SvtMipDesc::pyramid(width, height)?;
        anyhow::ensure!(
            usage != TextureUsage::LutPalette,
            "lookup tables require direct textures"
        );
        anyhow::ensure!(
            !self.asset_to_vt.contains_key(&(id, usage)),
            "texture already registered"
        );
        let mut flags = match usage {
            TextureUsage::NormalMap => VT_FLAG_NORMAL_MAP,
            role if role.is_color() && srgb => VT_FLAG_SRGB,
            _ => 0,
        };
        let format = if !self.device.supports_bc_compression {
            CompressedFormat::Rgba8Unorm
        } else if flags & VT_FLAG_NORMAL_MAP != 0 {
            flags |= VT_FLAG_BC5;
            CompressedFormat::Bc5Unorm
        } else if flags & VT_FLAG_SRGB != 0 {
            flags |= VT_FLAG_HW_SRGB;
            CompressedFormat::Bc7Srgb
        } else {
            CompressedFormat::Bc7Unorm
        };
        let vt_id = self
            .allocate_id()
            .ok_or_else(|| anyhow::anyhow!("VT descriptor table full"))?;
        let source = TileSource::Runtime {
            mips,
            format,
            produce,
        };
        self.register_tiles(id, vt_id, usage, flags, source, [0; 16])
    }

    fn register_tiles(
        &mut self,
        id: AssetId,
        vt_id: u32,
        usage: TextureUsage,
        flags: u32,
        source: TileSource,
        response: [u16; 16],
    ) -> Result<u32> {
        let mips = source.mips();
        let root_mip = mips.len() as u32 - 1;
        let page_count = mips[root_mip as usize].first_tile_index + 1;
        let Some(page_base) = self.page_ranges.reserve(page_count) else {
            self.free_vt_ids.push(vt_id);
            anyhow::bail!(
                "no contiguous slice of {page_count} VT pages ({} of {} entries in use)",
                self.page_ranges.used(),
                Self::SVT_PAGE_TABLE_CAPACITY
            );
        };
        self.dirty_pt_vts.insert(vt_id);
        let pool_kind = match usage {
            TextureUsage::NormalMap => PoolKind::NormalBc5,
            role if role.is_color() && flags & VT_FLAG_SRGB != 0 => PoolKind::ColorSrgb,
            _ => PoolKind::LinearUnorm,
        };
        let pool = &self.pools[pool_kind as usize];
        self.priority_svt_tiles
            .push_front(pack_svt_tile_key(vt_id, root_mip, 0, 0));
        if root_mip > 0 && pool.free_tiles.len() > pool.capacity as usize / 2 {
            let m = mips[root_mip as usize - 1];
            for y in 0..m.tiles_y {
                for x in 0..m.tiles_x {
                    self.priority_svt_tiles
                        .push_back(pack_svt_tile_key(vt_id, root_mip - 1, x, y));
                }
            }
        }
        let desc = GpuVtDescriptor {
            physical_slot: pool.atlas_slot,
            width: mips[0].width,
            height: mips[0].height,
            mip_levels: root_mip + 1,
            vt_page_base: page_base,
            cutoff: u32::from(usage.cutoff()),
            _pad: 0,
            response,
            flags: pack_vt_flags(
                flags | VT_FLAG_TILED_SVT | VT_FLAG_RESIDENT,
                pool.tiles_per_row,
                vt_id,
            ),
        };
        if let TileSource::Baked(t) = &source {
            self.reads.stats.source_bytes += t.resident_bytes();
            self.reads.stats.full_tile_bytes +=
                u64::from(t.total_tiles) * u64::from(t.tile_byte_size);
            self.reads.stats.startup_bytes += t.startup_bytes();
        }
        self.registration_serial += 1;
        self.entries[vt_id as usize] = Some(VirtualTextureEntry {
            registered: self.registration_serial,
            backing: VtBacking::Tiled {
                pool: pool_kind,
                source,
                page_base,
                page_count,
            },
            desc,
        });
        self.asset_to_vt.insert((id, usage), vt_id);
        self.dirty_vt_descs.insert(vt_id);
        Ok(vt_id)
    }

    /// Resolve a logical image and role. Palettes and images fitting in
    /// one tile use a dedicated texture. Larger images share an atlas and
    /// retain a pinned root even when optional detail cannot be read.
    pub fn resolve_or_upload(
        &mut self,
        id: AssetId,
        assets: &AssetRegistry,
        usage: TextureUsage,
    ) -> Result<u32> {
        if let Some(&vt_id) = self.asset_to_vt.get(&(id, usage)) {
            return Ok(vt_id);
        }
        let Some(tex) = assets.get(AssetHandle::<TextureAsset>::new(id)) else {
            return Ok(u32::MAX);
        };

        let (mut compressed, _cache_hit) = load_or_compress_texture(
            &tex,
            usage,
            self.device.supports_bc_compression,
            &self.vtex_dirs,
        )?;
        let vt_id = self
            .allocate_id()
            .with_context(|| format!("VT descriptor table full resolving '{}'", tex.name))?;

        let mut base_flags = 0u32;
        if usage.is_color() && tex.srgb {
            base_flags |= VT_FLAG_SRGB;
        }
        if usage == TextureUsage::NormalMap {
            base_flags |= VT_FLAG_NORMAL_MAP;
        }
        let extra_fmt_flags = match compressed.format {
            CompressedFormat::Rgba8Unorm => 0,
            CompressedFormat::Bc7Srgb => VT_FLAG_HW_SRGB,
            CompressedFormat::Bc7Unorm => 0,
            CompressedFormat::Bc5Unorm => VT_FLAG_BC5,
        };

        if let Some(svt) = compressed.tiled_svt.take() {
            return self.register_tiles(
                id,
                vt_id,
                usage,
                base_flags | extra_fmt_flags,
                TileSource::Baked(svt),
                compressed.response,
            );
        }

        // Direct small texture (`<= 128×128` or `LutPalette`) uploaded via Transfer Queue DMA!
        let vk_format = match compressed.format {
            CompressedFormat::Rgba8Unorm => Format::R8G8B8A8Unorm,
            CompressedFormat::Bc7Srgb => Format::Bc7SrgbBlock,
            CompressedFormat::Bc7Unorm => Format::Bc7UnormBlock,
            CompressedFormat::Bc5Unorm => Format::Bc5UnormBlock,
        };
        let mip_levels = compressed.mips.len().max(1) as u32;
        let (img, target_slot) = GpuImage::new_2d(
            Arc::clone(&self.device),
            engine_rhi::RhiImageDesc {
                name: &tex.name,
                width: compressed.width,
                height: compressed.height,
                format: vk_format,
                usage: ImageUsage::TRANSFER_DST | ImageUsage::SAMPLED,
                aspect: ImageAspect::COLOR,
                mip_levels,
                memory_class: MemoryClass::Texture as u8,
            },
        )
        .and_then(|img| {
            let slot = self
                .bindless
                .register_sampled_image(img.view, ImageLayout::ShaderReadOnlyOptimal)?;
            Ok((img, slot))
        })
        .with_context(|| format!("creating direct texture '{}'", tex.name))
        .inspect_err(|_| self.free_vt_ids.push(vt_id))?;
        let placeholder_slot = match usage {
            TextureUsage::NormalMap => self.placeholder_normal_slot,
            TextureUsage::LinearData => self.placeholder_orm_slot,
            TextureUsage::Color | TextureUsage::Cutout(_) | TextureUsage::LutPalette => {
                self.placeholder_white_slot
            }
        };
        let target_flags = pack_vt_flags(base_flags | extra_fmt_flags | VT_FLAG_RESIDENT, 0, vt_id);
        let desc = GpuVtDescriptor {
            physical_slot: placeholder_slot,
            width: tex.width,
            height: tex.height,
            mip_levels,
            vt_page_base: 0,
            cutoff: u32::from(usage.cutoff()),
            _pad: 0,
            response: compressed.response,
            flags: pack_vt_flags(base_flags, 0, vt_id),
        };
        let img_handle = img.handle;
        self.registration_serial += 1;
        self.entries[vt_id as usize] = Some(VirtualTextureEntry {
            registered: self.registration_serial,
            backing: VtBacking::Direct {
                image: img,
                target_slot,
            },
            desc,
        });
        self.asset_to_vt.insert((id, usage), vt_id);
        self.dirty_vt_descs.insert(vt_id);
        self.pending_direct.push_back(PendingDirectUpload {
            vt_id,
            target_slot,
            image: img_handle,
            target_flags,
            compressed,
        });
        Ok(vt_id)
    }

    /// Only registrations made during this render-thread call are unpublished.
    /// Existing bindings can still be referenced by other materials or in-flight frames.
    pub(crate) fn resolve_bindings<const N: usize>(
        &mut self,
        keys: [(AssetId, TextureUsage); N],
        assets: &AssetRegistry,
    ) -> Result<[u32; N]> {
        let before = self.registration_serial;
        let mut textures = [u32::MAX; N];
        for (out, (id, usage)) in textures.iter_mut().zip(keys) {
            if !id.is_valid() {
                continue;
            }
            *out = self.resolve_or_upload(id, assets, usage).inspect_err(|_| {
                if self.registration_serial == before {
                    return;
                }
                for key in keys {
                    if let Some(&vt_id) = self.asset_to_vt.get(&key)
                        && let Some(entry) = &self.entries[vt_id as usize]
                        && entry.registered > before
                    {
                        self.unload_texture(key.0, key.1, 0);
                    }
                }
                self.bindless.reclaim_completed(0);
                self.deletions.collect(0);
            })?;
        }
        Ok(textures)
    }

    /// UE 5.10 HLOD prewarm helper: enqueue non-resident coarse SVT tiles for `(id, usage)`
    /// matching `requested_pixels = min(ScreenPixels * 2.0, 2048)` without flooding the priority queue.
    pub fn prefetch_for_pixels(&mut self, id: AssetId, usage: TextureUsage, requested_pixels: f32) {
        const MAX_PREFETCH_QUEUE: usize = 128;
        if self.priority_svt_tiles.len() >= MAX_PREFETCH_QUEUE || !requested_pixels.is_finite() {
            return;
        }
        let Some(&vt_id) = self.asset_to_vt.get(&(id, usage)) else {
            return;
        };
        let Some(Some(entry)) = self.entries.get(vt_id as usize) else {
            return;
        };
        let VtBacking::Tiled { pool, source, .. } = &entry.backing else {
            return;
        };
        let mips = source.mips();
        if mips.is_empty() {
            return;
        }
        let max_dim = entry.desc.width.max(entry.desc.height).max(1) as f32;
        let root_mip = (mips.len() - 1) as u32;
        let mut target_mip = ((max_dim / requested_pixels.clamp(1.0, 2048.0))
            .log2()
            .floor()
            .max(0.0) as u32)
            .min(root_mip);
        // Step coarser until the mip grid fits inside a bounded 4x4 prewarm footprint.
        while target_mip < root_mip {
            let m = mips[target_mip as usize];
            if m.tiles_x.saturating_mul(m.tiles_y) <= 16 {
                break;
            }
            target_mip += 1;
        }
        let m = mips[target_mip as usize];
        let pool_resident = &self.pools[*pool as usize].resident;
        for ty in 0..m.tiles_y {
            for tx in 0..m.tiles_x {
                if self.priority_svt_tiles.len() >= MAX_PREFETCH_QUEUE {
                    return;
                }
                let key = pack_svt_tile_key(vt_id, target_mip, tx, ty);
                if !pool_resident.contains_key(&key) {
                    self.priority_svt_tiles.push_back(key);
                }
            }
        }
    }

    /// Refresh resident runtime tiles in place as new data becomes available.
    /// Offscreen pages need no work until they are requested again.
    pub fn invalidate_runtime_texture(&mut self, id: AssetId, usage: TextureUsage) {
        let Some(&vt_id) = self.asset_to_vt.get(&(id, usage)) else {
            return;
        };
        let Some(entry) = &self.entries[vt_id as usize] else {
            return;
        };
        let VtBacking::Tiled {
            pool,
            source: TileSource::Runtime { .. },
            ..
        } = &entry.backing
        else {
            return;
        };
        for &key in self.pools[*pool as usize].resident.keys() {
            if unpack_svt_tile_key(key).is_some_and(|(v, _, _, _)| v == vt_id)
                && self.runtime_refresh.insert(key)
            {
                self.priority_svt_tiles.push_back(key);
            }
        }
    }

    /// Runtime producers have independent owners and may share a material binding.
    pub(crate) fn release_asset(&mut self, id: AssetId, usage: TextureUsage, timeline: u64) {
        if let Some(&vt) = self.asset_to_vt.get(&(id, usage))
            && let Some(entry) = &self.entries[vt as usize]
            && !matches!(
                entry.backing,
                VtBacking::Tiled {
                    source: TileSource::Runtime { .. },
                    ..
                }
            )
        {
            self.unload_texture(id, usage, timeline);
        }
    }

    /// Safely retire & unload a registered texture using timeline-gated `DeferredDeletionQueue`
    /// and `BindlessHeap::retire_sampled_image` (zero GPU use-after-free!).
    pub fn unload_texture(&mut self, id: AssetId, usage: TextureUsage, retire_timeline: u64) {
        let Some(vt_id) = self.asset_to_vt.remove(&(id, usage)) else {
            return;
        };
        let Some(entry) = self.entries.get_mut(vt_id as usize).and_then(Option::take) else {
            return;
        };
        if let VtBacking::Tiled {
            source: TileSource::Baked(t),
            ..
        } = &entry.backing
        {
            self.reads.retire(entry.registered);
            self.reads.stats.source_bytes -= t.resident_bytes();
            self.reads.stats.full_tile_bytes -=
                u64::from(t.total_tiles) * u64::from(t.tile_byte_size);
        }
        self.pending_direct.retain(|p| p.vt_id != vt_id);
        let unrelated = |k: &u32| unpack_svt_tile_key(*k).is_none_or(|(v, _, _, _)| v != vt_id);
        self.priority_svt_tiles.retain(unrelated);
        self.runtime_refresh.retain(unrelated);
        self.dirty_pt_vts.remove(&vt_id);
        self.dirty_vt_descs.insert(vt_id);
        match entry.backing {
            VtBacking::Direct { image, target_slot } => {
                self.bindless
                    .retire_sampled_image(target_slot, retire_timeline);
                self.deletions.push(retire_timeline, image);
            }
            VtBacking::Tiled {
                pool,
                page_base,
                page_count,
                ..
            } => {
                let p = &mut self.pools[pool as usize];
                let keys_to_free: Vec<u32> = p
                    .resident
                    .keys()
                    .copied()
                    .filter(|&k| unpack_svt_tile_key(k).is_some_and(|(v, _, _, _)| v == vt_id))
                    .collect();
                for k in keys_to_free {
                    p.pinned.remove(&k);
                    if let Some(lease) = p.resident.remove(&k) {
                        if let Some((_, mip, _, _)) = unpack_svt_tile_key(k) {
                            p.lru.remove(k, mip, lease.last_used_timeline);
                        }
                        p.pending_free_tiles
                            .push_back((retire_timeline, lease.physical_page));
                    }
                }
                let start = page_base as usize;
                let end = (start + page_count as usize).min(self.svt_page_table_cpu.len());
                self.svt_page_table_cpu[start..end].fill(0);
                self.page_ranges.release(page_base, page_count);
            }
        }
        self.free_vt_ids.push(vt_id);
    }

    /// Walk coarse to fine. A missing child inherits the nearest live
    /// ancestor including its refinement state in one page-table lookup.
    pub(super) fn rebuild_vt_page_table_slice(&mut self, vt_id: u32) -> Option<(u32, u32)> {
        let entry = self.entries.get(vt_id as usize)?.as_ref()?;
        let VtBacking::Tiled {
            pool,
            source,
            page_base,
            page_count,
        } = &entry.backing
        else {
            return None;
        };
        let p = &self.pools[*pool as usize];
        let base = *page_base as usize;
        let mip_cnt = source.mips().len();
        let mut blending = false;
        for m in (0..mip_cnt).rev() {
            let cur = source.mips()[m];
            let cur_off = base + cur.first_tile_index as usize;
            let parent_desc = source.mips().get(m + 1);
            for ty in 0..cur.tiles_y {
                for tx in 0..cur.tiles_x {
                    let key = pack_svt_tile_key(vt_id, m as u32, tx, ty);
                    let dst = cur_off + (ty * cur.tiles_x + tx) as usize;
                    let val = if let Some(lease) = p.resident.get(&key) {
                        let ptx = lease.physical_page % p.tiles_per_row;
                        let pty = lease.physical_page / p.tiles_per_row;
                        let page = pack_svt_page_entry(ptx, pty, m as u32);
                        if matches!(source, TileSource::Baked(_)) {
                            let entry = advance_refinement(self.svt_page_table_cpu[dst], page);
                            blending |= (entry >> FADE_SHIFT) != 0;
                            entry
                        } else {
                            // Runtime producers replace content in place and
                            // have their own update semantics.
                            page
                        }
                    } else if let Some(par) = parent_desc {
                        let ptx = (tx >> 1).min(par.tiles_x - 1);
                        let pty = (ty >> 1).min(par.tiles_y - 1);
                        let par_idx = base
                            + par.first_tile_index as usize
                            + (pty * par.tiles_x + ptx) as usize;
                        self.svt_page_table_cpu[par_idx]
                    } else {
                        0
                    };
                    self.svt_page_table_cpu[dst] = val;
                }
            }
        }
        if blending {
            self.dirty_pt_vts.insert(vt_id);
        }
        Some((*page_base, *page_count))
    }
}
