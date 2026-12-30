//! Compile-time typed logical render product contracts, typed GPU buffer keys,
//! and open render-feature demand markers (Single Source of Truth across
//! `RenderSystemGraph`, `BuiltInTransient`, `RenderBlackboard`, and `RenderRequests`).

use engine_core::system_graph::GraphProduct;
use std::any::TypeId;
use std::marker::PhantomData;

pub mod buf;
mod demands;

pub use demands::{DemandSet, RenderDemand, demand};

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
        RadianceHits        => "RadianceHits", async = true;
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
        IrradianceHits      => "IrradianceHits", async = true;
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
