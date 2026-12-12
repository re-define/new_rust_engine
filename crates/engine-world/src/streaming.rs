//! 4-state CPU World Partition streaming (`Unloaded -> ProxyOnly -> LoadedDormant -> ActiveSim`).
//! Distant chunks only instantiate lightweight HLOD/CLOD root proxies (zero physics/animation cost);
//! near chunks activate full Mover, UAF animation, and Rapier3D physics.

use crate::world::EntitySpawnDesc;
use glam::{DVec3, IVec3};

/// Horizontal chunk ownership for both scene authoring and live migration.
pub fn chunk_coord(position: DVec3, chunk_size_m: f32) -> IVec3 {
    let size = f64::from(chunk_size_m);
    IVec3::new(
        (position.x / size).floor() as i32,
        0,
        (position.z / size).floor() as i32,
    )
}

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

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StreamingConfig {
    pub chunk_size_m: f32,
    pub active_radius_m: f32,
    pub prefetch_radius_m: f32,
    pub proxy_radius_m: f32,
    pub ring_hysteresis_m: f32,
    pub migration_hysteresis_m: f32,
    /// A transition is atomic. A single oversized chunk may use the whole frame.
    pub max_transitions_per_frame: usize,
    pub max_spawns_per_frame: usize,
    pub commit_budget_ms: f32,
    pub lookahead_s: f32,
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
            max_transitions_per_frame: 24,
            max_spawns_per_frame: 2048,
            commit_budget_ms: 1.5,
            lookahead_s: 0.20,
        }
    }
}

impl StreamingConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        let radii = [
            self.active_radius_m,
            self.prefetch_radius_m,
            self.proxy_radius_m,
        ];
        anyhow::ensure!(
            self.chunk_size_m.is_finite() && self.chunk_size_m > 0.0,
            "chunk size must be positive"
        );
        anyhow::ensure!(
            radii.iter().all(|r| r.is_finite() && *r >= 0.0)
                && radii.windows(2).all(|w| w[0] <= w[1]),
            "expected 0 <= active <= prefetch <= proxy"
        );
        anyhow::ensure!(
            [self.ring_hysteresis_m, self.migration_hysteresis_m]
                .into_iter()
                .all(|h| h.is_finite() && h >= 0.0),
            "streaming hysteresis must be nonnegative"
        );
        anyhow::ensure!(
            self.max_transitions_per_frame > 0
                && self.max_spawns_per_frame > 0
                && self.commit_budget_ms.is_finite()
                && self.commit_budget_ms > 0.
                && self.lookahead_s.is_finite()
                && self.lookahead_s >= 0.,
            "invalid streaming budget"
        );
        Ok(())
    }
}

/// Authored / cooked contents for a single spatial chunk (separate far proxies vs full detail entities).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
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
    pub deferred_transitions: u32,
    pub committed_entities: u32,
    pub prepared_chunks: u32,
}

/// Simulation drives physics. View and predicted view only request render content.
#[derive(Clone, Copy)]
pub struct StreamSources {
    pub simulation: DVec3,
    pub view: DVec3,
    pub predicted: DVec3,
}

impl StreamSources {
    pub fn camera(view: DVec3) -> Self {
        Self {
            simulation: view,
            view,
            predicted: view,
        }
    }

    pub(crate) fn target(
        &self,
        center: DVec3,
        current: ChunkResidency,
        cfg: &StreamingConfig,
    ) -> (ChunkResidency, f64) {
        use ChunkResidency::*;
        let distance = |p: DVec3| (p.x - center.x).powi(2) + (p.z - center.z).powi(2);
        let sim = distance(self.simulation);
        let view = distance(self.view).min(distance(self.predicted));
        let within = |level, r: f32, d: f64| {
            let h = if current >= level {
                cfg.ring_hysteresis_m
            } else {
                0.0
            };
            d <= f64::from(r + h).powi(2)
        };
        if within(ActiveSim, cfg.active_radius_m, sim) {
            (ActiveSim, sim)
        } else if within(LoadedDormant, cfg.prefetch_radius_m, view) {
            (LoadedDormant, view)
        } else if within(ProxyOnly, cfg.proxy_radius_m, view) {
            (ProxyOnly, view)
        } else {
            (Unloaded, view)
        }
    }
}

use anyhow::{Context, Result, ensure};
use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

#[derive(Clone, Debug)]
pub enum ChunkSource {
    Memory(Arc<ChunkBlueprint>),
    File(PathBuf),
}

