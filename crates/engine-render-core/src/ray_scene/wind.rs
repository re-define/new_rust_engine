//! Share deformed BLAS by geometry and uploaded pose, independently of
//! raster page selection.
//!
//! Read-only asset geometry (`SharedWindAsset`: NV cluster templates, UINT8
//! indices, bind vertices, and surface topology/attributes) is compiled ONCE
//! per `AssetId` and shared across all poses and all flight slots. Each flight
//! slot owns only mutable per-pose deformed vertex output and instantiated
//! CLAS/BLAS storage inside a monotonic capacity bucket (`1, 2, 4, 8, 16`).
use super::surfaces::{Header, build_topology_buffer};
use super::*;
use std::collections::BTreeMap;

const INNER: f32 = 14.;
pub(super) const OUTER: f32 = 22.;
const POSES: usize = 16;
const TRIANGLES: usize = 600_000;
const IDLE_RETAIN_EPOCHS: u64 = 90;
type Key = (AssetId, u32);

struct Request {
    key: Key,
    depth: f32,
    count: u32,
    previous: u32,
    mesh: Arc<MeshAsset>,
}

#[derive(Default)]
pub(super) struct Requests {
    entries: HashMap<Key, (f32, u32, u32)>,
}

impl Requests {
    pub fn observe(&mut self, id: AssetId, offset: u32, previous: u32, count: u32, distance: f32) {
        if count == 0 || offset == u32::MAX || !distance.is_finite() || distance >= OUTER {
            return;
        }
        let e = self
            .entries
            .entry((id, offset))
            .or_insert((distance, count, previous));
        e.0 = e.0.min(distance);
    }

    fn select(
        self,
        assets: &AssetRegistry,
        history: &mut HashSet<Key>,
    ) -> BTreeMap<AssetId, Vec<Request>> {
        // The material primitives of one plant share a phase. Move these
        // together so the crown does not separate from its trunk.
        let mut groups = BTreeMap::<u32, Vec<Request>>::new();
        for (key, (depth, count, previous)) in self.entries {
            let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(key.0)) else {
                continue;
            };
            if mesh.joints.len() != mesh.positions.len()
                || mesh.weights.len() != mesh.positions.len()
                || mesh.indices.is_empty()
            {
                continue;
            }
            groups.entry(key.1).or_default().push(Request {
                key,
                depth,
                count,
                previous,
                mesh,
            });
        }
        let mut ordered = groups
            .into_iter()
            .map(|(off, items)| {
                let d = items.iter().map(|r| r.depth).fold(OUTER, f32::min);
                let priority = if items.iter().any(|r| history.contains(&r.key)) {
                    d - 2.
                } else {
                    d
                };
                (priority, off, d, items)
            })
            .collect::<Vec<_>>();
        ordered.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        history.clear();
        let mut chosen = BTreeMap::<AssetId, Vec<Request>>::new();
        let mut budget = TRIANGLES;
        for (_, _, depth, group) in ordered {
            let cost = group
                .iter()
                .map(|r| r.mesh.indices.len() / 3)
                .sum::<usize>();
            if cost > budget || group.len() + history.len() > POSES {
                continue;
            }
            budget -= cost;
            for mut r in group {
                r.depth = depth;
                history.insert(r.key);
                chosen.entry(r.key.0).or_default().push(r);
            }
        }
        chosen
    }
}

fn strength(depth: f32) -> f32 {
    let u = ((OUTER - depth) / (OUTER - INNER)).clamp(0., 1.);
    u * u * (3. - 2. * u)
}

/// Monotonic per-asset slot capacity bucket (`1, 2, 4, 8, 16`) preventing rebuild churn
/// when the number of active poses for one asset oscillates across frames.
#[inline]
fn capacity_bucket(needed: usize) -> usize {
    if needed <= 2 {
        needed.max(1)
    } else {
        needed.next_power_of_two().min(POSES).max(needed)
    }
}

/// Immutable per-`AssetId` wind deformation template shared across all active poses
/// and across all flight slots (`slots[0..MAX_FRAMES_IN_FLIGHT]`).
pub(super) struct SharedWindAsset {
    nv: SharedClusterTemplate,
    bind: GpuBuffer,
    topology: GpuBuffer,
    pose_stride_bytes: u64,
}

