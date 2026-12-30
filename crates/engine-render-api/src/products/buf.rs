//! Canonical typed [`BufferKey`] definitions shared across render features so every compute,
//! transient, and history buffer allocation enforces `TypeId` agreement.

use super::BufferKey;
use crate::layout::lighting_stride;

/// Semantic marker for composite header+payload GPU buffers whose exact byte size is computed dynamically.
#[derive(Clone, Copy, Debug)]
pub struct WorldCacheLayout;
#[derive(Clone, Copy, Debug)]
pub struct GiProbeLayout;
#[derive(Clone, Copy, Debug)]
pub struct GiDirectionAtlasLayout;
#[derive(Clone, Copy, Debug)]
pub struct RadianceVolumeLayout;
#[derive(Clone, Copy, Debug)]
pub struct RadianceScratchLayout;
#[derive(Clone, Copy, Debug)]
pub struct LightVisibilityHistoryLayout;
#[derive(Clone, Copy, Debug)]
pub struct IndirectQueueLayout;

// Effects & Particles
pub const WORLD_POINTS: BufferKey<[f32; 4]> = BufferKey::new("WorldPoints");
pub const PARTICLE_ENERGY: BufferKey<u32> = BufferKey::new("ParticleEnergy");
pub const SPECULAR_SIGNAL: BufferKey<[u32; 2]> = BufferKey::new("SpecularSignal");
pub const SPECULAR_PATH: [BufferKey<[u8; lighting_stride::SPECULAR_PATH as usize]>; 2] = [
    BufferKey::new("SpecularPathA"),
    BufferKey::new("SpecularPathB"),
];
pub const REFLECTION_WORK: BufferKey<IndirectQueueLayout> = BufferKey::new("ReflectionWork");
pub const REFLECTION_HITS: BufferKey<IndirectQueueLayout> = BufferKey::new("ReflectionHits");
pub const TRANSMISSION_WORK: BufferKey<IndirectQueueLayout> = BufferKey::new("TransmissionWork");

// Denoise & Lighting pixel histories
pub const SHADOW_HISTORY: [BufferKey<[u32; 4]>; 2] = [
    BufferKey::new("ShadowHistoryA"),
    BufferKey::new("ShadowHistoryB"),
];
pub const REFLECTION_HISTORY: [BufferKey<[u32; 4]>; 2] = [
    BufferKey::new("ReflectionHistoryA"),
    BufferKey::new("ReflectionHistoryB"),
];
pub const DIRECT_HISTORY: [BufferKey<[u8; lighting_stride::DIRECT_RECORD as usize]>; 2] = [
    BufferKey::new("DirectHistoryA"),
    BufferKey::new("DirectHistoryB"),
];
pub const LIGHT_VISIBILITY_HISTORY: [BufferKey<LightVisibilityHistoryLayout>; 2] = [
    BufferKey::new("LightVisibilityA"),
    BufferKey::new("LightVisibilityB"),
];
pub const GI_ATLAS: [BufferKey<GiDirectionAtlasLayout>; 2] =
    [BufferKey::new("GiAtlasA"), BufferKey::new("GiAtlasB")];
pub const GI_PIXELS: [BufferKey<[u32; 4]>; 2] =
    [BufferKey::new("GiPixelsA"), BufferKey::new("GiPixelsB")];
pub const FIELD_PIXELS: [BufferKey<[u32; 4]>; 2] = [
    BufferKey::new("FieldPixelsA"),
    BufferKey::new("FieldPixelsB"),
];

// Lighting / GI / World Cache / Irradiance compute & transient buffers & queues
pub const WORLD_CACHE: BufferKey<WorldCacheLayout> = BufferKey::new("WorldCache");
pub const WORLD_VERTICES: BufferKey<[u8; lighting_stride::WC_VERTEX as usize]> =
    BufferKey::new("WorldVertices");
pub const WORLD_LIGHT_SUMS: BufferKey<IndirectQueueLayout> = BufferKey::new("WorldLightSums");
pub const MEGA_LIGHT_CELLS: BufferKey<[u8; lighting_stride::LIGHT_PACKET as usize]> =
    BufferKey::new("MegaLightCells");
pub const MEGA_LIGHT_CELLS_FULL: BufferKey<[u8; lighting_stride::LIGHT_PACKET as usize]> =
    BufferKey::new("MegaLightCellsFull");
pub const MEGA_LIGHT_WORK: BufferKey<IndirectQueueLayout> = BufferKey::new("MegaLightWork");
pub const MEGA_LIGHT_WORK_FULL: BufferKey<IndirectQueueLayout> =
    BufferKey::new("MegaLightWorkFull");
pub const LIGHT_VISIBILITY_VOTES: BufferKey<[u8; lighting_stride::VISIBILITY_TILE as usize]> =
    BufferKey::new("LightVisibilityVotes");
pub const SKY_SPECULAR: BufferKey<u32> = BufferKey::new("SkySpecular");
pub const DIFFUSE_EXITANCE: BufferKey<u32> = BufferKey::new("DiffuseExitance");
pub const STOCHASTIC_DIRECT: BufferKey<[u8; lighting_stride::DIRECT_SIGNAL as usize]> =
    BufferKey::new("StochasticDirect");
