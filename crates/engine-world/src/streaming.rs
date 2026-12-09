//! 4-state CPU World Partition streaming (`Unloaded -> ProxyOnly -> LoadedDormant -> ActiveSim`).
//! Distant chunks only instantiate lightweight HLOD/CLOD root proxies (zero physics/animation cost);
//! near chunks activate full Mover, UAF animation, and Rapier3D physics.

use crate::world::EntitySpawnDesc;
use glam::IVec3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChunkResidency {
    Unloaded = 0,
    /// Far streaming ring: only HLOD / CLOD root proxies loaded; zero physics/animation.
    ProxyOnly = 1,
    /// Mid prefetch ring: full entities staged in pre-allocated 64 KiB blocks, dormant.
    LoadedDormant = 2,
    /// Near active ring: full simulation (`PHYSICS_ACTIVE | UAF_ACTIVE | MOVER_ENABLED`).
    ActiveSim = 3,
}

#[derive(Clone, Copy, Debug)]
pub struct StreamingConfig {
    pub chunk_size_m: f32,
    pub active_radius_m: f32,
    pub prefetch_radius_m: f32,
    pub proxy_radius_m: f32,
    pub ring_hysteresis_m: f32,
    pub migration_hysteresis_m: f32,
}

impl Default for StreamingConfig {
    fn default() -> Self {
        Self {
            // Large 128m × 128m spatial partition chunks (4× footprint vs 64m)
            chunk_size_m: 128.0,
            // Enlarged active simulation ring: full Rapier3D physics + UAF animation + Mover within 320m
            active_radius_m: 320.0,
            // Full high-precision `.clod` detail retained out to 520m; downgrades to HLOD Proxy only beyond 520m
            prefetch_radius_m: 520.0,
            // Horizon-covering 1.8 km HLOD proxy ring so distant landmasses are always resident & lit
            proxy_radius_m: 1800.0,
            ring_hysteresis_m: 28.0,
            migration_hysteresis_m: 1.0,
        }
    }
}

/// Authored / cooked contents for a single spatial chunk (separate far proxies vs full detail entities).
#[derive(Clone, Debug, Default)]
pub struct ChunkBlueprint {
    pub coord: IVec3,
    pub proxy_entities: Vec<EntitySpawnDesc>,
    pub detail_entities: Vec<EntitySpawnDesc>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct StreamingStats {
    pub active_chunks: u32,
    pub dormant_chunks: u32,
    pub proxy_chunks: u32,
    pub unloaded_blueprints: u32,
    pub total_entities: u32,
    pub migrations_this_frame: u32,
    pub chunks_loaded_this_frame: u32,
    pub chunks_unloaded_this_frame: u32,
}