impl SharedWindAsset {
    fn compile(
        d: &Arc<VulkanDevice>,
        slot_resources: &mut BuildResources,
        scratch_pool: &mut SharedScratchPool,
        mesh: &MeshAsset,
        template: &ClusterTemplate,
    ) -> Result<(Self, AccelerationBuild)> {
        use engine_rhi_vulkan::MemoryLocation::*;
        let verts = template.vertices.len();
        let mut positions = Vec::with_capacity(verts);
        let mut bind_verts = Vec::with_capacity(verts);
        let mut attributes = Vec::with_capacity(verts);
        for &v in &template.vertices {
            let i = v as usize;
            let pos = mesh.positions[i];
            let normal = engine_assets::pack_oct_normal_snorm16x2(
                mesh.normals.get(i).copied().unwrap_or([0., 1., 0.]),
            );
            positions.push(pos);
            bind_verts.push(BindVertex {
                position: pos,
                skin: engine_assets::pack_skin_vertex(mesh.joints[i], mesh.weights[i]),
                actor: 0,
                normal,
            });
            attributes.push(super::surfaces::Attribute::new(
                normal,
                mesh.uvs.get(i).copied().unwrap_or_default(),
            ));
        }

        let (nv, compile_cmd) = SharedClusterTemplate::compile(
            d,
            slot_resources,
            scratch_pool,
            template.ranges(),
            &positions,
            template.indices(),
        )?;

        let bind_bytes = bytemuck::cast_slice(&bind_verts);
        let mut bind = GpuBuffer::new(
            d.clone(),
            engine_rhi_vulkan::MemoryClass::RayTracing,
            "SharedAssetBindVertices",
            bind_bytes.len() as u64,
            BufferUsage::STORAGE_BUFFER,
            CpuToGpu,
        )?;
        bind.write_mapped(0, bind_bytes)?;

        let topology = build_topology_buffer(d, template.ranges(), &attributes)?;
        // Per-pose output layout: float3 pos[V] (12*V), uint oct_n[V] (4*V), float3 delta[V] (12*V).
        let pose_stride_bytes = (u64::from(nv.vertex_count) * 28).next_multiple_of(16);

        Ok((
            Self {
                nv,
                bind,
                topology,
                pose_stride_bytes,
            },
            compile_cmd,
        ))
    }

    fn declare(
        &self,
        frame: &mut engine_rhi_vulkan::ResourceFrame,
        site: engine_rhi_vulkan::ResourceSite,
        compiled_this_frame: bool,
    ) -> Result<()> {
        self.nv.declare(frame, site, compiled_this_frame)?;
        frame.buffer(self.bind.handle, site, false)?;
        frame.buffer(self.topology.handle, site, false)
    }
}

/// Per-slot mutable deformation and CLAS+BLAS buffers for one asset capacity bucket.
struct WindSlotBatch {
    shared: Arc<SharedWindAsset>,
    positions: GpuBuffer,
    /// Packed `[actors: [u32; 4] * capacity | headers: Header * capacity]` in one CpuToGpu buffer.
    pose_meta: GpuBuffer,
    headers_offset: u64,
    instances: SharedClusterInstances,
    capacity: usize,
    used: u64,
    triangles: usize,
}

impl WindSlotBatch {
    fn new(
        d: &Arc<VulkanDevice>,
        shared: Arc<SharedWindAsset>,
        capacity: usize,
        per_pose_tris: usize,
        epoch: u64,
    ) -> Result<Self> {
        use engine_rhi_vulkan::MemoryLocation::*;
        let positions = GpuBuffer::new(
            d.clone(),
            engine_rhi_vulkan::MemoryClass::RayTracing,
            "SharedWindSkinnedVertices",
            shared.pose_stride_bytes * capacity as u64,
            BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            GpuOnly,
        )?;
        let actors_bytes = capacity * 16;
        let headers_offset = (actors_bytes as u64).next_multiple_of(16);
        let headers_bytes = capacity * size_of::<Header>();
        let mut pose_meta = GpuBuffer::new(
            d.clone(),
            engine_rhi_vulkan::MemoryClass::RayTracing,
            "SharedWindPoseMeta",
            headers_offset + headers_bytes as u64,
            BufferUsage::STORAGE_BUFFER,
            CpuToGpu,
        )?;

        let mut headers = Vec::with_capacity(capacity);
        let v_bytes_12 = u64::from(shared.nv.vertex_count) * 12;
        for pose in 0..capacity {
            let pos_addr = positions.device_address + pose as u64 * shared.pose_stride_bytes;
            headers.push(Header {
                indices: shared.nv.indices.device_address,
                positions: pos_addr,
                dynamic_normals: pos_addr + v_bytes_12,
                topology: shared.topology.device_address,
                clusters: shared.nv.cluster_count,
                vertices: shared.nv.vertex_count,
                _pad: [0; 2],
            });
        }
        pose_meta.write_mapped(headers_offset as usize, bytemuck::cast_slice(&headers))?;

        let instances = shared.nv.instantiate(
            d,
            capacity,
            positions.device_address,
            shared.pose_stride_bytes,
        )?;

        Ok(Self {
            shared,
            positions,
            pose_meta,
            headers_offset,
            instances,
            capacity,
            used: epoch,
            triangles: per_pose_tris * capacity,
        })
    }