pub const DIFFUSE_HIT_GUIDE: BufferKey<u32> = BufferKey::new("DiffuseHitGuide");
pub const GI_PROBES: BufferKey<GiProbeLayout> = BufferKey::new("GiProbes");
pub const GI_BRDF: BufferKey<[u8; lighting_stride::PROBE_SH as usize]> = BufferKey::new("GiBrdf");
pub const GI_FILTERED: BufferKey<GiDirectionAtlasLayout> = BufferKey::new("GiFiltered");
pub const GI_SCRATCH: BufferKey<GiDirectionAtlasLayout> = BufferKey::new("GiScratch");
pub const GI_RAY_QUEUE: BufferKey<IndirectQueueLayout> = BufferKey::new("GiRayQueue");
pub const GI_SORTED_SLOTS: BufferKey<u32> = BufferKey::new("GiSortedSlots");
pub const GI_PENDING_HITS: BufferKey<IndirectQueueLayout> = BufferKey::new("GiPendingHits");
pub const GI_FAR_MISS_QUEUE: BufferKey<IndirectQueueLayout> = BufferKey::new("GiFarMissQueue");
pub const GI_RESUME_QUEUE: BufferKey<IndirectQueueLayout> = BufferKey::new("GiResumeQueue");
pub const GI_BOUNCE_QUEUE: BufferKey<IndirectQueueLayout> = BufferKey::new("GiBounceQueue");
pub const GI_SHADE_QUEUE: BufferKey<IndirectQueueLayout> = BufferKey::new("GiShadeQueue");
pub const GI_RAY_LIGHTS: BufferKey<[u32; 2]> = BufferKey::new("GiRayLights");
pub const IRRADIANCE_SAMPLES: BufferKey<[u8; lighting_stride::FIELD_SAMPLE as usize]> =
    BufferKey::new("IrradianceSamples");

// Intra-frame Visibility, Tessellation & VSM Shadow scratch queues (TransientBufferPool-aliased)
pub const VIS_DEFERRED_OCC: BufferKey<u32> = BufferKey::new("VisDeferredOcc");
pub const VIS_BVH_NODES_A: BufferKey<[u32; 4]> = BufferKey::new("VisBvhNodesA");
pub const VIS_BVH_NODES_B: BufferKey<[u32; 4]> = BufferKey::new("VisBvhNodesB");
pub const VIS_BVH_DEFERRED: BufferKey<[u32; 4]> = BufferKey::new("VisBvhDeferred");
pub const VIS_CLUSTER_CANDIDATES: BufferKey<[u32; 4]> = BufferKey::new("VisClusterCandidates");
pub const VIS_CLUSTER_DEFERRED: BufferKey<[u32; 4]> = BufferKey::new("VisClusterDeferred");
pub const VIS_BRICK_VIS_UNSORTED: BufferKey<[u32; 4]> = BufferKey::new("VisBrickVisUnsorted");
pub const VIS_BRICK_SOFT_UNSORTED: BufferKey<[u32; 4]> = BufferKey::new("VisBrickSoftUnsorted");
pub const TESS_SPLIT_QUEUE_P1: BufferKey<[u32; 4]> = BufferKey::new("TessSplitQueueP1");
pub const TESS_SPLIT_QUEUE_P2: BufferKey<[u32; 4]> = BufferKey::new("TessSplitQueueP2");
pub const TESS_OCCLUDED_PATCHES: BufferKey<[u32; 4]> = BufferKey::new("TessOccludedPatches");
pub const TESS_VISIBLE_PATCHES_P1: BufferKey<[u32; 2]> = BufferKey::new("TessVisiblePatchesP1");
pub const TESS_VISIBLE_PATCHES_P2: BufferKey<[u32; 2]> = BufferKey::new("TessVisiblePatchesP2");
pub const VSM_BVH_NODES_A: BufferKey<[u32; 4]> = BufferKey::new("VsmBvhNodesA");
pub const VSM_BVH_NODES_B: BufferKey<[u32; 4]> = BufferKey::new("VsmBvhNodesB");
pub const VSM_CLUSTER_CANDIDATES: BufferKey<[u32; 4]> = BufferKey::new("VsmClusterCandidates");
pub const VSM_NEAR_TRIANGLES: BufferKey<[u32; 2]> = BufferKey::new("VsmNearTriangles");
pub const VSM_FAR_TRIANGLES: BufferKey<[u32; 2]> = BufferKey::new("VsmFarTriangles");
pub const VSM_VISIBLE_NEAR: BufferKey<u32> = BufferKey::new("VsmVisibleNear");
pub const VSM_VISIBLE_FAR: BufferKey<u32> = BufferKey::new("VsmVisibleFar");
pub const VSM_NEAR_BRICKS: BufferKey<[u32; 4]> = BufferKey::new("VsmNearBricks");
pub const VSM_FAR_BRICKS: BufferKey<[u32; 4]> = BufferKey::new("VsmFarBricks");

// Intra-frame UE6 Niagara GPU sorting & draw-list scratch buffers (TransientBufferPool-aliased)
pub const NIAGARA_ALIVE_ALPHA: BufferKey<u32> = BufferKey::new("NiagaraAliveAlpha");
pub const NIAGARA_ALIVE_ALPHA_UNSORTED: BufferKey<[u32; 2]> =
    BufferKey::new("NiagaraAliveAlphaUnsorted");
pub const NIAGARA_ALPHA_BUCKETS: BufferKey<u32> = BufferKey::new("NiagaraAlphaDepthBuckets");
pub const NIAGARA_ALIVE_ADD: BufferKey<u32> = BufferKey::new("NiagaraAliveAdd");
