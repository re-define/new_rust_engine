//! Systematic UE6-modeled Runtime Virtual Texturing (RVT):
//! - `RvtWorld` ECS resource managing world-space RVT volumes, static/dynamic decals & stamps,
//!   world-space `RvtDirtyRect` invalidation, and `RequestPreload` hints (mirrors UE6
//!   `URuntimeVirtualTextureComponent` & `FRuntimeVirtualTextureSceneProxy`).
//! - `RuntimeVirtualTexture` CPU page table, `(frame << 4) + mip` child-before-parent LRU
//!   eviction, `DirtyPagesKeptMapped` in-place rebaking, and ancestor fallback propagation.
//! - Shared `GpuRvtStamp` (64 B), `GpuRvtVolume` (96 B), and `GpuRvtVolumeTable` (400 B) ABI
//!   matching `shaders/common.slang` and `shaders/virtual_texture.slang`.

use crate::vt::pack_svt_page_entry;
use crate::layout::rvt::{MAX_BAKES_PER_FRAME, MAX_STAMPS, MAX_VOLUMES};
use crate::paging::PageLru;
use bytemuck::{Pod, Zeroable};
use engine_assets::{SVT_TILE_BORDER, SVT_TILE_INNER};
use glam::DVec3;
use std::collections::{HashMap, HashSet, VecDeque};

/// Mirrors UE6 `r.VT.RVT.DirtyPagesKeptMappedFrames = 8`: dirty resident tiles stay mapped
/// in the GPU page table while re-baking in-place so footsteps and season shifts never flicker.
pub const RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES: u64 = 8;

/// Opaque handle to a registered world-space Runtime Virtual Texture volume (`0..RVT_MAX_VOLUMES`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RvtVolumeId(pub u16);

/// Mirrors UE6 `ERuntimeVirtualTextureMaterialType`: physical layer stack layout for an RVT volume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum RvtMaterialType {
    /// 2 physical layers: `Layer 0 = BaseColor + Mask`, `Layer 1 = OctNormalXY + Roughness + Metallic`.
    BaseColorNormalRoughness,
    /// 1 physical layer: `Layer 2 = RGBA16F (BaseWorldHeight, CarvedDispDelta, CavityAO, Valid)`.
    WorldHeightDisplacement,
    /// Unified 3-layer stack sharing one page table & feedback channel (Surface + WorldHeight/Displacement).
    #[default]
    SurfaceAndHeight,
}

impl RvtMaterialType {
    #[inline]
    pub const fn has_surface(self) -> bool {
        matches!(self, Self::BaseColorNormalRoughness | Self::SurfaceAndHeight)
    }

    #[inline]
    pub const fn has_height(self) -> bool {
        matches!(self, Self::WorldHeightDisplacement | Self::SurfaceAndHeight)
    }
}

/// Dynamic GPU brush / decal overlay kind evaluated inside `cs_rvt_finalize` (`shaders/rvt_bake.slang`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum RvtStampKind {
    /// Concave elliptical snow boot pit + pushed-up surrounding snow bank + cavity AO + cool trench tint.
    SnowFootprint = 0,
    /// Zero-overdraw world-space color / roughness decal (dirt footpaths, clover patches, mud, scorch marks).
    ColorDecal = 1,
    /// Oriented wheel / hoof track groove with side berms and subtle mud darkening.
    TrackGroove = 2,
    /// Smooth radial/elliptical world-height & AO sculpt brush.
    HeightSculpt = 3,
}

/// 64-byte GPU dynamic stamp / decal record matching `GpuRvtStamp` in `shaders/common.slang`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
#[repr(C)]
pub struct GpuRvtStamp {
    /// xy = world center XZ (m), zw = oriented half-extents `(along_m, across_m)`.
    pub center_extents: [f32; 4],
    /// xy = normalized forward dir XZ, z = depth_m (signed) or blend strength, w = rim_m or edge softness.
    pub dir_strength: [f32; 4],
    /// rgb = linear albedo / tint color, w = roughness override (`< 0` preserves underlying roughness).
    pub color_rough: [f32; 4],
    /// x = `RvtStampKind as u32 as f32`, y = target volume bitmask, z = cavity_ao_strength, w = extra.
    pub meta: [f32; 4],
}
const _: () = assert!(std::mem::size_of::<GpuRvtStamp>() == 64);

impl GpuRvtStamp {
    /// Directional winter snow boot impression: deep elliptical pit + displaced outer snow rim + cavity AO.
    #[allow(clippy::too_many_arguments)]
    pub fn snow_footprint(
        vol: RvtVolumeId,
        center_xz: [f32; 2],
        dir_xz: [f32; 2],
        half_length_m: f32,
        half_width_m: f32,
        pit_depth_m: f32,
        rim_height_m: f32,
        cavity_ao: f32,
    ) -> Self {
        let len = (dir_xz[0] * dir_xz[0] + dir_xz[1] * dir_xz[1]).sqrt().max(1e-4);
        Self {
            center_extents: [center_xz[0], center_xz[1], half_length_m.max(0.05), half_width_m.max(0.05)],
            dir_strength: [dir_xz[0] / len, dir_xz[1] / len, -pit_depth_m.abs(), rim_height_m.abs()],
            color_rough: [0.64, 0.78, 1.14, 0.44],
            meta: [
                RvtStampKind::SnowFootprint as u32 as f32,
                (1u32 << (vol.0 & 3)) as f32,
                cavity_ao.clamp(0.0, 0.95),
                0.0,
            ],
        }
    }

