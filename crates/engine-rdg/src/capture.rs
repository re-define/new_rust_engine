//! Diagnostics are materialized only for an explicitly requested frame.
//! Exports full GPU DAG, queue batches, and 2D Transient Heap Gantt bars.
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
    pub transient_gantt: Vec<RdgGanttBar>,
}

#[derive(Debug, Serialize)]
pub struct QueueBatch {
    pub queue: String,
    pub members: Vec<usize>,
    pub waits: Vec<(usize, String)>,
    pub signal: bool,
}

pub(super) struct Capture {
    pub systems: GraphSnapshot,
    images: HashMap<RdgImageId, &'static str>,
    buffers: HashMap<RdgBufferId, &'static str>,
}
impl Capture {
    pub fn new(systems: GraphSnapshot) -> Self {
        Self {
            systems,
            images: HashMap::new(),
            buffers: HashMap::new(),
        }
    }
}

impl GpuSystemGraph {
    pub fn name_buffer(&mut self, handle: BufferHandle, label: &'static str) {
        if let Some(&id) = self.buffer_lookup.get(&handle) {
            self.buffers[id.0 as usize].label = Some(label);
            if let Some(capture) = &mut self.capture {
                capture.buffers.insert(id, label);
            }
        }
    }
    pub fn name_image(&mut self, id: RdgImageId, label: &'static str) {
        if let Some(img) = self.images.get_mut(id.0 as usize) {
            img.label = Some(label);
        }
        if let Some(capture) = &mut self.capture {
            capture.images.insert(id, label);
        }
    }
}

impl GpuSystem {
    fn describe(
        &self,
        images: &[ImageStateTrack],
        pass_images: &[RdgImageAccess],
        pass_buffers: &[RdgBufferRange],
        capture: &Capture,
        skipped: bool,
    ) -> GraphNode {
        let op = match self.kind {
            GpuCommand::External(_) => "External",
            GpuCommand::Acceleration(_) => "Acceleration",
            GpuCommand::GraphicsSecondary { .. } => "Draw",
            GpuCommand::Deferred(_) => "Deferred",
            GpuCommand::Dispatch {
                size, reads_tlas, ..
            } => match (size, reads_tlas) {
                (DispatchSize::Groups(_), false) => "Dispatch",
                (DispatchSize::Groups(_), true) => "RayQuery",
                (DispatchSize::Indirect { .. }, false) => "DispatchIndirect",
                (DispatchSize::Indirect { .. }, true) => "RayQueryIndirect",
            },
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
            GpuCommand::Dispatch {
                reads_tlas: true, ..
            } => access("Acceleration structures".into(), false, true),
            _ => {}
        }
        for &a in self.image_slice(pass_images) {
            let img = &images[a.id.0 as usize];
            let (lo, hi) = a.resolved_mip_range(img.res.mip_levels);
            let (llo, lhi) = a.resolved_layer_range(img.res.array_layers);
            for layer in llo..lhi {
                for mip in lo..hi {
                    let key = match capture.images.get(&a.id) {
                        Some(name) if img.res.array_layers > 1 => {
                            format!("{name} [I{}:L{layer}:M{mip}]", a.id.0)
                        }
                        Some(name) => format!("{name} [I{}:{mip}]", a.id.0),
                        None => format!("Image {} L{layer} M{mip}", a.id.0),
                    };
                    access(
                        key,
                        a.usage.is_write(),
                        !a.usage.is_write() || a.usage == RdgUsage::ComputeStorageReadWrite,
                    );
                }
            }
        }
        for br in self.buffer_slice(pass_buffers) {
            let read = !br.usage.is_write()
                || !matches!(
                    br.usage,
                    RdgBufferUsage::ComputeStorageWrite | RdgBufferUsage::TransferDst
                );
            let name = match capture.buffers.get(&br.id) {
                Some(name) => format!("{name} [B{}]", br.id.0),
                None => format!("Buffer {}", br.id.0),
            };
            access(name, br.usage.is_write(), read);
        }
        node
    }
}

impl GpuPlan {
    pub(super) fn describe(
        &self,
        frame_index: u64,
        capture: Capture,
        images: &[ImageStateTrack],
        pass_images: &[RdgImageAccess],
        pass_buffers: &[RdgBufferRange],
        gantt: &[RdgGanttBar],
    ) -> RenderGraphCapture {
        let mut gpu = GraphSnapshot::default();
        gpu.nodes.extend(
            self.systems
                .iter()
                .map(|s| s.describe(images, pass_images, pass_buffers, &capture, false)),
        );
        gpu.nodes.extend(
            self.culled
                .iter()
                .map(|s| s.describe(images, pass_images, pass_buffers, &capture, true)),
        );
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
            systems: capture.systems,
            gpu,
            batches,
            transient_gantt: gantt.to_vec(),
        }
    }
}
