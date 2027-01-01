//! Pure, immutable `RenderSnapshot` data contracts crossing Game Thread -> Render Thread.
//!
//! Zero Vulkan, zero RDG execution handles, and zero ECS/World references.

use crate::abi::{CameraSnapshot, GpuLight};
use crate::extractor::SnapshotExtensions;
use anyhow::{Context, Result, ensure};
use bytemuck::{Pod, Zeroable};
use engine_assets::StaticFrame;
use engine_core::{EntityId, time::FrameTime};
use glam::Mat4;
use std::ops::Deref;
use std::sync::Arc;

pub mod columns;
pub mod frame_column;

pub use columns::{
    RenderBounds, RenderColumns, RenderGeometry, RenderItem, RenderMotion, RenderSkin,
    RenderSurface, RenderTransform, RenderView,
};
pub use frame_column::{FAST_GEO_GEN_BIT, FrameColumn, SkinSlices};

/// Clear and reserve a reusable frame buffer while releasing huge outlier capacities.
pub fn reuse_vec<T>(mut buffer: Vec<T>, needed: usize) -> Vec<T> {
    buffer.clear();
    // Release an outlier after a large population or residency drop.
    if buffer.capacity() > needed.saturating_mul(4)
        && buffer.capacity() * std::mem::size_of::<T>() > 4 * 1024 * 1024
    {
        return Vec::with_capacity(needed);
    }
    buffer.reserve(needed);
    buffer
}

/// Previous projection in current primary-light order. Local indices are
/// valid only against the immediately preceding visibility hash.
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
#[repr(C)]
pub struct GpuLightHistory {
    pub previous_index: u32,
    pub power_ratio: f32,
}

impl GpuLightHistory {
    pub const ABSENT: Self = Self {
        previous_index: u32::MAX,
        power_ratio: 0.,
    };
}
const _: () = assert!(std::mem::size_of::<GpuLightHistory>() == 8);

/// Per-frame page caching metrics emitted by `RenderWorld`.
#[derive(Default, Debug, Copy, Clone)]
pub struct RenderPageStats {
    pub created: usize,
    pub updated: usize,
    pub retired: usize,
    pub shared: usize,
}

/// The producer owns these buffers until [`Self::finish`] validates and seals the frame.
pub struct RenderSnapshotBuilder {
    pub time: FrameTime,
    pub camera: CameraSnapshot,
    pub prev_view_proj: Mat4,
    pub selected_entity: Option<EntityId>,
    pub scene: RenderScene,
    /// Extensible typed immutable frame packets populated by registered `WorldExtractor`s.
    pub extensions: SnapshotExtensions,
}

/// A submitted frame grants read-only access, including to its extension table.
/// The final consumer can return CPU storage by consuming the frame.
///
/// ```compile_fail
/// fn rewrite(mut frame: engine_render_api::RenderSnapshot) {
///     frame.extensions.clear();
/// }
/// ```
pub struct RenderSnapshot(RenderSnapshotBuilder);