    /// Zero-overdraw world-space color/roughness decal baked directly into RVT Surface tiles.
    #[allow(clippy::too_many_arguments)]
    pub fn color_decal(
        vol: RvtVolumeId,
        center_xz: [f32; 2],
        dir_xz: [f32; 2],
        half_length_m: f32,
        half_width_m: f32,
        blend: f32,
        softness: f32,
        color_rgb: [f32; 3],
        roughness: f32,
    ) -> Self {
        let len = (dir_xz[0] * dir_xz[0] + dir_xz[1] * dir_xz[1]).sqrt().max(1e-4);
        Self {
            center_extents: [center_xz[0], center_xz[1], half_length_m.max(0.05), half_width_m.max(0.05)],
            dir_strength: [dir_xz[0] / len, dir_xz[1] / len, blend.clamp(0.0, 1.0), softness.clamp(0.05, 1.0)],
            color_rough: [color_rgb[0], color_rgb[1], color_rgb[2], roughness],
            meta: [
                RvtStampKind::ColorDecal as u32 as f32,
                (1u32 << (vol.0 & 3)) as f32,
                0.0,
                0.0,
            ],
        }
    }

    /// Smooth grass / foliage trampling impression baked into RVT `HeightDisp.z` (`cavity_ao`)
    /// without carving terrain height (`disp_delta = 0`), driving GPU foliage flattening along trails.
    pub fn grass_trample(
        vol: RvtVolumeId,
        center_xz: [f32; 2],
        dir_xz: [f32; 2],
        radius_m: f32,
        strength: f32,
    ) -> Self {
        let len = (dir_xz[0] * dir_xz[0] + dir_xz[1] * dir_xz[1])
            .sqrt()
            .max(1e-4);
        let r = radius_m.max(0.15);
        Self {
            center_extents: [center_xz[0], center_xz[1], r, r * 0.85],
            dir_strength: [dir_xz[0] / len, dir_xz[1] / len, 0.0, 0.0],
            color_rough: [1.0, 1.0, 1.0, -1.0],
            meta: [
                RvtStampKind::HeightSculpt as u32 as f32,
                (1u32 << (vol.0 & 3)) as f32,
                strength.clamp(0.0, 0.92),
                0.0,
            ],
        }
    }

    /// Conservative world-space XZ dirty rectangle covering this stamp including outer rim/berm.
    pub fn world_dirty_rect(&self) -> RvtDirtyRect {
        let r = self.center_extents[2].max(self.center_extents[3]) * 2.1 + 0.25;
        RvtDirtyRect::from_center_radius(
            [f64::from(self.center_extents[0]), f64::from(self.center_extents[1])],
            f64::from(r),
        )
    }
}

/// 96-byte GPU descriptor for one active RVT volume (matches `GpuRvtVolume` in `shaders/common.slang`).
#[derive(Clone, Copy, Debug, Default, Pod, Zeroable)]
#[repr(C)]
pub struct GpuRvtVolume {
    /// xy = world_origin_xz, zw = (1.0 / world_size_m, world_size_m)
    pub world_bounds: [f32; 4],
    /// x = virtual_resolution, y = mip_count, z = phys_tiles_per_row, w = feedback_vt_id
    pub dims_and_id: [u32; 4],
    /// x = color_atlas_slot, y = normal_rough_atlas_slot, z = height_disp_atlas_slot, w = flags
    pub atlas_slots_flags: [u32; 4],
    /// x = height_min_y, y = height_max_y, z = surface_blend_height_m, w = stamp_count
    pub height_and_blend: [f32; 4],
    pub page_table_bda: u64,
    pub stamps_bda: u64,
    pub reserved0: u64,
    pub reserved1: u64,
}
const _: () = assert!(std::mem::size_of::<GpuRvtVolume>() == 96);

/// 400-byte per-frame GPU table of all active RVT volumes (`cam.rvt_table_bda`).
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuRvtVolumeTable {
    pub volume_count: u32,
    pub active_surface_vol: u32,
    pub active_height_vol: u32,
    pub pad0: u32,
    pub volumes: [GpuRvtVolume; MAX_VOLUMES as usize],
}
const _: () = assert!(std::mem::size_of::<GpuRvtVolumeTable>() == 400);

impl Default for GpuRvtVolumeTable {
    fn default() -> Self {
        Self {
            volume_count: 0,
            active_surface_vol: u32::MAX,
            active_height_vol: u32::MAX,
            pad0: 0,
            volumes: [GpuRvtVolume::default(); MAX_VOLUMES as usize],
        }
    }
}

/// Configuration for one Runtime Virtual Texture surface mapped onto a world-space XZ footprint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RvtConfig {
    /// World-space XZ minimum corner covered by virtual UV `(0, 0)` (meters).
    pub world_origin_xz: [f64; 2],
    /// World-space span covered by virtual UV `[0, 1]^2` (meters).
    pub world_size_m: f32,
    /// Virtual mip-0 pixel resolution along each axis (power of two, e.g. `8192` or `16384`).
    pub virtual_resolution: u32,
    /// Physical cache width/height in `136×136` tiles (e.g. `16` -> 256 physical tiles).
    pub physical_tiles_per_row: u32,
    /// Maximum runtime pages baked per frame to bound GPU raster/compute cost.
    pub max_bakes_per_frame: usize,
}

impl Default for RvtConfig {
    fn default() -> Self {
        Self {
            world_origin_xz: [-1024.0, -1024.0],
            world_size_m: 2048.0,
            virtual_resolution: 16_384,
            physical_tiles_per_row: 16,
            max_bakes_per_frame: MAX_BAKES_PER_FRAME as usize,
        }
    }
}

impl RvtConfig {
    #[inline]
    pub fn mip0_tiles(&self) -> u32 {
        (self.virtual_resolution / SVT_TILE_INNER)
            .clamp(1, 128)
            .next_power_of_two()
            .min(128)
    }

    #[inline]
    pub fn mip_count(&self) -> u8 {
        (self.mip0_tiles().ilog2() + 1) as u8
    }

    #[inline]
    pub fn tiles_at_mip(&self, mip: u8) -> u32 {
        (self.mip0_tiles() >> u32::from(mip)).max(1)
    }

    #[inline]
    pub fn physical_capacity(&self) -> u32 {
        self.physical_tiles_per_row.max(1) * self.physical_tiles_per_row.max(1)
    }
}

