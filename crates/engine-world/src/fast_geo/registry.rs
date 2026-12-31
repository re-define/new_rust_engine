//! Resident `FastGeoPage` registry and mount/unmount lifecycle delta messages.

use super::FastGeoPage;
use engine_core::EntityTags;
use glam::IVec3;
use std::{collections::HashMap, sync::Arc};

/// Composite lookup key `(chunk_coord, page_tag)` for active `FastGeoPage`s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FastGeoPageKey {
    pub coord: IVec3,
    pub page_tag: u32,
}

/// Invalidation only. Consumers resolve the final page from the registry.
/// Retained message epochs must not keep retired page allocations alive.
#[derive(Clone, Copy, Debug)]
pub enum FastGeoDelta {
    Mounted { key: FastGeoPageKey },
    Unmounted { key: FastGeoPageKey },
}

impl FastGeoDelta {
    pub fn key(self) -> FastGeoPageKey {
        match self {
            Self::Mounted { key } | Self::Unmounted { key } => key,
        }
    }
}

/// World-owned registry of resident `FastGeoPage`s with zero ECS entity allocations.
#[derive(Default)]
pub struct FastGeoRegistry {
    pages: HashMap<FastGeoPageKey, Arc<FastGeoPage>>,
    total_instances: usize,
    total_colliders: usize,
    total_clusters: usize,
    total_compressed_clusters: usize,
    wind_pages: usize,
    version: u64,
}

fn page_has_wind(page: &FastGeoPage) -> bool {
    let mask = EntityTags::WIND_ANIMATED | EntityTags::VOXEL_FOLIAGE;
    page.clusters
        .iter()
        .any(|c| c.tags.contains(EntityTags::VISIBLE) && c.tags.intersects(mask) && !c.is_empty())
        || page
            .instances
            .iter()
            .any(|i| i.tags.contains(EntityTags::VISIBLE) && i.tags.intersects(mask))
}

impl FastGeoRegistry {
    fn add_page_stats(&mut self, page: &FastGeoPage) {
        self.total_instances += page.total_instance_count();
        self.total_colliders += page.colliders.len();
        self.total_clusters += page.cluster_count();
        self.total_compressed_clusters += page.compressed_cluster_count();
        if page_has_wind(page) {
            self.wind_pages += 1;
        }
    }

    fn sub_page_stats(&mut self, old: &FastGeoPage) {
        self.total_instances -= old.total_instance_count();
        self.total_colliders -= old.colliders.len();
        self.total_clusters -= old.cluster_count();
        self.total_compressed_clusters -= old.compressed_cluster_count();
        if page_has_wind(old) {
            self.wind_pages = self.wind_pages.saturating_sub(1);
        }
    }

    pub fn mount(&mut self, page: Arc<FastGeoPage>) -> [Option<FastGeoDelta>; 2] {
        let key = page.key();
        if let Some(existing) = self.pages.get(&key)
            && Arc::ptr_eq(existing, &page)
        {
            return [None, None];
        }
        let mut unmounted = None;
        if let Some(old) = self.pages.remove(&key) {
            self.sub_page_stats(&old);
            unmounted = Some(FastGeoDelta::Unmounted { key });
        }
        let mut mounted = None;
        if !page.is_empty() {
            self.add_page_stats(&page);
            mounted = Some(FastGeoDelta::Mounted { key });
            self.pages.insert(key, page);
        }
        self.version = self.version.wrapping_add(1);
        [unmounted, mounted]
    }

    pub fn unmount(&mut self, key: FastGeoPageKey) -> Option<FastGeoDelta> {
        let old = self.pages.remove(&key)?;
        self.sub_page_stats(&old);
        self.version = self.version.wrapping_add(1);
        Some(FastGeoDelta::Unmounted { key })
    }

    #[inline]
    pub fn has_wind(&self) -> bool {
        self.wind_pages > 0
    }

    #[inline]
    pub fn get(&self, key: FastGeoPageKey) -> Option<&Arc<FastGeoPage>> {
        self.pages.get(&key)
    }

    #[inline]
    pub fn pages(&self) -> impl Iterator<Item = &Arc<FastGeoPage>> {
        self.pages.values()
    }

    #[inline]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    #[inline]
    pub fn instance_count(&self) -> usize {
        self.total_instances
    }

    #[inline]
    pub fn collider_count(&self) -> usize {
        self.total_colliders
    }

    #[inline]
    pub fn cluster_count(&self) -> usize {
        self.total_clusters
    }

    #[inline]
    pub fn compressed_cluster_count(&self) -> usize {
        self.total_compressed_clusters
    }

    #[inline]
    pub fn version(&self) -> u64 {
        self.version
    }
}
