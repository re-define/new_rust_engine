//! Compile-time typed logical render product contracts, typed GPU buffer keys,
//! and open render-feature demand markers (Single Source of Truth across
//! `RenderSystemGraph`, `BuiltInTransient`, `RenderBlackboard`, and `RenderRequests`).

use engine_core::system_graph::GraphProduct;
use std::any::TypeId;
use std::marker::PhantomData;

macro_rules! define_products {
    ($( $name:ident => $str:literal $(, async = $is_async:expr)? );* $(;)?) => {
        $(
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
            pub struct $name;
            impl GraphProduct for $name {
                const NAME: &'static str = $str;
                $(const ASYNC_COMPUTE: bool = $is_async;)?
            }
        )*

        /// Single source of truth for transient image products eligible for `AsyncCompute` overlap,
        /// derived automatically from every product annotated with `async = true` above.
        pub const ASYNC_COMPUTE_PRODUCTS: &[&str] = &[
            $($(if $is_async { $str } else { "" },)?)*
        ];
    };
}

/// Canonical zero-sized typed product tokens shared by all `render-*` crates,
/// `RenderSystemGraph`, and `BuiltInTransient`.
pub mod prod {
    use super::*;

    define_products! {
        // Core GBuffer / Visibility / Post targets
        Visibility          => "Visibility";
        Depth               => "Depth";
        GBuffer             => "GBuffer";
        MotionVectors       => "MotionVectors";
        ShadowMask          => "ShadowMask", async = true;
        RawAO               => "RawAO", async = true;
        AO                  => "AO", async = true;
        Direct              => "Direct";
        Indirect            => "Indirect";
        ResolvedLighting    => "ResolvedLighting";
        ReflectedLighting   => "ReflectedLighting";
        TransmittedLighting => "TransmittedLighting";
        Hdr                 => "Hdr";
        ResolvedHdr         => "ResolvedHdr";
        PreviousResolvedHdr => "PreviousResolvedHdr";
        Ldr                 => "Ldr";

        // Bloom mip chain
        Bloom0              => "Bloom0";
        Bloom1              => "Bloom1";
        Bloom2              => "Bloom2";
        Bloom3              => "Bloom3";
        Bloom4              => "Bloom4";
        Bloom5              => "Bloom5";

        // Sky Atmosphere & Clouds
        CloudDensity        => "CloudDensity", async = true;
        Transmittance       => "Transmittance", async = true;
        MultiScatter        => "MultiScatter", async = true;
        SkyView             => "SkyView", async = true;
        SkyAerial           => "SkyAerial", async = true;
        SkySH               => "SkySH", async = true;
        SkyPrefilter        => "SkyPrefilter", async = true;

        // Visibility / NDAG / Geometry Culling products
        DepthBuckets        => "DepthBuckets";
        ClusterArgs         => "ClusterArgs";
        WantedPages         => "WantedPages";
        GeometryFeedback    => "GeometryFeedback";
        HiZ                 => "HiZ";
        VisibleInstances    => "VisibleInstances";
        DeferredInstances   => "DeferredInstances";
        NodeQueue           => "NodeQueue";
        Candidates          => "Candidates";
        DeferredNodes       => "DeferredNodes";
        Triangles           => "Triangles";
        Bricks              => "Bricks";
        SortedSoft          => "SortedSoft";
        SortedHardware      => "SortedHardware";
        TessPatches         => "TessPatches";
        VisiblePatches      => "VisiblePatches";

        // Material Binning & Runtime Virtual Texturing products
        RvtPages            => "RvtPages";
        BinMetadata         => "BinMetadata";
        SvtFeedback         => "SvtFeedback";
        ShadingMask         => "ShadingMask";
        BinArgs             => "BinArgs";
        PixelList           => "PixelList";

        // Lighting, GI & World Cache products
        LightGrid           => "LightGrid", async = true;
        WorldLampGrid       => "WorldLampGrid", async = true;
        WorldLightGrid      => "WorldLightGrid", async = true;
        LightProposals      => "LightProposals";
        LocalLightSamples   => "LocalLightSamples";
        LightVisibilityVotes => "LightVisibilityVotes";
        LightVisibility     => "LightVisibility";
        StochasticDirect    => "StochasticDirect";
        DirectHistory       => "DirectHistory";
        WorldAllocator      => "WorldAllocator", async = true;
        WorldRetired        => "WorldRetired", async = true;
        WorldSums           => "WorldSums";
        WorldDirectory      => "WorldDirectory", async = true;
        WorldPaths          => "WorldPaths";
        WorldReservations   => "WorldReservations";
        LitWorldPaths       => "LitWorldPaths";
        WorldObservations   => "WorldObservations";
        WorldCache          => "WorldCache";
        DirectionalCache    => "DirectionalCache";
        DiffuseExitance     => "DiffuseExitance";
        SkySpecular         => "SkySpecular";
        ReflectionWork      => "ReflectionWork", async = true;
        TransmissionWork    => "TransmissionWork", async = true;
        SpecularSignal      => "SpecularSignal";
        FilteredSpecular    => "FilteredSpecular";
        FilteredShadow      => "FilteredShadow";
        DiffuseSignal       => "DiffuseSignal";
        ReconstructionInputs => "ReconstructionInputs";

        // GI Screen Probes & Radiance / Irradiance Volumes
        GiResources         => "GiResources";
        GiPrevious          => "GiPrevious";
        UniformProbes       => "UniformProbes";
        UncoveredSurfaces   => "UncoveredSurfaces";
        GiPlacement         => "GiPlacement";
        GiSeeds             => "GiSeeds";
        GiRayQueue          => "GiRayQueue";
        GiFirstHit          => "GiFirstHit";
        GiBounceQueue       => "GiBounceQueue";
        GiRayLights         => "GiRayLights";
        GiDirections        => "GiDirections";
        GiDenoised1         => "GiDenoised1";
        GiDenoised2         => "GiDenoised2";
        GiFiltered          => "GiFiltered";
        GiProbes            => "GiProbes";
        GiPixels            => "GiPixels";
        RadianceVolume      => "RadianceVolume";
        RadianceDemand      => "RadianceDemand";
        RadiancePriorities  => "RadiancePriorities";
        RadianceCutoff      => "RadianceCutoff";
        RadianceQueue       => "RadianceQueue";
        RadianceBrdf        => "RadianceBrdf";
        RadianceTiles       => "RadianceTiles";
        NiagaraVfx          => "NiagaraVfx", async = true;
        RadianceRaw         => "RadianceRaw";
        RadianceFiltered    => "RadianceFiltered";
        IrradianceVolume    => "IrradianceVolume";
        IrradianceDemand    => "IrradianceDemand";
        IrradiancePriorities => "IrradiancePriorities";
        IrradianceCutoff    => "IrradianceCutoff";
        IrradianceQueue     => "IrradianceQueue";
        FieldOffsets        => "FieldOffsets";
        IrradianceTiles     => "IrradianceTiles";
        IrradianceRaw       => "IrradianceRaw";
        IrradianceFiltered  => "IrradianceFiltered";
        FieldRays           => "FieldRays";
        FieldIrradiance     => "FieldIrradiance";
        FieldMoments        => "FieldMoments";
        FieldSamples        => "FieldSamples";
        FieldPixels         => "FieldPixels";

        // VSM & Ray Tracing
        DynamicMask         => "DynamicMask";
        DirtyPages          => "DirtyPages";
        ShadowJobs          => "ShadowJobs";
        IndexedShadowLists  => "IndexedShadowLists";
        VsmDepth            => "VsmDepth";
        FarDepth            => "FarDepth";
        VsmPool             => "VsmPool";
        VsmMapping          => "VsmMapping";
        TLAS                => "TLAS";

        // Effects & Exposure
        PcgPoints           => "PcgPoints", async = true;
        ParticleEnergy      => "ParticleEnergy", async = true;
        Histogram           => "Histogram", async = true;
        Exposure            => "Exposure", async = true;

        // Frame inputs & RT orchestration products
        RetiredSlot         => "RetiredSlot";
        PageRequests        => "PageRequests";
        Counters            => "Counters";
        Assets              => "Assets";
        AssetDelta          => "AssetDelta";
        MeshTable           => "MeshTable";
        GeometryPages       => "GeometryPages";
        AssemblyRefs        => "AssemblyRefs";
        RayMeshes           => "RayMeshes";
        SkinPalette         => "SkinPalette";
        SkinBuffer          => "SkinBuffer";
        Staging             => "Staging";
        Lights              => "Lights";
        LightBuffer         => "LightBuffer";
        Camera              => "Camera";
        Geometry            => "Geometry";
        Transforms          => "Transforms";
        Surfaces            => "Surfaces";
        Motion              => "Motion";
        Materials           => "Materials";
        Textures            => "Textures";
        Instances           => "Instances";
        DrawBatches         => "DrawBatches";
        GeometryHints       => "GeometryHints";
        GeometryReads       => "GeometryReads";
        View                => "View";
        ShadowView          => "ShadowView";
        SceneTables         => "SceneTables";
        TexturePages        => "TexturePages";
        StreamStats         => "StreamStats";
        RayStats            => "RayStats";
        Targets             => "Targets";
        Readback            => "Readback";
        Feedback            => "Feedback";
    }
}