/// Full declarative descriptor for one world-space RVT volume registered in `RvtWorld`.
#[derive(Clone, Debug, PartialEq)]
pub struct RvtVolumeDesc {
    pub name: String,
    pub material_type: RvtMaterialType,
    pub config: RvtConfig,
    /// Orthographic top-down baking Y range `[min_y, max_y]` in world meters.
    pub height_bounds_y: [f32; 2],
    /// Vertical height distance (meters) over which props/boulders smoothly blend into terrain RVT.
    pub surface_blend_height_m: f32,
}

impl Default for RvtVolumeDesc {
    fn default() -> Self {
        Self {
            name: "WorldTerrainRvt".into(),
            material_type: RvtMaterialType::SurfaceAndHeight,
            config: RvtConfig::default(),
            height_bounds_y: [-40.0, 200.0],
            surface_blend_height_m: 0.42,
        }
    }
}

/// Proactive preload request mirroring UE6 `FRuntimeVirtualTextureSceneProxy::RequestPreload`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RvtPreloadRequest {
    pub volume: RvtVolumeId,
    pub center_xz: [f64; 2],
    pub radius_m: f64,
    pub min_mip: u8,
}

/// Per-frame immutable RVT snapshot transferred from Game Thread (`RvtWorld`) -> Render Thread.
#[derive(Clone, Debug, Default)]
pub struct RvtFramePacket {
    pub volumes: Vec<RvtVolumeDesc>,
    pub dirty_rects: Vec<(RvtVolumeId, RvtDirtyRect)>,
    pub full_invalidations: Vec<RvtVolumeId>,
    pub preloads: Vec<RvtPreloadRequest>,
    pub stamps: Vec<GpuRvtStamp>,
    pub camera_world_xz: [f64; 2],
}

impl RvtFramePacket {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.volumes.is_empty()
    }
}

/// World-level ECS resource managing all Runtime Virtual Texture volumes, decals/stamps,
/// dirty-rect invalidation, and proactive camera/actor tile preloading.
#[derive(Default)]
pub struct RvtWorld {
    volumes: Vec<RvtVolumeDesc>,
    static_stamps: Vec<GpuRvtStamp>,
    dynamic_stamps: VecDeque<GpuRvtStamp>,
    pending_dirty: Vec<(RvtVolumeId, RvtDirtyRect)>,
    pending_full_invalidations: Vec<RvtVolumeId>,
    pending_preloads: Vec<RvtPreloadRequest>,
    last_camera_preload_xz: Option<[f64; 2]>,
}

impl RvtWorld {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a new RVT volume (up to `RVT_MAX_VOLUMES = 4`) and return its handle.
    pub fn register_volume(&mut self, desc: RvtVolumeDesc) -> RvtVolumeId {
        assert!(
            self.volumes.len() < MAX_VOLUMES as usize,
            "exceeded RVT_MAX_VOLUMES ({MAX_VOLUMES})"
        );
        let id = RvtVolumeId(self.volumes.len() as u16);
        self.volumes.push(desc);
        self.pending_full_invalidations.push(id);
        id
    }

    pub fn volume_count(&self) -> usize {
        self.volumes.len()
    }

    /// Add a persistent world-space decal/stamp (dirt path, plaza border, moss patch) and dirty its footprint.
    pub fn add_static_stamp(&mut self, vol: RvtVolumeId, stamp: GpuRvtStamp) {
        if self.static_stamps.len() < (MAX_STAMPS as usize / 2) {
            self.pending_dirty.push((vol, stamp.world_dirty_rect()));
            self.static_stamps.push(stamp);
        }
    }

    /// Add a dynamic interactive stamp (snow footprint, hoof print, crater) in a bounded ring buffer
    /// and automatically mark overlapping RVT tiles dirty for zero-flicker in-place rebaking.
    pub fn add_dynamic_stamp(&mut self, vol: RvtVolumeId, stamp: GpuRvtStamp) {
        let cap = (MAX_STAMPS as usize).saturating_sub(self.static_stamps.len()).max(1);
        while self.dynamic_stamps.len() >= cap {
            if let Some(evicted) = self.dynamic_stamps.pop_front() {
                self.pending_dirty.push((vol, evicted.world_dirty_rect()));
            }
        }
        self.pending_dirty.push((vol, stamp.world_dirty_rect()));
        self.dynamic_stamps.push_back(stamp);
    }

    /// Clear all static stamps targeting `vol` (e.g. winter snow blanketing summer dirt decals)
    /// and dirty their world footprints.
    pub fn clear_static_stamps(&mut self, vol: RvtVolumeId) {
        let bit = 1u32 << (vol.0 & 3);
        let mut removed = Vec::new();
        self.static_stamps.retain(|st| {
            let mask = (st.meta[1] + 0.5) as u32;
            if (mask & bit) != 0 {
                removed.push(st.world_dirty_rect());
                false
            } else {
                true
            }
        });
        for rect in removed {
            self.pending_dirty.push((vol, rect));
        }
    }

    /// Clear all dynamic stamps (e.g. on season reset) and dirty their footprints so snow resets cleanly.
    pub fn clear_dynamic_stamps(&mut self, vol: RvtVolumeId) {
        if self.dynamic_stamps.is_empty() {
            return;
        }
        for s in self.dynamic_stamps.drain(..) {
            self.pending_dirty.push((vol, s.world_dirty_rect()));
        }
    }

    /// Mark all resident tiles in `vol` dirty (e.g. seasonal palette or global top-coat snow shift).
    pub fn invalidate_all(&mut self, vol: RvtVolumeId) {
        if !self.pending_full_invalidations.contains(&vol) {
            self.pending_full_invalidations.push(vol);
        }
    }

    /// Proactively preload fine RVT tiles around `center_xz` within `radius_m` (UE6 `RequestPreload`).
    pub fn request_preload(
        &mut self,
        vol: RvtVolumeId,
        center_xz: [f64; 2],
        radius_m: f64,
        min_mip: u8,
    ) {
        self.pending_preloads.push(RvtPreloadRequest {
            volume: vol,
            center_xz,
            radius_m: radius_m.max(1.0),
            min_mip,
        });
    }

