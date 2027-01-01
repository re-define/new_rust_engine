//! Automatic RDG transient image/buffer lifetime interval derivation and config-hash fingerprinting.

use super::RenderSystemGraph;
use crate::{GpuSceneCache, RenderConfig, TransientLifetimePlan};
use anyhow::Result;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

impl RenderSystemGraph {
    /// Compute the exact logical lifetime intervals for every product in the compiled graph.
    /// Drives automatic RDG transient heap aliasing with zero manual reuse strings.
    pub fn transient_lifetimes(&self) -> Result<TransientLifetimePlan> {
        self.transient_lifetimes_for(false)
    }

    pub fn transient_lifetimes_for(&self, extend_lifetimes: bool) -> Result<TransientLifetimePlan> {
        let plan = self.graph.plan()?;
        Ok((*self.cached_lifetime_plan(&plan.order, extend_lifetimes)).clone())
    }

    /// Return a cached `Arc<TransientLifetimePlan>` for `(graph_topology, extend_lifetimes)`,
    /// eliminating per-frame ~170-entry HashMap/HashSet allocation and re-hashing.
    pub(super) fn cached_lifetime_plan(
        &self,
        order: &[usize],
        extend_lifetimes: bool,
    ) -> Arc<TransientLifetimePlan> {
        let mut guard = self.cached_lifetimes.lock().unwrap();
        if let Some((cached_extend, ref plan)) = *guard
            && cached_extend == extend_lifetimes
        {
            return Arc::clone(plan);
        }
        let built = Arc::new(self.build_lifetime_plan(order, extend_lifetimes));
        *guard = Some((extend_lifetimes, Arc::clone(&built)));
        built
    }

    pub(super) fn build_lifetime_plan(
        &self,
        order: &[usize],
        extend_lifetimes: bool,
    ) -> TransientLifetimePlan {
        let mut intervals: HashMap<&'static str, (usize, usize)> = HashMap::new();
        let specs = self.graph.specs();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        order.len().hash(&mut hasher);
        extend_lifetimes.hash(&mut hasher);
        for (pos, &idx) in order.iter().enumerate() {
            let spec = &specs[idx];
            spec.name.hash(&mut hasher);
            // Scale system ordinals into the exact 256-tick coordinate space used by
            // `ObservedPassLifetimes` (`group_ord * 256 + sub_pass`) so fallback
            // `product_intervals` and refined `pass_image_intervals` live in one timeline.
            let tick_start = pos * 256;
            let tick_end = pos * 256 + 255;
            for &p in spec.reads.iter().chain(spec.writes.iter()) {
                intervals
                    .entry(p)
                    .and_modify(|(first, last)| {
                        *first = (*first).min(tick_start);
                        *last = (*last).max(tick_end);
                    })
                    .or_insert((tick_start, tick_end));
            }
        }
        self.custom_transients.len().hash(&mut hasher);
        for desc in &self.custom_transients {
            desc.name.hash(&mut hasher);
            desc.extent.hash(&mut hasher);
            desc.mip_levels.hash(&mut hasher);
            desc.max_mips.hash(&mut hasher);
            desc.products.hash(&mut hasher);
            desc.external_output.hash(&mut hasher);
            desc.per_mip_views.hash(&mut hasher);
        }
        let async_products: HashSet<&'static str> = crate::products::prod::ASYNC_COMPUTE_PRODUCTS
            .iter()
            .copied()
            .collect();
        TransientLifetimePlan {
            topology_hash: hasher.finish().max(1),
            product_intervals: intervals,
            async_products,
            pass_image_intervals: HashMap::new(),
            custom_images: self.custom_transients.clone(),
            extend_lifetimes,
        }
    }
}

pub(super) fn transient_config_hash(
    topology_hash: u64,
    gpu_scene: &GpuSceneCache,
    config: &RenderConfig,
) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    topology_hash.hash(&mut h);
    gpu_scene.viewport.targets.width.hash(&mut h);
    gpu_scene.viewport.targets.height.hash(&mut h);
    gpu_scene.viewport.targets.display_width.hash(&mut h);
    gpu_scene.viewport.targets.display_height.hash(&mut h);
    config.enable_shadows.hash(&mut h);
    config.rdg.enable_async_compute.hash(&mut h);
    config.options.hash_topology(&mut h);
    config.geometry.hash_topology(&mut h);
    config.page_budgets.hardware_brick_jobs.hash(&mut h);
    gpu_scene.has_voxel_bricks().hash(&mut h);
    gpu_scene.has_tessellation().hash(&mut h);
    h.finish().max(1)
}
