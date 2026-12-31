//! RVT ABI structs, volume/config descriptors, page keys, dirty rectangles, and frame packets.

use crate::layout::rvt::{MAX_BAKES_PER_FRAME, MAX_VOLUMES};
use bytemuck::{Pod, Zeroable};
use engine_assets::{SVT_TILE_BORDER, SVT_TILE_INNER};

/// Mirrors UE6 `r.VT.RVT.DirtyPagesKeptMappedFrames = 8`: dirty resident tiles stay mapped
/// in the GPU page table while re-baking in-place so footsteps and season shifts never flicker.
pub const RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES: u64 = 8;

/// Per-volume dispatch ceiling, including the burst used to catch up on dirty pages.
/// The renderer reserves this many finalize records for every possible volume.
pub const RVT_MAX_BAKES_PER_VOLUME: usize = 32;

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
        matches!(
            self,
            Self::BaseColorNormalRoughness | Self::SurfaceAndHeight
        )
    }

    #[inline]
    pub const fn has_height(self) -> bool {
        matches!(self, Self::WorldHeightDisplacement | Self::SurfaceAndHeight)
    }
}

/// Dynamic GPU brush / decal overlay kind evaluated inside `cs_rvt_finalize` (`shaders/material/rvt_bake.slang`).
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

/// 64-byte GPU dynamic stamp / decal record matching `GpuRvtStamp` in `shaders/core/common.slang`.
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

#[inline]
fn normalize_dir_xz(dir_xz: [f32; 2]) -> [f32; 2] {
    let len = (dir_xz[0] * dir_xz[0] + dir_xz[1] * dir_xz[1])
        .sqrt()
        .max(1e-4);
    [dir_xz[0] / len, dir_xz[1] / len]
}

#[inline]
fn volume_mask(vol: RvtVolumeId) -> f32 {
    (1u32 << (vol.0 & 3)) as f32
}

/// Descriptor for [`GpuRvtStamp::snow_footprint`].
#[derive(Clone, Copy, Debug)]
pub struct SnowFootprintDesc {
    pub vol: RvtVolumeId,
    pub center_xz: [f32; 2],
    pub dir_xz: [f32; 2],
    pub half_length_m: f32,
    pub half_width_m: f32,
    pub pit_depth_m: f32,
    pub rim_height_m: f32,
    pub cavity_ao: f32,
}

/// Descriptor for [`GpuRvtStamp::color_decal`].
#[derive(Clone, Copy, Debug)]
pub struct ColorDecalDesc {
    pub vol: RvtVolumeId,
    pub center_xz: [f32; 2],
    pub dir_xz: [f32; 2],
    pub half_length_m: f32,
    pub half_width_m: f32,
    pub blend: f32,
    pub softness: f32,
    pub color_rgb: [f32; 3],
    pub roughness: f32,
}

impl GpuRvtStamp {
    /// Directional winter snow boot impression: deep elliptical pit + displaced outer snow rim + cavity AO.
    pub fn snow_footprint(desc: SnowFootprintDesc) -> Self {
        let dir = normalize_dir_xz(desc.dir_xz);
        Self {
            center_extents: [
                desc.center_xz[0],
                desc.center_xz[1],
                desc.half_length_m.max(0.05),
                desc.half_width_m.max(0.05),
            ],
            dir_strength: [
                dir[0],
                dir[1],
                -desc.pit_depth_m.abs(),
                desc.rim_height_m.abs(),
            ],
            color_rough: [0.64, 0.78, 1.14, 0.44],
            meta: [
                RvtStampKind::SnowFootprint as u32 as f32,
                volume_mask(desc.vol),
                desc.cavity_ao.clamp(0.0, 0.95),
                0.0,
            ],
        }
    }

    /// Zero-overdraw world-space color/roughness decal baked directly into RVT Surface tiles.
    pub fn color_decal(desc: ColorDecalDesc) -> Self {
        let dir = normalize_dir_xz(desc.dir_xz);
        Self {
            center_extents: [
                desc.center_xz[0],
                desc.center_xz[1],
                desc.half_length_m.max(0.05),
                desc.half_width_m.max(0.05),
            ],
            dir_strength: [
                dir[0],
                dir[1],
                desc.blend.clamp(0.0, 1.0),
                desc.softness.clamp(0.05, 1.0),
            ],
            color_rough: [
                desc.color_rgb[0],
                desc.color_rgb[1],
                desc.color_rgb[2],
                desc.roughness,
            ],
            meta: [
                RvtStampKind::ColorDecal as u32 as f32,
                volume_mask(desc.vol),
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
        let dir = normalize_dir_xz(dir_xz);
        let r = radius_m.max(0.15);
        Self {
            center_extents: [center_xz[0], center_xz[1], r, r * 0.85],
            dir_strength: [dir[0], dir[1], 0.0, 0.0],
            color_rough: [1.0, 1.0, 1.0, -1.0],
            meta: [
                RvtStampKind::HeightSculpt as u32 as f32,
                volume_mask(vol),
                strength.clamp(0.0, 0.92),
                0.0,
            ],
        }
    }

    /// Conservative world-space XZ dirty rectangle covering this stamp including outer rim/berm.
    pub fn world_dirty_rect(&self) -> RvtDirtyRect {
        let r = self.center_extents[2].max(self.center_extents[3]) * 2.1 + 0.25;
        RvtDirtyRect::from_center_radius(
            [
                f64::from(self.center_extents[0]),
                f64::from(self.center_extents[1]),
            ],
            f64::from(r),
        )
    }
}

/// 96-byte GPU descriptor for one active RVT volume (matches `GpuRvtVolume` in `shaders/core/common.slang`).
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
    /// Base bake budget. Dirty backlogs may double it up to `RVT_MAX_BAKES_PER_VOLUME`.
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
    /// Each physical coordinate in the page table occupies eight bits.
    pub const MAX_PHYSICAL_TILES_PER_ROW: u32 = u8::MAX as u32 + 1;

    #[inline]
    pub fn mip0_tiles(&self) -> u32 {
        (self.virtual_resolution / SVT_TILE_INNER)
            .clamp(1, 128)
            .next_power_of_two()
    }

    #[inline]
    pub fn mip_count(&self) -> u8 {
        (self.mip0_tiles().ilog2() + 1) as u8
    }

    #[inline]
    pub fn tiles_at_mip(&self, mip: u8) -> u32 {
        self.mip0_tiles()
            .checked_shr(u32::from(mip))
            .unwrap_or(0)
            .max(1)
    }

    #[inline]
    pub(super) fn physical_side(&self) -> u32 {
        self.physical_tiles_per_row
            .clamp(1, Self::MAX_PHYSICAL_TILES_PER_ROW)
    }

    #[inline]
    pub fn physical_capacity(&self) -> u32 {
        let side = self.physical_side();
        side * side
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
}

impl RvtFramePacket {
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.volumes.is_empty()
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