impl Deref for RenderSnapshot {
    type Target = RenderSnapshotBuilder;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl RenderSnapshotBuilder {
    pub fn finish(self) -> Result<RenderSnapshot> {
        let camera = &self.camera;
        ensure!(
            camera.world_pos.is_finite()
                && camera.target.is_finite()
                && camera.fov_y_rad > 0.
                && camera.fov_y_rad < std::f32::consts::PI
                && camera.aspect.is_finite()
                && camera.near.is_finite()
                && camera.width > 0
                && camera.height > 0
                && camera.hour_of_day.is_finite()
                && camera.sun_toward_sky.is_finite()
                && camera.moon_toward_sky.is_finite()
                && camera.wind_strength.is_finite()
                && camera.exposure_ev.is_finite()
                && camera.jitter_ndc.iter().all(|v| v.is_finite())
                && self.prev_view_proj.is_finite(),
            "invalid camera or previous projection for frame {}",
            self.time.frame_id
        );
        self.scene
            .validate()
            .with_context(|| format!("sealing frame {}", self.time.frame_id))?;
        Ok(RenderSnapshot(self))
    }
}

/// Render-facing data only. No ECS row addresses, archetype IDs or World references.
#[derive(Clone)]
pub struct RenderScene {
    pub static_frame: StaticFrame,
    pub transient: RenderColumns,
    pub batches: Vec<RenderBatch>,
    pub instance_count: usize,
    pub lights: Vec<GpuLight>,
    pub secondary_lights: Vec<GpuLight>,
    pub light_entities: Vec<EntityId>,
    /// Proposal data. Never use old visibility as the shading result.
    pub light_history: Vec<GpuLightHistory>,
    /// Resident candidates and number rejected by the finite GPU light budget.
    pub light_load: [u32; 2],
    pub primary_shadow_light_idx: u32,
    pub skin_matrices: Vec<Mat4>,
}

/// The skin bound is independent of the frame's palette length. Calculate it
/// once when the page becomes immutable, then compare in O(1) per shared page.
#[derive(Clone, Debug)]
pub struct SharedRenderPage {
    columns: Arc<RenderColumns>,
    skin_end: u64,
}

fn skin_end(skins: &[RenderSkin]) -> u64 {
    skins
        .iter()
        .filter(|skin| skin.count != 0)
        .map(|skin| {
            let previous = if skin.previous == u32::MAX {
                skin.offset
            } else {
                skin.previous
            };
            u64::from(skin.offset.max(previous)) + u64::from(skin.count)
        })
        .max()
        .unwrap_or(0)
}

impl SharedRenderPage {
    pub fn new(columns: RenderColumns) -> Self {
        Self {
            skin_end: skin_end(&columns.skins),
            columns: Arc::new(columns),
        }
    }

    /// Recover the old allocation for a replacement after detaching the page.
    pub fn into_columns(self) -> Arc<RenderColumns> {
        self.columns
    }
}

impl Deref for SharedRenderPage {
    type Target = RenderColumns;

    fn deref(&self) -> &Self::Target {
        &self.columns
    }
}

#[derive(Clone, Debug)]
pub enum RenderBatch {
    Shared(SharedRenderPage),
    Transient(std::ops::Range<usize>),
}

pub enum RenderBatchRef<'a> {
    Shared(&'a Arc<RenderColumns>),
    Transient(&'a RenderColumns, std::ops::Range<usize>),
}

impl<'a> RenderBatchRef<'a> {
    fn rows(self) -> (&'a RenderColumns, std::ops::Range<usize>) {
        match self {
            Self::Shared(page) => (page, 0..page.len()),
            Self::Transient(columns, range) => (columns, range),
        }
    }
}

impl RenderScene {
    /// All GPU input rows, including blocks without entity handles.
    pub fn instance_count(&self) -> usize {
        self.instance_count + self.static_frame.row_count
    }

    pub fn entity_instance_count(&self) -> usize {
        self.instance_count
    }

    pub fn batch_refs(&self) -> impl Iterator<Item = RenderBatchRef<'_>> {
        self.batches.iter().map(|b| match b {
            RenderBatch::Shared(p) => RenderBatchRef::Shared(&p.columns),
            RenderBatch::Transient(r) => RenderBatchRef::Transient(&self.transient, r.clone()),
        })
    }

    pub fn instance_batches(&self) -> impl Iterator<Item = RenderView<'_>> {
        self.batch_refs().map(|batch| {
            let (columns, range) = batch.rows();
            columns.view(range)
        })
    }