impl ChunkSource {
    pub fn read(&self, coord: IVec3, detail: bool) -> Result<Vec<EntitySpawnDesc>> {
        let rows = match self {
            Self::Memory(bp) => {
                if detail {
                    bp.detail_entities.clone()
                } else {
                    bp.proxy_entities.clone()
                }
            }
            Self::File(path) => {
                let bytes =
                    std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
                let bp: ChunkBlueprint = serde_json::from_slice(&bytes)
                    .with_context(|| format!("decoding {}", path.display()))?;
                ensure!(
                    bp.coord == coord,
                    "chunk coordinate mismatch in {}",
                    path.display()
                );
                if detail {
                    bp.detail_entities
                } else {
                    bp.proxy_entities
                }
            }
        };
        for row in &rows {
            ensure!(
                row.world_position.is_finite()
                    && row.rotation.is_normalized()
                    && row.scale.is_finite()
                    && row.bounds_radius.is_finite()
                    && !row.tags.contains(engine_core::EntityTags::PERSISTENT)
                    && !row.light.as_ref().is_some_and(|l| l.kind.is_infinite()),
                "invalid spatial entity in {coord:?}"
            );
        }
        Ok(rows)
    }
}

struct Pending {
    requested: bool,
    ticket: u64,
    detail: bool,
    rows: Option<Result<Vec<EntitySpawnDesc>>>,
}

struct Job {
    coord: IVec3,
    ticket: u64,
    detail: bool,
    source: ChunkSource,
}

type Completion = (IVec3, u64, Result<Vec<EntitySpawnDesc>>);

struct Loader {
    jobs: Sender<Job>,
    results: Receiver<Completion>,
}

const MAX_PENDING: usize = 32;

impl Loader {
    fn start() -> Result<Self> {
        let (jobs, rx) = bounded::<Job>(MAX_PENDING);
        let (tx, results) = unbounded();
        std::thread::Builder::new()
            .name("engine-world-streaming".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    let rows = job.source.read(job.coord, job.detail);
                    if tx.send((job.coord, job.ticket, rows)).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { jobs, results })
    }
}

/// One slot per coordinate. A late result from a canceled request cannot commit into a new one.
#[derive(Default)]
pub(crate) struct StreamQueue {
    loader: Option<Loader>,
    pending: HashMap<IVec3, Pending>,
    ticket: u64,
}

impl StreamQueue {
    pub fn drain(&mut self) {
        if let Some(loader) = &self.loader {
            for (coord, ticket, rows) in loader.results.try_iter() {
                if let Some(p) = self.pending.get_mut(&coord)
                    && p.ticket == ticket
                {
                    p.rows = Some(rows);
                }
            }
        }
    }

    pub fn cancel(&mut self, coord: IVec3) {
        if !self.pending.is_empty() {
            self.pending.remove(&coord);
        }
    }

    pub fn request(&mut self, coord: IVec3, detail: bool, source: &ChunkSource) -> Result<()> {
        if let Some(p) = self.pending.get_mut(&coord) {
            if p.detail == detail {
                p.requested = true;
                return Ok(());
            }
            self.cancel(coord);
        }
        if self.pending.len() >= MAX_PENDING {
            return Ok(());
        }
        if self.loader.is_none() {
            self.loader = Some(Loader::start()?);
        }
        self.ticket = self.ticket.wrapping_add(1);
        let ticket = self.ticket;
        let job = Job {
            coord,
            ticket,
            detail,
            source: source.clone(),
        };
        match self.loader.as_ref().unwrap().jobs.try_send(job) {
            Ok(()) => {
                self.pending.insert(
                    coord,
                    Pending {
                        ticket,
                        detail,
                        rows: None,
                        requested: true,
                    },
                );
            }
            Err(crossbeam_channel::TrySendError::Full(_)) => {}
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                anyhow::bail!("chunk loader disconnected")
            }
        }
        Ok(())
    }

    pub fn discard_unrequested(&mut self) {
        self.pending.retain(|_, p| std::mem::take(&mut p.requested));
    }

    pub fn ready(&self, coord: IVec3) -> Option<usize> {
        self.pending
            .get(&coord)?
            .rows
            .as_ref()
            .map(|r| r.as_ref().map_or(0, Vec::len))
    }

    pub fn take(&mut self, coord: IVec3) -> Result<Vec<EntitySpawnDesc>> {
        self.pending
            .remove(&coord)
            .and_then(|p| p.rows)
            .expect("ready checked before commit")
    }
}