    /// Drain per-frame RVT commands and snapshot active stamps for the Render Thread.
    pub fn drain_frame_packet(&mut self, camera_world_pos: DVec3) -> RvtFramePacket {
        let cam_xz = [camera_world_pos.x, camera_world_pos.z];
        let mut preloads = std::mem::take(&mut self.pending_preloads);
        // Proactively warm up fine/mid tiles around the camera on initial spawn or significant movement.
        let need_cam_preload = self.last_camera_preload_xz.is_none_or(|prev| {
            let dx = cam_xz[0] - prev[0];
            let dz = cam_xz[1] - prev[1];
            dx * dx + dz * dz > 16.0
        });
        if need_cam_preload {
            self.last_camera_preload_xz = Some(cam_xz);
            for (idx, desc) in self.volumes.iter().enumerate() {
                let vol = RvtVolumeId(idx as u16);
                let span = f64::from(desc.config.world_size_m);
                preloads.push(RvtPreloadRequest {
                    volume: vol,
                    center_xz: cam_xz,
                    radius_m: (span * 0.14).clamp(14.0, 48.0),
                    min_mip: 0,
                });
                preloads.push(RvtPreloadRequest {
                    volume: vol,
                    center_xz: cam_xz,
                    radius_m: (span * 0.45).clamp(48.0, 180.0),
                    min_mip: 2.min(desc.config.mip_count().saturating_sub(1)),
                });
            }
        }

        let mut stamps = Vec::with_capacity(
            (self.static_stamps.len() + self.dynamic_stamps.len()).min(MAX_STAMPS as usize),
        );
        stamps.extend_from_slice(&self.static_stamps);
        let rem = (MAX_STAMPS as usize).saturating_sub(stamps.len());
        stamps.extend(self.dynamic_stamps.iter().copied().take(rem));

        RvtFramePacket {
            volumes: self.volumes.clone(),
            dirty_rects: std::mem::take(&mut self.pending_dirty),
            full_invalidations: std::mem::take(&mut self.pending_full_invalidations),
            preloads,
            stamps,
            camera_world_xz: cam_xz,
        }
    }
}

/// Unique address of one logical Runtime Virtual Texture page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RvtPageKey {
    pub rvt_id: u16,
    pub mip: u8,
    pub tx: u16,
    pub ty: u16,
}

impl RvtPageKey {
    #[inline]
    pub const fn new(rvt_id: u16, mip: u8, tx: u16, ty: u16) -> Self {
        Self {
            rvt_id,
            mip,
            tx,
            ty,
        }
    }

    #[inline]
    pub fn parent(self, max_mip: u8) -> Option<Self> {
        if self.mip >= max_mip {
            return None;
        }
        Some(Self {
            rvt_id: self.rvt_id,
            mip: self.mip + 1,
            tx: self.tx >> 1,
            ty: self.ty >> 1,
        })
    }

    /// World-space XZ bounding box `(min_xz, max_xz)` covered by the inner `128×128` texels of this page.
    pub fn world_bounds(self, cfg: &RvtConfig) -> ([f64; 2], [f64; 2]) {
        let n = cfg.tiles_at_mip(self.mip) as f64;
        let tile_m = f64::from(cfg.world_size_m) / n;
        let min_x = cfg.world_origin_xz[0] + f64::from(self.tx) * tile_m;
        let min_z = cfg.world_origin_xz[1] + f64::from(self.ty) * tile_m;
        ([min_x, min_z], [min_x + tile_m, min_z + tile_m])
    }

    /// World-space XZ bounding box expanded by the `4 px` physical border (`136×136` total texels).
    pub fn bordered_world_bounds(self, cfg: &RvtConfig) -> ([f64; 2], [f64; 2]) {
        let (min_xz, max_xz) = self.world_bounds(cfg);
        let tile_m = max_xz[0] - min_xz[0];
        let border_m = tile_m * (f64::from(SVT_TILE_BORDER) / f64::from(SVT_TILE_INNER));
        (
            [min_xz[0] - border_m, min_xz[1] - border_m],
            [max_xz[0] + border_m, max_xz[1] + border_m],
        )
    }
}

/// Axis-aligned world-space XZ invalidation box (terrain sculpt, road edit, footprints, decals).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RvtDirtyRect {
    pub min_world_xz: [f64; 2],
    pub max_world_xz: [f64; 2],
}

impl RvtDirtyRect {
    pub fn from_center_radius(center_xz: [f64; 2], radius_m: f64) -> Self {
        let r = radius_m.abs();
        Self {
            min_world_xz: [center_xz[0] - r, center_xz[1] - r],
            max_world_xz: [center_xz[0] + r, center_xz[1] + r],
        }
    }
}

/// Scheduled GPU bake task emitted by `RuntimeVirtualTexture::begin_frame_bakes`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RvtBakeJob {
    pub key: RvtPageKey,
    pub physical_slot: u32,
    pub phys_tx: u16,
    pub phys_ty: u16,
    pub world_min_xz: [f64; 2],
    pub world_max_xz: [f64; 2],
    pub bordered_min_xz: [f64; 2],
    pub bordered_max_xz: [f64; 2],
    pub priority: u32,
    pub dirty_rebake: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RvtStats {
    pub physical_capacity: u32,
    pub pages_resident: u32,
    pub pages_dirty_pending: u32,
    pub pages_baked_this_frame: u32,
    pub pages_evicted_this_frame: u32,
    pub dirty_invalidations_total: u64,
}

#[derive(Clone, Copy, Debug)]
struct ResidentRvtTile {
    physical_slot: u32,
    dirty: bool,
    /// Frame when this tile transitioned clean -> dirty (preserved across repeated invalidations
    /// for starvation-free round-robin aging during continuous weather/season transitions).
    dirty_frame: Option<u64>,
    last_frame: Option<u64>,
}