/// Compile-time typed key for shared GPU compute / transient buffers, binding a logical name
/// to an exact Rust element or layout marker type `T` so two features cannot silently alias
/// incompatible buffer layouts.
#[derive(Debug)]
pub struct BufferKey<T: ?Sized + 'static> {
    pub name: &'static str,
    _marker: PhantomData<fn() -> T>,
}

impl<T: ?Sized + 'static> Clone for BufferKey<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: ?Sized + 'static> Copy for BufferKey<T> {}

impl<T: ?Sized + 'static> BufferKey<T> {
    #[inline]
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            _marker: PhantomData,
        }
    }

    #[inline]
    pub fn type_id(self) -> TypeId {
        TypeId::of::<T>()
    }
}

impl<T: Sized + 'static> BufferKey<T> {
    #[inline]
    pub const fn stride_bytes(self) -> u64 {
        std::mem::size_of::<T>() as u64
    }
}

/// Canonical typed [`BufferKey`] definitions shared across render features so every compute,
/// transient, and history buffer allocation enforces `TypeId` agreement.
pub mod buf {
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
    pub const TRANSMISSION_WORK: BufferKey<IndirectQueueLayout> =
        BufferKey::new("TransmissionWork");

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
    pub const GI_BRDF: BufferKey<[u8; lighting_stride::PROBE_SH as usize]> =
        BufferKey::new("GiBrdf");
    pub const GI_FILTERED: BufferKey<GiDirectionAtlasLayout> = BufferKey::new("GiFiltered");
    pub const GI_SCRATCH: BufferKey<GiDirectionAtlasLayout> = BufferKey::new("GiScratch");
    pub const GI_RAY_QUEUE: BufferKey<IndirectQueueLayout> = BufferKey::new("GiRayQueue");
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
}

