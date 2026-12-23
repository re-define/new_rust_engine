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
    fn describe(&self, images: &[ImageStateTrack], capture: &Capture, skipped: bool) -> GraphNode {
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
        for &a in &self.image_accesses {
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
        for br in &self.buffer_accesses {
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
        gantt: &[RdgGanttBar],
    ) -> RenderGraphCapture {
        let mut gpu = GraphSnapshot::default();
        gpu.nodes.extend(
            self.systems
                .iter()
                .map(|s| s.describe(images, &capture, false)),
        );
        gpu.nodes.extend(
            self.culled
                .iter()
                .map(|s| s.describe(images, &capture, true)),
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

impl GpuSystemGraph {
    /// Resolve diagnostic names only when capturing a frame.
    pub(crate) fn label_resources(
        &mut self,
        board: &crate::RenderBlackboard,
        scene: &crate::GpuSceneCache,
        slot: usize,
    ) {
        let targets = &scene.targets;
        let frame = &scene.frame_bufs[slot];
        macro_rules! images { ($($name:ident),*) => {$(self.name_image(board.$name,stringify!($name));)*} }
        macro_rules! buffers { ($obj:ident,$($name:ident),*) => {$(self.name_buffer($obj.$name.handle,stringify!($name));)*} }
        images!(
            gbuf_albedo,
            gbuf_normal,
            depth_reverse_z,
            motion_vectors,
            shadow_mask,
            gtao_raw,
            gtao_filtered,
            raw_direct,
            raw_indirect,
            resolved_lighting,
            reflections,
            vol_fog_raw,
            vol_fog_integrated,
            hdr_color,
            bloom_pyramid,
            taa_history_prev,
            taa_history_next,
            ldr_output
        );
        buffers!(
            targets,
            readback_rgba8,
            vis64_buf,
            shading_mask_buf,
            mat_pixel_list_buf,
            hiz_pyramid_buf
        );
        buffers!(
            scene,
            mesh_table_buf,
            assembly_transforms_buf,
            instances_gpu_buf,
            material_table_buf
        );
        buffers!(
            frame,
            camera_buf,
            dirty_patches_buf,
            prev_models_buf,
            skins_gpu_buf,
            lights_buf,
            light_grid_buf,
            world_lights,
            world_light_grid,
            world_surface_buf,
            cluster_args_buf,
            bvh_nodes_a_buf,
            bvh_nodes_b_buf,
            bvh_deferred_buf,
            cluster_candidates_buf,
            cluster_deferred_buf,
            cluster_vis_pass1_buf,
            cluster_vis_pass2_buf,
            cluster_soft_tri_pass1_buf,
            cluster_soft_tri_pass2_buf,
            brick_vis_unsorted_buf,
            brick_vis_pass1_buf,
            brick_vis_pass2_buf,
            brick_soft_unsorted_buf,
            brick_soft_pass1_buf,
            brick_soft_pass2_buf,
            brick_depth_buckets_buf,
            deferred_occ_buf,
            visible_main_buf,
            visible_pass2_buf,
            indirect_template_buf,
            indirect_main_buf,
            indirect_pass2_buf,
            indirect_near_buf,
            indirect_far_buf,
            vis_frame_buf,
            vsm_frame_buf,
            atmosphere_buf,
            feedback_buf,
            feedback_readback_buf
        );
        for (&name, buf) in targets.compute_buffers.lock().unwrap().iter() {
            self.name_buffer(buf.handle, name);
        }
        if let Some(buf) = &targets.readback_visibility {
            self.name_buffer(buf.handle, "visibility_readback");
        }
    }
}