/// Runtime Virtual Texture page table, physical tile allocator, dirty-rect invalidator, and baker queue.
pub struct RuntimeVirtualTexture {
    pub rvt_id: u16,
    pub config: RvtConfig,
    mip_count: u8,
    mip_offsets: Vec<usize>,
    /// Linear page table matching `pack_svt_page_entry(phys_tx, phys_ty, resident_mip)` with ancestor fallbacks.
    page_table: Vec<u32>,
    page_table_dirty: bool,
    free_slots: Vec<u32>,
    resident: HashMap<RvtPageKey, ResidentRvtTile>,
    pinned_root: RvtPageKey,
    lru: PageLru,
    pending_requests: HashMap<RvtPageKey, (u32, bool)>,
    dirty_pages: HashSet<RvtPageKey>,
    stats: RvtStats,
}

impl RuntimeVirtualTexture {
    pub fn new(rvt_id: u16, config: RvtConfig) -> Self {
        let mip_count = config.mip_count();
        let mut mip_offsets = Vec::with_capacity(mip_count as usize);
        let mut total_entries = 0usize;
        for m in 0..mip_count {
            mip_offsets.push(total_entries);
            let dim = config.tiles_at_mip(m) as usize;
            total_entries += dim * dim;
        }
        let capacity = config.physical_capacity();
        let mut free_slots: Vec<u32> = (0..capacity).rev().collect();
        let pinned_root = RvtPageKey::new(rvt_id, mip_count - 1, 0, 0);
        let root_slot = free_slots.pop().expect("RVT capacity >= 1");

        let mut rvt = Self {
            rvt_id,
            config,
            mip_count,
            mip_offsets,
            page_table: vec![0u32; total_entries],
            page_table_dirty: true,
            free_slots,
            resident: HashMap::new(),
            pinned_root,
            lru: PageLru::default(),
            pending_requests: HashMap::new(),
            dirty_pages: HashSet::new(),
            stats: RvtStats {
                physical_capacity: capacity,
                ..Default::default()
            },
        };
        // Pin root tile in physical slot 0 and queue initial root bake.
        rvt.resident.insert(
            pinned_root,
            ResidentRvtTile {
                physical_slot: root_slot,
                dirty: true,
                dirty_frame: Some(0),
                last_frame: None,
            },
        );
        rvt.dirty_pages.insert(pinned_root);
        rvt.pending_requests.insert(pinned_root, (u32::MAX, true));
        rvt.rebuild_page_table();
        rvt.stats.pages_resident = 1;
        rvt.stats.pages_dirty_pending = 1;
        rvt
    }

    #[inline]
    fn pack_key_u32(&self, key: RvtPageKey) -> u32 {
        let offset = self.page_index(key.mip, key.tx, key.ty).unwrap_or(0) as u32;
        offset + 1
    }

    #[inline]
    fn unpack_key_u32(&self, raw: u32) -> Option<RvtPageKey> {
        let idx = raw.checked_sub(1)? as usize;
        for m in (0..self.mip_count).rev() {
            let base = self.mip_offsets[m as usize];
            if idx >= base {
                let rel = idx - base;
                let dim = self.config.tiles_at_mip(m) as usize;
                let ty = (rel / dim) as u16;
                let tx = (rel % dim) as u16;
                return Some(RvtPageKey::new(self.rvt_id, m, tx, ty));
            }
        }
        None
    }

    #[inline]
    pub fn page_index(&self, mip: u8, tx: u16, ty: u16) -> Option<usize> {
        if mip >= self.mip_count {
            return None;
        }
        let dim = self.config.tiles_at_mip(mip) as usize;
        let x = tx as usize;
        let y = ty as usize;
        if x >= dim || y >= dim {
            return None;
        }
        Some(self.mip_offsets[mip as usize] + y * dim + x)
    }

    #[inline]
    pub fn resolve_page_entry(&self, mip: u8, tx: u16, ty: u16) -> u32 {
        self.page_index(mip, tx, ty)
            .map_or(0, |i| self.page_table[i])
    }

    #[inline]
    pub fn page_table_slice(&self) -> &[u32] {
        &self.page_table
    }

    #[inline]
    pub fn take_page_table_dirty(&mut self) -> bool {
        std::mem::take(&mut self.page_table_dirty)
    }

    #[inline]
    pub fn stats(&self) -> RvtStats {
        self.stats
    }

    /// Record a GPU feedback demand for `key` (or mark LRU touch if already resident & clean).
    pub fn request_page(&mut self, key: RvtPageKey, weight: u32, frame: u64) {
        if key.rvt_id != self.rvt_id || self.page_index(key.mip, key.tx, key.ty).is_none() {
            return;
        }
        if let Some(tile) = self.resident.get_mut(&key) {
            let dirty = tile.dirty;
            if key != self.pinned_root {
                let prev = tile.last_frame;
                tile.last_frame = Some(frame);
                let raw = self.pack_key_u32(key);
                self.lru.touch(raw, u32::from(key.mip), prev, frame);
            }
            if !dirty {
                return;
            }
        }
        let is_dirty = self.dirty_pages.contains(&key);
        self.pending_requests
            .entry(key)
            .and_modify(|(w, d)| {
                *w = (*w).saturating_add(weight.max(1));
                *d |= is_dirty;
            })
            .or_insert((weight.max(1), is_dirty));
    }