/// Maximum Dual-Kawase bloom mip chain depth exposed via [`BloomSlot`].
pub const MAX_BLOOM_MIPS: usize = 6;

/// Compile-time typed blackboard slot binding a logical [`GraphProduct`] token to its
/// concrete frame-local payload type.
///
/// Downstream plugins may define arbitrary new `BlackboardSlot` types to publish and consume
/// feature-private RDG image/buffer handles without modifying `RenderBlackboard`.
pub trait BlackboardSlot: Send + Sync + 'static {
    type Product: GraphProduct;
    type Value: Send + Sync + 'static;
    /// Logical `GraphProduct::NAME` tokens allowed to publish or refine this slot.
    /// Defaults to `[Self::Product::NAME]`; temporal filters refining a raw signal may list both.
    const ALLOWED_WRITERS: &'static [&'static str] = &[Self::Product::NAME];
}

/// Half-resolution HZB GTAO raw + bilateral-filtered RDG targets (`render-lighting`).
#[derive(Clone, Copy, Debug)]
pub struct GtaoTargets {
    pub raw: engine_rdg::RdgImageId,
    pub filtered: engine_rdg::RdgImageId,
}

/// Typed blackboard slot for half-resolution GTAO targets (`prod::AO`).
pub struct GtaoSlot;
impl BlackboardSlot for GtaoSlot {
    type Product = prod::AO;
    type Value = GtaoTargets;
}

/// 6-mip Dual-Kawase HDR Bloom pyramid RDG image and per-mip bindless descriptors (`render-post`).
#[derive(Clone, Copy, Debug)]
pub struct BloomTargets {
    pub pyramid: engine_rdg::RdgImageId,
    pub mip_slots_s: [u32; MAX_BLOOM_MIPS],
    pub mip_slots_u: [u32; MAX_BLOOM_MIPS],
}

/// Typed blackboard slot for the Dual-Kawase bloom pyramid (`prod::Bloom0`).
pub struct BloomSlot;
impl BlackboardSlot for BloomSlot {
    type Product = prod::Bloom0;
    type Value = BloomTargets;
}

/// Ping-pong temporal resolve / TAA history targets (`render-post`).
#[derive(Clone, Copy, Debug)]
pub struct TaaHistoryTargets {
    pub prev: engine_rdg::RdgImageId,
    pub next: engine_rdg::RdgImageId,
}

/// Typed blackboard slot for temporal resolve history targets (`prod::ResolvedHdr`).
pub struct TaaHistorySlot;
impl BlackboardSlot for TaaHistorySlot {
    type Product = prod::ResolvedHdr;
    type Value = TaaHistoryTargets;
}

/// Feature-private ping-pong scratch image used by screen-space reflections/transmission (`render-effects`).
#[derive(Clone, Copy, Debug)]
pub struct ReflectionTarget(pub engine_rdg::RdgImageId);

