//! Compile-time typed logical render product contracts, typed GPU buffer keys,
//! and open render-feature demand markers (Single Source of Truth across
//! `RenderSystemGraph`, `BuiltInTransient`, `RenderBlackboard`, and `RenderRequests`).

use engine_core::system_graph::GraphProduct;
use std::any::TypeId;
use std::collections::HashSet;
use std::marker::PhantomData;
use std::sync::Arc;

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
    };
}

/// Canonical zero-sized typed product tokens shared by all `render-*` crates and `BuiltInTransient`.
pub mod prod {
    use super::*;

    define_products! {
        // Core GBuffer / Visibility / Post targets
        Visibility          => "Visibility";
        GBuffer             => "GBuffer";
        MotionVectors       => "MotionVectors";
        ShadowMask          => "ShadowMask";
        RawAO               => "RawAO", async = true;
        AO                  => "AO", async = true;
        Direct              => "Direct";
        Indirect            => "Indirect";
        ResolvedLighting    => "ResolvedLighting";
        ReflectedLighting   => "ReflectedLighting";
        TransmittedLighting => "TransmittedLighting";
        Hdr                 => "Hdr";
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

        // Lighting & World Cache async compute products
        LightGrid           => "LightGrid", async = true;
        WorldLampGrid       => "WorldLampGrid", async = true;
        WorldLightGrid      => "WorldLightGrid", async = true;
        WorldAllocator      => "WorldAllocator", async = true;
        WorldRetired        => "WorldRetired", async = true;
        WorldDirectory      => "WorldDirectory", async = true;
        WorldCache          => "WorldCache";
        DirectionalCache    => "DirectionalCache";
        DiffuseExitance     => "DiffuseExitance";
        SkySpecular         => "SkySpecular";
        SpecularSignal      => "SpecularSignal";
        FilteredSpecular    => "FilteredSpecular";
        FilteredShadow      => "FilteredShadow";
        DiffuseSignal       => "DiffuseSignal";
        ReconstructionGuides => "ReconstructionGuides";

        // VSM & Ray Tracing
        VsmPool             => "VsmPool";
        VsmMapping          => "VsmMapping";
        TLAS                => "TLAS";

        // Effects & Exposure
        PcgPoints           => "PcgPoints", async = true;
        ParticleEnergy      => "ParticleEnergy", async = true;
        Histogram           => "Histogram", async = true;
        Exposure            => "Exposure", async = true;

        // Frame inputs
        View                => "View";
        ShadowView          => "ShadowView";
        LightBuffer         => "LightBuffer";
        Materials           => "Materials";
        Instances           => "Instances";
    }

    /// Single source of truth for transient image products eligible for `AsyncCompute` overlap.
    pub const ASYNC_COMPUTE_PRODUCTS: &[&str] = &[
        CloudDensity::NAME,
        Transmittance::NAME,
        MultiScatter::NAME,
        SkyView::NAME,
        SkyAerial::NAME,
        SkySH::NAME,
        SkyPrefilter::NAME,
        RawAO::NAME,
        AO::NAME,
        LightGrid::NAME,
        WorldLampGrid::NAME,
        WorldLightGrid::NAME,
        WorldAllocator::NAME,
        WorldRetired::NAME,
        WorldDirectory::NAME,
        PcgPoints::NAME,
        ParticleEnergy::NAME,
        Histogram::NAME,
        Exposure::NAME,
    ];
}

/// Compile-time typed key for shared GPU compute / transient buffers, binding a logical name
/// to an exact Rust element type `T` so two features cannot silently alias incompatible layouts.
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

/// Immutable, cheaply cloneable set of active `RenderDemand` `TypeId`s collected before frame recording.
#[derive(Clone, Debug, Default)]
pub struct DemandSet {
    ids: Arc<HashSet<TypeId>>,
}

impl DemandSet {
    pub fn from_set(ids: HashSet<TypeId>) -> Self {
        Self { ids: Arc::new(ids) }
    }

    #[inline]
    pub fn contains<D: RenderDemand>(&self) -> bool {
        self.ids.contains(&TypeId::of::<D>())
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.ids.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_core::system_graph::product;

    #[test]
    fn typed_products_and_open_demand_set_work_for_custom_plugins() {
        struct CustomCausticsDemand;
        impl RenderDemand for CustomCausticsDemand {}

        struct CustomCausticsProduct;
        impl GraphProduct for CustomCausticsProduct {
            const NAME: &'static str = "CustomCaustics";
            const ASYNC_COMPUTE: bool = true;
        }

        assert_eq!(product::<prod::GBuffer>(), "GBuffer");
        assert_eq!(product::<CustomCausticsProduct>(), "CustomCaustics");
        assert!(prod::ASYNC_COMPUTE_PRODUCTS.contains(&product::<prod::LightGrid>()));
        assert!(!prod::ASYNC_COMPUTE_PRODUCTS.contains(&product::<prod::Hdr>()));

        let mut set = HashSet::new();
        set.insert(TypeId::of::<CustomCausticsDemand>());
        set.insert(TypeId::of::<demand::DiffuseExitanceDemand>());
        let demands = DemandSet::from_set(set);
        assert!(demands.contains::<CustomCausticsDemand>());
        assert!(demands.contains::<demand::DiffuseExitanceDemand>());
        assert!(!demands.contains::<demand::WorldLightsDemand>());

        const KEY: BufferKey<[f32; 4]> = BufferKey::new("test_rgba");
        assert_eq!(KEY.stride_bytes(), 16);
        assert_eq!(KEY.type_id(), TypeId::of::<[f32; 4]>());
    }
}
