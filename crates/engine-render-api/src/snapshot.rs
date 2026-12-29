//! Pure, immutable `RenderSnapshot` data contracts crossing Game Thread -> Render Thread.
//!
//! Zero Vulkan, zero RDG execution handles, and zero ECS/World references.

use crate::abi::{CameraSnapshot, GpuLight};
use crate::extractor::SnapshotExtensions;
use bytemuck::{Pod, Zeroable};
use engine_assets::StaticFrame;
use engine_core::{EntityId, time::FrameTime};
use glam::Mat4;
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

/// Completely immutable, zero-entity-pointer RenderSnapshot handed from Game Thread -> Render Thread.
#[derive(Clone)]
pub struct RenderSnapshot {
    pub time: FrameTime,
    pub camera: CameraSnapshot,
    pub prev_view_proj: Mat4,
    pub selected_entity: Option<EntityId>,
    pub scene: RenderScene,
    /// Extensible typed immutable frame packets populated by registered `WorldExtractor`s.
    pub extensions: SnapshotExtensions,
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

#[derive(Clone, Debug)]
pub enum RenderBatch {
    Shared(Arc<RenderColumns>),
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
            RenderBatch::Shared(p) => RenderBatchRef::Shared(p),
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

impl RenderSnapshot {
    pub fn into_buffers(mut self) -> SnapshotBuffers {
        // Release page references now, even when the buffer pool stays idle.
        self.scene.batches.clear();
        SnapshotBuffers {
            items: self.scene.transient,
            skin: self.scene.skin_matrices,
            skin_frame: Some(self.time.frame_id),
            batches: self.scene.batches,
            lights: self.scene.lights,
            secondary_lights: self.scene.secondary_lights,
            light_entities: self.scene.light_entities,
            light_history: self.scene.light_history,
        }
    }
}