    /// Proactively request all pages overlapping a world XZ circle at `min_mip..mip_count`
    /// (mirrors UE6 `FRuntimeVirtualTextureSceneProxy::RequestPreload`).
    pub fn request_preload(&mut self, center_xz: [f64; 2], radius_m: f64, min_mip: u8, frame: u64) {
        let origin = self.config.world_origin_xz;
        let span = f64::from(self.config.world_size_m).max(1e-3);
        let u0 = ((center_xz[0] - radius_m - origin[0]) / span).clamp(0.0, 0.999999);
        let u1 = ((center_xz[0] + radius_m - origin[0]) / span).clamp(0.0, 0.999999);
        let v0 = ((center_xz[1] - radius_m - origin[1]) / span).clamp(0.0, 0.999999);
        let v1 = ((center_xz[1] + radius_m - origin[1]) / span).clamp(0.0, 0.999999);
        for mip in min_mip..self.mip_count {
            let dim = self.config.tiles_at_mip(mip);
            let tx0 = ((u0 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let tx1 = ((u1 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let ty0 = ((v0 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let ty1 = ((v1 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let weight = 64u32.saturating_add(u32::from(mip) * 16);
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    self.request_page(RvtPageKey::new(self.rvt_id, mip, tx, ty), weight, frame);
                }
            }
        }
    }

    /// Mark every resident page dirty for zero-flicker in-place re-baking (`DirtyPagesKeptMapped`).
    /// Preserves existing `dirty_frame` timestamps so continuous per-frame weather/season shifts
    /// rotate across all resident tiles without starving fine foreground mips.
    pub fn invalidate_all(&mut self, frame: u64) -> usize {
        let mut count = 0usize;
        let keys: Vec<RvtPageKey> = self.resident.keys().copied().collect();
        for key in keys {
            if let Some(tile) = self.resident.get_mut(&key) {
                if !tile.dirty {
                    tile.dirty = true;
                    tile.dirty_frame = Some(frame);
                }
                self.dirty_pages.insert(key);
                let prio = if key == self.pinned_root {
                    u32::MAX
                } else {
                    u32::MAX / 4 + u32::from(key.mip) * 64
                };
                self.pending_requests.entry(key).or_insert((prio, true));
                count += 1;
            }
        }
        self.stats.dirty_invalidations_total += count as u64;
        self.stats.pages_dirty_pending = self.dirty_pages.len() as u32;
        count
    }

    /// Invalidate all resident pages across all mip levels overlapping `rect` (e.g. terrain/decal/footprint edit).
    /// Recently used pages stay mapped (`RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES`) and re-bake in place;
    /// stale unviewed pages are evicted cleanly to free physical cache slots (UE6 `FlushCache` rule).
    pub fn invalidate_world_rect(&mut self, rect: RvtDirtyRect, frame: u64) -> usize {
        let min_x = rect.min_world_xz[0].min(rect.max_world_xz[0]);
        let max_x = rect.min_world_xz[0].max(rect.max_world_xz[0]);
        let min_z = rect.min_world_xz[1].min(rect.max_world_xz[1]);
        let max_z = rect.min_world_xz[1].max(rect.max_world_xz[1]);
        let origin = self.config.world_origin_xz;
        let span = f64::from(self.config.world_size_m).max(1e-3);

        let u0 = ((min_x - origin[0]) / span).clamp(0.0, 0.999999);
        let u1 = ((max_x - origin[0]) / span).clamp(0.0, 0.999999);
        let v0 = ((min_z - origin[1]) / span).clamp(0.0, 0.999999);
        let v1 = ((max_z - origin[1]) / span).clamp(0.0, 0.999999);
        if max_x < origin[0]
            || min_x > origin[0] + span
            || max_z < origin[1]
            || min_z > origin[1] + span
        {
            return 0;
        }

        let mut invalidated = 0usize;
        let mut evicted_any = false;
        for mip in 0..self.mip_count {
            let dim = self.config.tiles_at_mip(mip);
            let tx0 = ((u0 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let tx1 = ((u1 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let ty0 = ((v0 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            let ty1 = ((v1 * f64::from(dim)).floor() as i64).clamp(0, i64::from(dim - 1)) as u16;
            for ty in ty0..=ty1 {
                for tx in tx0..=tx1 {
                    let key = RvtPageKey::new(self.rvt_id, mip, tx, ty);
                    let keep_mapped = self.resident.get(&key).map(|tile| {
                        key == self.pinned_root
                            || tile.last_frame.is_none_or(|lf| {
                                frame.saturating_sub(lf) <= RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES
                            })
                    });
                    match keep_mapped {
                        Some(true) => {
                            if let Some(tile) = self.resident.get_mut(&key) {
                                if !tile.dirty {
                                    tile.dirty = true;
                                    tile.dirty_frame = Some(frame);
                                }
                                self.dirty_pages.insert(key);
                                self.pending_requests.insert(key, (u32::MAX / 2, true));
                                invalidated += 1;
                            }
                        }
                        Some(false) => {
                            if let Some(evicted) = self.resident.remove(&key) {
                                if let Some(lf) = evicted.last_frame {
                                    let raw = self.pack_key_u32(key);
                                    self.lru.remove(raw, u32::from(key.mip), lf);
                                }
                                self.dirty_pages.remove(&key);
                                self.pending_requests.remove(&key);
                                self.free_slots.push(evicted.physical_slot);
                                evicted_any = true;
                                invalidated += 1;
                            }
                        }
                        None => {}
                    }
                }
            }
        }
        if evicted_any {
            self.rebuild_page_table();
            self.stats.pages_resident = self.resident.len() as u32;
        }
        self.stats.dirty_invalidations_total += invalidated as u64;
        self.stats.pages_dirty_pending = self.dirty_pages.len() as u32;
        invalidated
    }

    /// Select up to `config.max_bakes_per_frame` highest-priority pages (dirty rebakes & coarser
    /// mips prioritized first), allocate/evict physical slots via LRU, and return bake jobs.
    pub fn begin_frame_bakes(&mut self, frame: u64, completed_timeline: u64) -> Vec<RvtBakeJob> {
        self.stats.pages_baked_this_frame = 0;
        self.stats.pages_evicted_this_frame = 0;
        if self.pending_requests.is_empty() {
            return Vec::new();
        }
        let mut ranked: Vec<(RvtPageKey, u32, bool, u64)> = self
            .pending_requests
            .iter()
            .map(|(&k, &(w, dirty))| {
                let df = self
                    .resident
                    .get(&k)
                    .and_then(|t| t.dirty_frame)
                    .unwrap_or(u64::MAX);
                (k, w, dirty, df)
            })
            .collect();
        // Priority: dirty rebakes first, oldest dirty frame first (starvation-free aging!),
        // then coarser mip first (faster ancestor fill), then demand weight.
        ranked.sort_unstable_by(|a, b| {
            b.2.cmp(&a.2)
                .then(a.3.cmp(&b.3))
                .then(b.0.mip.cmp(&a.0.mip))
                .then(b.1.cmp(&a.1))
                .then(a.0.cmp(&b.0))
        });

        let base_budget = self.config.max_bakes_per_frame.max(1);
        let budget = if self.dirty_pages.len() > base_budget {
            (base_budget * 2).min(32)
        } else {
            base_budget
        };
        let mut jobs = Vec::with_capacity(budget.min(ranked.len()));
        let tpr = self.config.physical_tiles_per_row.max(1);

        for (key, weight, dirty_rebake, _) in ranked.into_iter().take(budget) {
            let slot = if let Some(existing) = self.resident.get(&key) {
                existing.physical_slot
            } else if let Some(free) = self.free_slots.pop() {
                free
            } else if let Some(evict_raw) = self.lru.take_oldest(completed_timeline, |_| true) {
                let Some(evict_key) = self.unpack_key_u32(evict_raw) else {
                    continue;
                };
                if let Some(evicted) = self.resident.remove(&evict_key) {
                    self.dirty_pages.remove(&evict_key);
                    self.stats.pages_evicted_this_frame += 1;
                    evicted.physical_slot
                } else {
                    continue;
                }
            } else {
                continue;
            };

            self.pending_requests.remove(&key);
            let prev_frame = self.resident.get(&key).and_then(|t| t.last_frame);
            self.resident.insert(
                key,
                ResidentRvtTile {
                    physical_slot: slot,
                    dirty: false,
                    dirty_frame: None,
                    last_frame: (key != self.pinned_root).then_some(frame),
                },
            );
            self.dirty_pages.remove(&key);
            if key != self.pinned_root {
                let raw = self.pack_key_u32(key);
                self.lru.touch(raw, u32::from(key.mip), prev_frame, frame);
            }

            let phys_tx = (slot % tpr) as u16;
            let phys_ty = (slot / tpr) as u16;
            let (world_min_xz, world_max_xz) = key.world_bounds(&self.config);
            let (bordered_min_xz, bordered_max_xz) = key.bordered_world_bounds(&self.config);
            jobs.push(RvtBakeJob {
                key,
                physical_slot: slot,
                phys_tx,
                phys_ty,
                world_min_xz,
                world_max_xz,
                bordered_min_xz,
                bordered_max_xz,
                priority: weight,
                dirty_rebake,
            });
        }

        if !jobs.is_empty() {
            self.rebuild_page_table();
        }
        self.stats.pages_baked_this_frame = jobs.len() as u32;
        self.stats.pages_resident = self.resident.len() as u32;
        self.stats.pages_dirty_pending = self.dirty_pages.len() as u32;
        jobs
    }

    /// Rebuild the dense mip-chain page table with exact ancestor fallback propagation
    /// so every unbaked high-res page resolves seamlessly to its finest resident ancestor.
    fn rebuild_page_table(&mut self) {
        let tpr = self.config.physical_tiles_per_row.max(1);
        for mip in (0..self.mip_count).rev() {
            let dim = self.config.tiles_at_mip(mip);
            let base = self.mip_offsets[mip as usize];
            let parent_base = if mip + 1 < self.mip_count {
                Some((
                    self.mip_offsets[(mip + 1) as usize],
                    self.config.tiles_at_mip(mip + 1) as usize,
                ))
            } else {
                None
            };
            for ty in 0..dim {
                for tx in 0..dim {
                    let key = RvtPageKey::new(self.rvt_id, mip, tx as u16, ty as u16);
                    let entry = if let Some(tile) = self.resident.get(&key) {
                        let ptx = tile.physical_slot % tpr;
                        let pty = tile.physical_slot / tpr;
                        pack_svt_page_entry(ptx, pty, u32::from(mip))
                    } else if let Some((pbase, pdim)) = parent_base {
                        self.page_table[pbase + ((ty as usize) >> 1) * pdim + ((tx as usize) >> 1)]
                    } else {
                        0
                    };
                    self.page_table[base + (ty as usize) * (dim as usize) + (tx as usize)] = entry;
                }
            }
        }
        self.page_table_dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rvt_ancestor_fallback_dirty_invalidation_and_lru_eviction() {
        let cfg = RvtConfig {
            world_origin_xz: [0.0, 0.0],
            world_size_m: 1024.0,
            virtual_resolution: 512,   // 4x4 mip0 tiles -> 3 mips (4, 2, 1)
            physical_tiles_per_row: 2, // 4 physical slots total (1 pinned root + 3 LRU)
            max_bakes_per_frame: 4,
        };
        assert_eq!(cfg.mip0_tiles(), 4);
        assert_eq!(cfg.mip_count(), 3);

        let mut rvt = RuntimeVirtualTexture::new(0, cfg);
        // Frame 1: bake pinned root (mip 2).
        let root_jobs = rvt.begin_frame_bakes(1, 0);
        assert_eq!(root_jobs.len(), 1);
        assert_eq!(root_jobs[0].key.mip, 2);

        // Unbaked mip 0 tile resolves smoothly to resident root ancestor (mip 2).
        let fallback_entry = rvt.resolve_page_entry(0, 1, 1);
        assert_ne!(fallback_entry & (1 << 20), 0);
        assert_eq!((fallback_entry >> 16) & 0xF, 2);

        // Request 3 fine tiles at mip 0 and bake them.
        for tx in 0..3 {
            rvt.request_page(RvtPageKey::new(0, 0, tx, 0), 10, 2);
        }
        let jobs = rvt.begin_frame_bakes(2, 1);
        assert_eq!(jobs.len(), 3);
        assert_eq!(rvt.stats().pages_resident, 4);
        let fine_entry = rvt.resolve_page_entry(0, 0, 0);
        assert_eq!((fine_entry >> 16) & 0xF, 0);

        // Invalidate world region covering tile (0, 0) at mip 0 (0..256m) within 8-frame window -> kept mapped & rebaked!
        let invalidated = rvt.invalidate_world_rect(
            RvtDirtyRect {
                min_world_xz: [10.0, 10.0],
                max_world_xz: [60.0, 60.0],
            },
            3,
        );
        assert!(invalidated >= 2);
        assert_eq!(rvt.stats().pages_resident, 4);
        let rebakes = rvt.begin_frame_bakes(3, 2);
        assert!(rebakes.iter().all(|j| j.dirty_rebake));
        assert_eq!(rebakes[0].key.mip, 2); // Coarser dirty mip baked first!

        // Requesting a 5th tile triggers LRU eviction once timeline passes frame 2.
        rvt.request_page(RvtPageKey::new(0, 0, 3, 3), 50, 20);
        let evict_jobs = rvt.begin_frame_bakes(20, 20);
        assert_eq!(evict_jobs.len(), 1);
        assert_eq!(rvt.stats().pages_evicted_this_frame, 1);
    }

    #[test]
    fn rvt_world_stamps_generate_dirty_rects_and_bounded_frame_packets() {
        let mut world = RvtWorld::new();
        let vol = world.register_volume(RvtVolumeDesc {
            name: "MeadowRvt".into(),
            material_type: RvtMaterialType::SurfaceAndHeight,
            config: RvtConfig {
                world_origin_xz: [-128.0, -128.0],
                world_size_m: 256.0,
                virtual_resolution: 8192,
                physical_tiles_per_row: 16,
                max_bakes_per_frame: 8,
            },
            height_bounds_y: [-20.0, 60.0],
            surface_blend_height_m: 0.38,
        });
        world.add_static_stamp(
            vol,
            GpuRvtStamp::color_decal(
                vol,
                [0.0, 0.0],
                [1.0, 0.0],
                4.0,
                2.0,
                0.7,
                0.5,
                [0.35, 0.25, 0.14],
                0.9,
            ),
        );
        world.add_dynamic_stamp(
            vol,
            GpuRvtStamp::snow_footprint(vol, [1.5, 2.0], [0.0, 1.0], 0.38, 0.25, 0.30, 0.12, 0.62),
        );
        let pkt = world.drain_frame_packet(DVec3::new(0.0, 2.0, 8.0));
        assert_eq!(pkt.volumes.len(), 1);
        assert_eq!(pkt.stamps.len(), 2);
        assert_eq!(pkt.dirty_rects.len(), 2);
        assert!(!pkt.preloads.is_empty());
        assert_eq!(pkt.full_invalidations, vec![vol]);

        // Clearing dynamic stamps keeps static stamps intact and emits dirty rect for cleared footprint.
        world.clear_dynamic_stamps(vol);
        let pkt2 = world.drain_frame_packet(DVec3::new(0.0, 2.0, 8.0));
        assert_eq!(pkt2.stamps.len(), 1);
        assert_eq!(pkt2.dirty_rects.len(), 1);
    }

    #[test]
    fn rvt_repeated_invalidate_all_rotates_all_tiles_without_starvation() {
        let cfg = RvtConfig {
            world_origin_xz: [0.0, 0.0],
            world_size_m: 512.0,
            virtual_resolution: 512,
            physical_tiles_per_row: 3, // 9 slots
            max_bakes_per_frame: 2,
        };
        let mut rvt = RuntimeVirtualTexture::new(0, cfg);
        rvt.begin_frame_bakes(1, 0);
        for tx in 0..4 {
            rvt.request_page(RvtPageKey::new(0, 0, tx, 0), 10, 2);
        }
        rvt.begin_frame_bakes(2, 1);
        rvt.begin_frame_bakes(3, 2);
        assert_eq!(rvt.stats().pages_resident, 5);

        // Even when `invalidate_all` fires on every frame, oldest dirty_frame ages to front so
        // every resident tile gets rebaked within 2 frames (zero mip-0 starvation!).
        let mut seen = HashSet::new();
        for f in 4..=6 {
            rvt.invalidate_all(f);
            for job in rvt.begin_frame_bakes(f, f - 1) {
                seen.insert(job.key);
            }
        }
        assert_eq!(seen.len(), 5, "all 5 resident tiles must rebake without starving fine mips");
    }

    #[test]
    fn invalidate_world_rect_evicts_stale_tile_from_lru_cleanly() {
        let cfg = RvtConfig {
            world_origin_xz: [0.0, 0.0],
            world_size_m: 512.0,
            virtual_resolution: 512,
            physical_tiles_per_row: 2, // 4 slots total: 1 pinned root + 3 non-root
            max_bakes_per_frame: 4,
        };
        let mut rvt = RuntimeVirtualTexture::new(0, cfg);
        rvt.begin_frame_bakes(1, 0);
        // Install 3 fine tiles at frame 2 so pool is full.
        for tx in 0..3 {
            rvt.request_page(RvtPageKey::new(0, 0, tx, 0), 10, 2);
        }
        rvt.begin_frame_bakes(2, 1);
        assert_eq!(rvt.stats().pages_resident, 4);

        // Advance well past RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES and invalidate tile (0,0,0) -> evicted!
        let later = 2 + RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES + 10;
        let count = rvt.invalidate_world_rect(
            RvtDirtyRect {
                min_world_xz: [1.0, 1.0],
                max_world_xz: [10.0, 10.0],
            },
            later,
        );
        assert!(count >= 1);
        assert_eq!(rvt.stats().pages_resident, 3);

        // Re-request a different tile at mip 0 -> must cleanly reuse the freed slot (plus rebake
        // the pinned root marked dirty by the rect) without leaving stale keys inside the LRU!
        rvt.request_page(RvtPageKey::new(0, 0, 3, 0), 10, later + 1);
        let jobs = rvt.begin_frame_bakes(later + 1, later);
        assert!(
            jobs.iter().any(|j| j.key == RvtPageKey::new(0, 0, 3, 0)),
            "requested mip-0 tile must bake into freed slot"
        );
        assert_eq!(rvt.stats().pages_resident, 4);
        assert_eq!(rvt.lru.len(), 3, "LRU must match exact live non-root page count");
    }
}