    #[inline]
    fn header_address(&self, pose: usize) -> u64 {
        self.pose_meta.device_address + self.headers_offset + (pose * size_of::<Header>()) as u64
    }

    /// Record only the per-asset vertex deformation shader and resource declarations;
    /// CLAS instantiation and BLAS build are batched across ALL active wind assets at once!
    fn record_vertices(
        &mut self,
        rdg: &mut GpuSystemGraph,
        poses: &[Pose<'_>],
        (pipeline, matrices): (PipelineHandle, u64),
        compiled_this_frame: bool,
        reads: &mut Vec<BufferHandle>,
    ) -> Result<crate::RdgBufferId> {
        let active_poses = poses.len() as u32;
        let mut ranges = Vec::with_capacity(poses.len());
        for pose in poses {
            ranges.push([
                pose.range[0],
                pose.range[1],
                pose.strength.to_bits(),
                pose.previous,
            ]);
        }
        self.pose_meta
            .write_mapped(0, bytemuck::cast_slice(&ranges))?;

        let vertex_count = self.shared.nv.vertex_count;
        let total_verts = vertex_count * active_poses;
        let out = rdg.track_buffer(self.positions.handle);
        let pc = SkinPush {
            input: self.shared.bind.device_address,
            actors: self.pose_meta.device_address,
            matrices,
            output: self.positions.device_address,
            count: total_verts,
            vertex_count,
            pose_stride: self.shared.pose_stride_bytes as u32,
            _pad: 0,
        };
        let groups = total_verts.div_ceil(128);
        rdg.add_system(
            "MegaGeometryWindVertices",
            RdgQueue::AsyncCompute,
            vec![],
            vec![(out, RdgBufferUsage::ComputeStorageWrite)],
            GpuCommand::compute(
                pipeline,
                &pc,
                [groups.min(65535), groups.div_ceil(65535), 1],
            ),
            false,
        );

        if let Some(frame) = rdg.resources_mut().and_then(|r| {
            r.as_any_mut()
                .downcast_mut::<engine_rhi_vulkan::ResourceFrame>()
        }) {
            let site =
                engine_rhi_vulkan::ResourceSite::new("RayScene", "SharedWindClusters", "Graphics");
            frame.device_address(matrices, 1, site, false)?;
            self.shared.declare(frame, site, compiled_this_frame)?;
            frame.buffer(self.pose_meta.handle, site, false)?;
            frame.buffer(self.positions.handle, site, true)?;
            self.instances.declare(frame, site)?;
        }
        reads.push(self.pose_meta.handle);
        reads.push(self.shared.topology.handle);
        reads.push(self.shared.nv.indices.handle);
        reads.push(self.positions.handle);
        Ok(out)
    }
}

#[derive(Default)]
pub(super) struct Pool {
    batches: HashMap<AssetId, WindSlotBatch>,
}

impl Pool {
    pub fn retire(
        &mut self,
        dirty: impl Fn(AssetId) -> bool,
        retire: u64,
        deferred: &engine_rhi_vulkan::DeferredDeletionQueue,
    ) {
        for (_, cached) in self.batches.extract_if(|&id, _| dirty(id)) {
            deferred.push(retire, cached);
        }
    }

