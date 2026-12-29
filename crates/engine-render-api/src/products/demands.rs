//! Open, extensible render-feature capability / signal demands registered before frame recording.

use std::any::TypeId;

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
    fn insert_id(&mut self, id: TypeId) {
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
