//! Diagnostics are materialized only for an explicitly requested frame.
use super::plan::GpuPlan;
use super::*;
use engine_core::system_graph::GraphNode;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct RenderGraphCapture {
    pub frame_index: u64,
    pub systems: GraphSnapshot,
    pub gpu: GraphSnapshot,
    pub batches: Vec<QueueBatch>,
}

#[derive(Debug, Serialize)]
pub struct QueueBatch {
    pub queue: String,
    pub members: Vec<usize>,
    pub waits: Vec<(usize, String)>,
    pub signal: bool,
}

impl GpuSystem {
    fn describe(&self, images: &[ImageStateTrack], skipped: bool) -> GraphNode {
        let op = match self.kind {
            GpuCommand::Acceleration(_) => "Acceleration",
            GpuCommand::RayQuery { .. } => "RayQuery",
            GpuCommand::GraphicsSecondary { .. } => "Draw",
            GpuCommand::Compute { .. } => "Dispatch",
            GpuCommand::ComputeIndirect { .. } => "DispatchIndirect",
            GpuCommand::CopyImageToBuffer { .. } => "Readback",
            GpuCommand::FillBuffer { .. } => "Fill",
            GpuCommand::CopyBuffer { .. } => "Copy",
        };
        let mut node = GraphNode {
            name: self.name.into(),
            group: self.group.into(),
            skipped,
            detail: format!(
                "{op} · {:?}{}{}",
                self.queue,
                if self.pinned { " · pinned" } else { "" },
                if skipped { " · unused" } else { "" }
            ),
            ..Default::default()
        };
        let mut access = |key: String, write: bool, read: bool| {
            if read && !node.reads.contains(&key) {
                node.reads.push(key.clone());
            }
            if write && !node.writes.contains(&key) {
                node.writes.push(key);
            }
        };
        match self.kind {
            GpuCommand::Acceleration(_) => access("Acceleration structures".into(), true, false),
            GpuCommand::RayQuery { .. } => access("Acceleration structures".into(), false, true),
            _ => {}
        }
        for &a in &self.image_accesses {
            let (lo, hi) = a.resolved_mip_range(images[a.id.0 as usize].res.mip_levels);
            for mip in lo..hi {
                access(
                    format!("Image {} mip {mip}", a.id.0),
                    a.usage.is_write(),
                    !a.usage.is_write() || a.usage == RdgUsage::ComputeStorageReadWrite,
                );
            }
        }
        for &(id, usage) in &self.buffer_accesses {
            let read = !usage.is_write()
                || !matches!(
                    usage,
                    RdgBufferUsage::ComputeStorageWrite | RdgBufferUsage::TransferDst
                );
            access(format!("Buffer {}", id.0), usage.is_write(), read);
        }
        node
    }
}

impl GpuPlan {
    pub(super) fn describe(
        &self,
        frame_index: u64,
        systems: GraphSnapshot,
        images: &[ImageStateTrack],
    ) -> RenderGraphCapture {
        let mut gpu = GraphSnapshot::default();
        gpu.nodes
            .extend(self.systems.iter().map(|s| s.describe(images, false)));
        gpu.nodes
            .extend(self.culled.iter().map(|s| s.describe(images, true)));
        for to in 0..self.systems.len() {
            for &from in self.dependencies.predecessors(to) {
                let a = &gpu.nodes[from];
                let b = &gpu.nodes[to];
                let mut labels = Vec::new();
                for (src, dst, hazard) in [
                    (&a.writes, &b.reads, "RAW"),
                    (&a.reads, &b.writes, "WAR"),
                    (&a.writes, &b.writes, "WAW"),
                ] {
                    for id in src.iter().filter(|id| dst.contains(id)) {
                        labels.push(format!("{hazard} {id}"));
                    }
                }
                if labels.is_empty() {
                    labels.push("Alias".into());
                }
                gpu.link(from, to, labels.join(", "));
            }
        }
        gpu.recompute_levels()
            .expect("GPU systems are in resource version order");
        let batches = self
            .batches
            .iter()
            .enumerate()
            .map(|(index, batch)| {
                let queue = format!("{:?}", batch.queue);
                for &i in &batch.pass_indices {
                    gpu.nodes[i].batch = Some(index);
                    gpu.nodes[i].queue.clone_from(&queue);
                }
                QueueBatch {
                    queue,
                    members: batch.pass_indices.clone(),
                    waits: batch
                        .wait_batches
                        .iter()
                        .map(|(id, stages)| (*id, format!("{stages:?}")))
                        .collect(),
                    signal: batch.needs_signal,
                }
            })
            .collect();
        RenderGraphCapture {
            frame_index,
            systems,
            gpu,
            batches,
        }
    }
}