    pub fn record(
        &mut self,
        ctx: Context<'_>,
        requests: Requests,
        history: &mut HashSet<Key>,
    ) -> Result<HashMap<Key, Blas>> {
        let Context {
            device,
            graph,
            assets,
            input,
            templates,
            shared_assets,
            slot_resources,
            scratch_pool,
            epoch,
            reads,
            stats,
        } = ctx;
        let candidates = requests.select(assets, history);
        let mut result = HashMap::with_capacity(history.len());
        let mut active_assets: Vec<(AssetId, u32)> = Vec::with_capacity(candidates.len());
        let mut pos_inputs: Vec<(crate::RdgBufferId, RdgBufferUsage)> =
            Vec::with_capacity(candidates.len());

        for (asset_id, mut items) in candidates {
            if items.is_empty() {
                continue;
            }
            items.sort_unstable_by_key(|r| r.key.1);
            let needed = items.len();
            let mesh = &items[0].mesh;
            let per_pose_tris = mesh.indices.len() / 3;

            // Compile read-only asset template + NV templates ONCE per AssetId across all slots.
            let mut compiled_this_frame = false;
            let shared = if let Some(existing) = shared_assets.get(&asset_id) {
                Arc::clone(existing)
            } else {
                let tpl = cached_template(templates, asset_id, mesh, input.dir)?;
                let (built, compile_cmd) =
                    SharedWindAsset::compile(device, slot_resources, scratch_pool, mesh, &tpl)?;
                graph.add_system(
                    "MegaGeometryCompileWindTemplates",
                    RdgQueue::AsyncCompute,
                    vec![],
                    vec![],
                    GpuCommand::acceleration(compile_cmd),
                    true,
                );
                compiled_this_frame = true;
                let shared = Arc::new(built);
                shared_assets.insert(asset_id, Arc::clone(&shared));
                shared
            };

            let cold = self
                .batches
                .get(&asset_id)
                .is_none_or(|cached| cached.capacity < needed);
            let capacity = if cold {
                capacity_bucket(needed)
            } else {
                self.batches[&asset_id].capacity
            };

            let mut poses = Vec::with_capacity(needed);
            for r in &items {
                poses.push(Pose {
                    id: r.key.0,
                    mesh: &r.mesh,
                    range: [r.key.1, r.count],
                    previous: r.previous,
                    strength: strength(r.depth),
                });
            }

            if cold {
                let batch = WindSlotBatch::new(device, shared, capacity, per_pose_tris, epoch)?;
                self.batches.insert(asset_id, batch);
                stats[3] += 1;
            }
            let cached = self.batches.get_mut(&asset_id).unwrap();
            cached.used = epoch;
            stats[0] += needed as u32;
            stats[1] += (per_pose_tris * needed) as u32;
            let out_buf =
                cached.record_vertices(graph, &poses, input.skin, compiled_this_frame, reads)?;
            pos_inputs.push((out_buf, RdgBufferUsage::AccelerationInput));
            active_assets.push((asset_id, needed as u32));
            for (i, r) in items.iter().enumerate() {
                result.insert(
                    r.key,
                    Blas {
                        address: cached.instances.bottom_addresses[i],
                        data: cached.header_address(i),
                    },
                );
            }
        }

        // Batch ALL active wind assets into ONE CLAS instantiation + ONE BLAS build!
        if !active_assets.is_empty() {
            let batch_items: Vec<(&SharedClusterInstances, u32)> = active_assets
                .iter()
                .map(|&(id, count)| (&self.batches[&id].instances, count))
                .collect();
            let [inst_cmd, blas_cmd] = SharedClusterInstances::batch_commands(
                device,
                slot_resources,
                scratch_pool,
                &batch_items,
            )?;
            graph.add_system(
                "MegaGeometryInstantiateWindCLAS",
                RdgQueue::AsyncCompute,
                vec![],
                pos_inputs,
                GpuCommand::acceleration(inst_cmd),
                true,
            );
            graph.add_system(
                "MegaGeometryBuildWindBLAS",
                RdgQueue::AsyncCompute,
                vec![],
                vec![],
                GpuCommand::acceleration(blas_cmd),
                true,
            );
        }

        // The slot has already retired. Keep per-asset allocations warm while
        // both a time and a memory bound hold, evicting LRU idle assets first.
        let triangle_limit = TRIANGLES * 2;
        let mut capacity_tris = self.batches.values().map(|b| b.triangles).sum::<usize>();
        if capacity_tris > triangle_limit {
            let mut order = self
                .batches
                .iter()
                .filter(|(_, b)| b.used != epoch)
                .map(|(&id, b)| (b.used, id))
                .collect::<Vec<_>>();
            order.sort_unstable();
            for (_, id) in order {
                if capacity_tris <= triangle_limit {
                    break;
                }
                capacity_tris -= self.batches.remove(&id).unwrap().triangles;
            }
        }
        self.batches
            .retain(|_, b| epoch.saturating_sub(b.used) < IDLE_RETAIN_EPOCHS);
        Ok(result)
    }
}

pub(super) struct Context<'a> {
    pub device: &'a Arc<VulkanDevice>,
    pub graph: &'a mut GpuSystemGraph,
    pub assets: &'a AssetRegistry,
    pub input: &'a RayInput<'a>,
    pub templates: &'a mut HashMap<AssetId, Arc<ClusterTemplate>>,
    pub shared_assets: &'a mut HashMap<AssetId, Arc<SharedWindAsset>>,
    pub slot_resources: &'a mut BuildResources,
    pub scratch_pool: &'a mut SharedScratchPool,
    pub epoch: u64,
    pub reads: &'a mut Vec<BufferHandle>,
    pub stats: &'a mut [u32; 4],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capacity_buckets_grow_monotonically_without_thrashing() {
        assert_eq!(capacity_bucket(1), 1);
        assert_eq!(capacity_bucket(2), 2);
        assert_eq!(capacity_bucket(3), 4);
        assert_eq!(capacity_bucket(4), 4);
        assert_eq!(capacity_bucket(5), 8);
        assert_eq!(capacity_bucket(8), 8);
        assert_eq!(capacity_bucket(9), 16);
        assert_eq!(capacity_bucket(16), 16);
    }
}