    /// Entity-backed instances only. Static blocks are in the static frame.
    pub fn instances(&self) -> impl Iterator<Item = RenderItem<'_>> {
        self.batch_refs().flat_map(|batch| {
            let (columns, range) = batch.rows();
            range.map(move |i| columns.item(i))
        })
    }

    fn validate(&self) -> Result<()> {
        let lights = self.lights.len();
        let capacity = crate::layout::MAX_LIGHTS as usize;
        ensure!(
            lights <= capacity && self.secondary_lights.len() <= capacity,
            "light budget exceeded"
        );
        ensure!(
            self.light_entities.len() == lights && self.light_history.len() == lights,
            "mismatched light columns"
        );
        ensure!(
            self.primary_shadow_light_idx == u32::MAX
                || (self.primary_shadow_light_idx as usize) < lights,
            "invalid primary shadow light"
        );
        let frame = &self.static_frame;
        ensure!(
            frame.prewarm.len() == frame.prewarm_sizing.len(),
            "mismatched prewarm requests"
        );
        for edge in [&frame.overlap, &frame.boundary].into_iter().flatten() {
            ensure!(
                edge.incoming
                    .iter()
                    .all(|&(slot, _)| slot < frame.pages.len()),
                "invalid incoming HLOD page"
            );
        }
        let static_rows = frame
            .pages
            .iter()
            .chain(&frame.fast_geo_pages)
            .try_fold(0usize, |n, p| n.checked_add(p.rows.len()))
            .context("static row count overflow")?;
        ensure!(static_rows == frame.row_count, "static row count mismatch");
        self.validate_batches()?;
        self.instance_count
            .checked_add(static_rows)
            .context("render row count overflow")?;
        Ok(())
    }

    fn validate_batches(&self) -> Result<()> {
        self.transient.validate_lengths(false)?;
        let mut required = skin_end(&self.transient.skins);
        let mut end = 0;
        let mut rows = 0usize;
        for (batch, data) in self.batches.iter().enumerate() {
            let count = match data {
                RenderBatch::Shared(page) => {
                    page.validate_lengths(true)
                        .with_context(|| format!("shared batch {batch}"))?;
                    required = required.max(page.skin_end);
                    page.len()
                }
                RenderBatch::Transient(range) => {
                    ensure!(
                        range.start == end && range.end >= end && range.end <= self.transient.len(),
                        "invalid transient batch {batch} range {range:?} at row {end}"
                    );
                    end = range.end;
                    range.len()
                }
            };
            rows = rows
                .checked_add(count)
                .context("entity row count overflow")?;
        }
        ensure!(
            end == self.transient.len() && rows == self.instance_count,
            "uncovered transient rows or instance count mismatch"
        );
        ensure!(
            required <= self.skin_matrices.len() as u64,
            "skin range requires {required} matrices, found {}",
            self.skin_matrices.len()
        );
        Ok(())
    }
}

impl RenderColumns {
    fn validate_lengths(&self, shared: bool) -> Result<()> {
        let n = self.len();
        ensure!(
            self.geometry.len() == n
                && self.surfaces.len() == n
                && self.transforms.len() == n
                && self.bounds.len() == n
                && self.skins.len() == n
                && self.history.len() == if shared { 0 } else { n },
            "render column lengths or motion storage inconsistent for {n} rows"
        );
        Ok(())
    }
}

/// CPU storage returned only after the render thread has finished reading
/// the immutable snapshot. No GPU resource or simulation reference is retained.
#[derive(Default)]
pub struct SnapshotBuffers {
    pub items: RenderColumns,
    pub skin: Vec<Mat4>,
    pub skin_frame: Option<u64>,
    pub batches: Vec<RenderBatch>,
    pub lights: Vec<GpuLight>,
    pub secondary_lights: Vec<GpuLight>,
    pub light_entities: Vec<EntityId>,
    pub light_history: Vec<GpuLightHistory>,
}

impl SnapshotBuffers {
    /// Retained CPU vector capacity after page leases have been released.
    /// Shared geometry, extension payloads and device allocations are excluded.
    pub fn capacity_bytes(&self) -> usize {
        fn bytes<T>(v: &Vec<T>) -> usize {
            v.capacity() * std::mem::size_of::<T>()
        }
        bytes(&self.items.entities)
            + bytes(&self.items.geometry)
            + bytes(&self.items.surfaces)
            + bytes(&self.items.transforms)
            + bytes(&self.items.bounds)
            + bytes(&self.items.skins)
            + bytes(&self.items.history)
            + bytes(&self.skin)
            + bytes(&self.batches)
            + bytes(&self.lights)
            + bytes(&self.secondary_lights)
            + bytes(&self.light_entities)
            + bytes(&self.light_history)
    }
}

impl RenderSnapshot {
    pub fn into_buffers(self) -> SnapshotBuffers {
        // Release page references now, even when the buffer pool stays idle.
        let mut scene = self.0.scene;
        scene.batches.clear();
        SnapshotBuffers {
            items: scene.transient,
            skin: scene.skin_matrices,
            skin_frame: Some(self.0.time.frame_id),
            batches: scene.batches,
            lights: scene.lights,
            secondary_lights: scene.secondary_lights,
            light_entities: scene.light_entities,
            light_history: scene.light_history,
        }
    }
}