/// Typed blackboard slot for the reflections/transmission scratch target (`prod::ReflectedLighting`).
pub struct ReflectionScratchSlot;
impl BlackboardSlot for ReflectionScratchSlot {
    type Product = prod::ReflectedLighting;
    type Value = ReflectionTarget;
}

/// Marker trait for open, extensible render-feature capability / signal demands registered via
/// `RenderRequests::request::<D>()` and queried via `RenderContext::has_demand::<D>()`.
pub trait RenderDemand: Send + Sync + 'static {}

/// Built-in open demand markers (downstream plugins may define arbitrary new `RenderDemand` types).
pub mod demand {
    use super::RenderDemand;

    #[derive(Clone, Copy, Debug, Default)]
    pub struct CameraLightGridDemand;
    #[derive(Clone, Copy, Debug, Default)]
    pub struct WorldLightsDemand;
    #[derive(Clone, Copy, Debug, Default)]
    pub struct OccluderRevisionsDemand;
    #[derive(Clone, Copy, Debug, Default)]
    pub struct DiffuseExitanceDemand;
    #[derive(Clone, Copy, Debug, Default)]
    pub struct DiffuseHitGuideDemand;
    #[derive(Clone, Copy, Debug, Default)]
    pub struct WorldRadianceCacheDemand;
    #[derive(Clone, Copy, Debug, Default)]
    pub struct DirectionalRadianceCacheDemand;

    impl RenderDemand for CameraLightGridDemand {}
    impl RenderDemand for WorldLightsDemand {}
    impl RenderDemand for OccluderRevisionsDemand {}
    impl RenderDemand for DiffuseExitanceDemand {}
    impl RenderDemand for DiffuseHitGuideDemand {}
    impl RenderDemand for WorldRadianceCacheDemand {}
    impl RenderDemand for DirectionalRadianceCacheDemand {}
}

/// Stack-inline, zero-allocation set of active `RenderDemand` `TypeId`s collected before frame recording.
/// Covers up to 16 active demand markers inline on the stack (zero heap allocations on steady frames)
/// and overflows seamlessly to a `Vec<TypeId>` if plugins register more.
#[derive(Clone, Debug)]
pub struct DemandSet {
    inline: [TypeId; Self::INLINE_CAP],
    inline_len: u8,
    overflow: Vec<TypeId>,
}

impl Default for DemandSet {
    fn default() -> Self {
        Self::new()
    }
}

impl DemandSet {
    const INLINE_CAP: usize = 16;

    #[inline]
    pub fn new() -> Self {
        Self {
            inline: [TypeId::of::<()>(); Self::INLINE_CAP],
            inline_len: 0,
            overflow: Vec::new(),
        }
    }

    #[inline]
    pub fn insert<D: RenderDemand>(&mut self) {
        self.insert_id(TypeId::of::<D>());
    }

    #[inline]
    pub fn insert_id(&mut self, id: TypeId) {
        let len = self.inline_len as usize;
        if self.inline[..len].contains(&id) || self.overflow.contains(&id) {
            return;
        }
        if len < Self::INLINE_CAP {
            self.inline[len] = id;
            self.inline_len = (len + 1) as u8;
        } else {
            self.overflow.push(id);
        }
    }

    #[inline]
    pub fn contains<D: RenderDemand>(&self) -> bool {
        let id = TypeId::of::<D>();
        let len = self.inline_len as usize;
        self.inline[..len].contains(&id) || self.overflow.contains(&id)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.inline_len as usize + self.overflow.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.inline_len == 0 && self.overflow.is_empty()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.inline_len = 0;
        self.overflow.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demand_set_deduplicates_spills_past_inline_cap_and_clears() {
        struct D<const N: usize>;
        impl<const N: usize> RenderDemand for D<N> {}

        let mut demands = DemandSet::new();
        demands.insert::<D<0>>();
        demands.insert::<D<0>>();
        assert_eq!(demands.len(), 1);

        macro_rules! insert_many {
            ($($n:literal),+) => { $(demands.insert::<D<$n>>();)+ };
        }
        insert_many!(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17);
        // Duplicate on overflow side must also be ignored.
        demands.insert::<D<16>>();
        demands.insert::<D<17>>();
        assert_eq!(demands.len(), 18);
        assert!(demands.contains::<D<0>>());
        assert!(demands.contains::<D<15>>());
        assert!(demands.contains::<D<16>>());
        assert!(demands.contains::<D<17>>());
        assert!(!demands.contains::<D<18>>());

        demands.clear();
        assert!(demands.is_empty());
        assert!(!demands.contains::<D<0>>());
        assert!(!demands.contains::<D<17>>());
    }
}
