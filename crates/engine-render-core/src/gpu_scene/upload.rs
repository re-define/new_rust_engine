//! Mesh GPU upload (paged `.ndag` + traditional VS/FS), cold CPU compaction, and geometry revision publishing.

use super::*;
use anyhow::{Context, ensure};
use engine_assets::{MeshCpuRetention, PagedDagMetadata, paged_dag_cache_filename};

#[cfg(test)]
mod tests;

type MeshKey = (AssetId, bool, bool);

pub(super) fn mesh_key(
    id: AssetId,
    policy: ClusterGeometryComponent,
    supports_dag: bool,
) -> MeshKey {
    let dag = supports_dag && policy.mode != GeometryMode::Traditional;
    (id, dag, dag && policy.allow_voxel_fallback)
}

/// Source data required when a GPU slot is first allocated or reallocated after eviction.
struct MeshSource {
    mesh: Arc<MeshAsset>,
    backface_cullable: bool,
    count: u32,
    dag: Option<(PagedDagMetadata, bool)>,
}

impl MeshSource {
    fn load(
        key: MeshKey,
        assets: &AssetRegistry,
        cache: Option<&std::path::Path>,
    ) -> Result<Option<Self>> {
        let Some(snapshot) = assets.mesh_snapshot(key.0) else {
            return Ok(None);
        };
        Self::resolve(key, &snapshot, cache)
    }

    fn resolve(
        key: MeshKey,
        snapshot: &engine_assets::MeshSnapshot,
        cache: Option<&std::path::Path>,
    ) -> Result<Option<Self>> {
        let mesh = &snapshot.mesh;
        let (id, dag, voxels) = key;
        let voxel_mesh = is_voxel_dag_mesh(mesh);
        if mesh.is_cpu_geometry_released() {
            // The registry fingerprints the original mesh *before* compaction. Hashing the
            // current empty arrays would identify a different asset.
            ensure!(
                dag && (voxels || !voxel_mesh),
                "mesh {id:?} requires its original CPU data for this geometry policy"
            );
            let record = snapshot
                .recovery
                .as_ref()
                .context("missing compact mesh record")?;
            let hash = record.dag_hash.context("missing compact mesh DAG hash")?;
            let path = cache
                .context("missing compact mesh cache")?
                .join(paged_dag_cache_filename(hash));
            let meta = PagedDagMetadata::load_from_file(&path).with_context(|| {
                format!("cannot reload compact mesh {id:?} from {}", path.display())
            })?;
            return Ok(Some(Self {
                mesh: Arc::clone(mesh),
                backface_cullable: mesh.is_backface_cullable(),
                count: record.cached_triangles * 3,
                dag: Some((meta, true)),
            }));
        }
        if mesh.positions.is_empty() || mesh.indices.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            mesh: Arc::clone(mesh),
            backface_cullable: mesh.is_backface_cullable(),
            count: mesh.indices.len() as u32,
            dag: if dag && is_dag_eligible_mesh(mesh) {
                load_or_bake_paged_dag_metadata(mesh, voxels && voxel_mesh, cache)
            } else {
                None
            },
        }))
    }
}

/// Keep source arrays for memory-only DAGs, traditional draws, and voxel variants.
/// A voxel-only root cannot restore the KHR triangle representation on all devices.
fn can_compact(mesh: &MeshAsset, meta: &PagedDagMetadata) -> bool {
    mesh.cpu_retention() == MeshCpuRetention::ReleaseAfterGpuUpload
        && !mesh.is_cpu_geometry_released()
        && !is_voxel_dag_mesh(mesh)
        && meta.file_path.is_some()
}

impl GpuSceneCache {
    pub(super) fn next_geometry_revision(&mut self) -> u32 {
        self.world.geometry_revision = self.world.geometry_revision.wrapping_add(1);
        self.world.geometry_revision
    }

    pub(super) fn ensure_mesh_uploaded(
        &mut self,
        id: AssetId,
        policy: ClusterGeometryComponent,
        assets: &AssetRegistry,
    ) -> Result<Option<MeshDrawInfo>> {
        let key = mesh_key(id, policy, self.shared.device.supports_mesh_shader);
        if let Some(m) = self.world.meshes.get_mut(&key) {
            m.touched = self.world.frame_stamp;
            return Ok(Some(m.draw_info()));
        }
        let Some(source) = MeshSource::load(key, assets, self.shared.dag_cache_dir.as_deref())?
        else {
            return Ok(None);
        };
        self.upload_mesh_source(key, source).map(Some)
    }

    /// Decode only missing meshes. Publish in the same order as the page walk so slot
    /// allocation, root residency, and fallback decisions remain deterministic.
    pub(super) fn prepare_static_meshes(
        &mut self,
        frame: &engine_assets::StaticFrame,
        assets: &AssetRegistry,
        workers: &engine_jobs::WorkerPool,
    ) -> Result<()> {
        let mut keys = Vec::new();
        let mut seen = HashSet::new();
        for page in frame
            .pages
            .iter()
            .chain(&frame.prewarm)
            .chain(&frame.fast_geo_pages)
        {
            let key = mesh_key(
                page.mesh,
                page.policy,
                self.shared.device.supports_mesh_shader,
            );
            if !self.world.meshes.contains_key(&key) && seen.insert(key) {
                keys.push(key);
            }
        }
        if keys.len() < 2 {
            return Ok(());
        }
        // Bound decoded pages and simultaneous bakes by the existing worker count.
        for batch in keys.chunks_mut(workers.total_slots()) {
            let cache = self.shared.dag_cache_dir.as_deref();
            let sources =
                workers.try_map_mut(batch, |key, _| MeshSource::load(*key, assets, cache))?;
            for (&key, source) in batch.iter().zip(sources) {
                if let Some(source) = source {
                    self.upload_mesh_source(key, source)?;
                }
            }
        }
        Ok(())
    }

    fn upload_mesh_source(&mut self, key: MeshKey, source: MeshSource) -> Result<MeshDrawInfo> {
        let id = key.0;
        ensure!(
            self.world.meshes.len() < Self::MAX_MESHES,
            "mesh table exhausted ({} variants)",
            Self::MAX_MESHES
        );

        let mesh = source.mesh;
        if let Some((meta, hit)) = source.dag
            && let Some(info) = self.try_upload_dag_mesh(
                key,
                &mesh,
                meta,
                hit,
                source.count,
                source.backface_cullable,
            )?
        {
            return Ok(info);
        }

        ensure!(
            !mesh.is_cpu_geometry_released(),
            "insufficient DAG residency capacity for compacted mesh {id:?}"
        );
        self.upload_traditional_mesh(key, &mesh, source.backface_cullable)
    }

    fn try_upload_dag_mesh(
        &mut self,
        key: MeshKey,
        mesh: &Arc<MeshAsset>,
        meta: PagedDagMetadata,
        cache_hit: bool,
        count: u32,
        backface_cullable: bool,
    ) -> Result<Option<MeshDrawInfo>> {
        let id = key.0;
        let release = can_compact(mesh, &meta);
        let bvh_depth = meta.bvh_depth.max(1);
        let Some((runtime_aid, ca_bda)) =
            self.world.geom_streaming.queue_asset(&mesh.name, meta)?
        else {
            return Ok(None);
        };
        if cache_hit {
            self.world.dag_cache_hits += 1;
        } else {
            self.world.dag_cache_misses += 1;
        }
        self.world.dag_assets_baked += 1;
        let retain_base = mesh
            .flags
            .contains(engine_assets::MeshFlags::RETAIN_BASE_BUFFERS);
        let (vertex_buf, index_buf, index_type, v_bda, i_bda, idx_flag) = if retain_base {
            let (vb, ib, itype, v_addr, i_addr, iflag) =
                self.stage_base_vertex_index_buffers(mesh, "DagBaseV", "DagBaseI")?;
            (Some(vb), Some(ib), itype, v_addr, i_addr, iflag)
        } else {
            (None, None, IndexType::Uint32, 0, 0, 0)
        };
        self.world.set_ray_dag(id, Some(runtime_aid));
        if release {
            self.world
                .pending_cold_mesh_release
                .insert(id, Arc::downgrade(mesh));
        }
        let revision = self.next_geometry_revision();
        let mesh_idx = self.next_mesh_index();
        Ok(Some(self.publish_mesh(
            key,
            GpuMeshBuffers {
                touched: self.world.frame_stamp,
                revision,
                vertex_buf,
                skin_buf: None,
                index_buf,
                index_type,
                index_count: count,
                mesh_idx,
                bvh_depth,
                dag_asset_id: Some(runtime_aid),
                backface_cullable,
            },
            GpuMeshTableEntry {
                vertex_bda: v_bda,
                skin_verts_bda: 0,
                index_bda: i_bda,
                cluster_asset_bda: ca_bda,
                mesh_flags: idx_flag,
                index_count: count,
            },
        )))
    }

    fn next_mesh_index(&mut self) -> u32 {
        self.world
            .free_mesh_indices
            .pop()
            .unwrap_or(self.world.meshes.len() as u32)
    }

    /// The slot, draw metadata and GPU table entry are published together on both paths.
    fn publish_mesh(
        &mut self,
        key: MeshKey,
        buffers: GpuMeshBuffers,
        mut entry: GpuMeshTableEntry,
    ) -> MeshDrawInfo {
        let slot = buffers.mesh_idx as usize;
        if buffers.backface_cullable {
            entry.mesh_flags |= MESH_FLAG_BACKFACE_CULLABLE;
        }
        self.world
            .pending_mesh_uploads
            .insert(buffers.mesh_idx, entry);
        if slot >= self.world.mesh_index_info.len() {
            self.world.mesh_index_info.resize(slot + 1, None);
            self.world.mesh_dag_handles.resize(slot + 1, None);
        }
        self.world.mesh_index_info[slot] = buffers
            .index_buf
            .as_ref()
            .map(|ib| (ib.handle, buffers.index_type, buffers.index_count));
        self.world.mesh_dag_handles[slot] = buffers.dag_asset_id;
        let draw = buffers.draw_info();
        // Fresh slots cannot invalidate other cached bindings. Retirement bumps
        // mesh_edits before a slot can be recycled or its source replaced.
        let old = self.world.meshes.insert(key, buffers);
        debug_assert!(old.is_none());
        draw
    }

    fn stage_base_vertex_index_buffers(
        &mut self,
        mesh: &MeshAsset,
        v_prefix: &str,
        i_prefix: &str,
    ) -> Result<(GpuBuffer, GpuBuffer, IndexType, u64, u64, u32)> {
        let mut verts = Vec::with_capacity(mesh.positions.len());
        for i in 0..mesh.positions.len() {
            let n = mesh.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
            let uv = mesh.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
            verts.push(GpuVertex {
                pos: mesh.positions[i],
                oct_normal: pack_oct_normal_snorm16x2(n),
                uv,
            });
        }
        let use_u16 = mesh.positions.len() <= 65_535;
        let idx_u16: Vec<u16> = if use_u16 {
            let mut v: Vec<u16> = mesh.indices.iter().map(|&i| i as u16).collect();
            if !v.len().is_multiple_of(2) {
                v.push(0); // Pad to 4-byte multiple for BDA u32-word fetches in `loadMeshIndex`!
            }
            v
        } else {
            Vec::new()
        };
        let v_bytes = bytemuck::cast_slice::<_, u8>(&verts);
        let i_bytes: &[u8] = if use_u16 {
            bytemuck::cast_slice(&idx_u16)
        } else {
            bytemuck::cast_slice(&mesh.indices)
        };
        let vb = GpuBuffer::new(
            Arc::clone(&self.shared.device),
            MemoryClass::Geometry,
            &format!("{v_prefix}_{}", mesh.name),
            v_bytes.len() as u64,
            BufferUsage::TRANSFER_DST | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        let ib = GpuBuffer::new(
            Arc::clone(&self.shared.device),
            MemoryClass::Geometry,
            &format!("{i_prefix}_{}", mesh.name),
            i_bytes.len() as u64,
            BufferUsage::TRANSFER_DST | BufferUsage::INDEX_BUFFER | BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuOnly,
        )?;
        self.world
            .pending_mesh_data
            .push((vb.handle, v_bytes.to_vec()));
        self.world
            .pending_mesh_data
            .push((ib.handle, i_bytes.to_vec()));
        let vb_addr = vb.device_address;
        let ib_addr = ib.device_address;
        Ok((
            vb,
            ib,
            if use_u16 {
                IndexType::Uint16
            } else {
                IndexType::Uint32
            },
            vb_addr,
            ib_addr,
            if use_u16 { MESH_FLAG_INDEX_U16 } else { 0 },
        ))
    }

    fn upload_traditional_mesh(
        &mut self,
        key: MeshKey,
        mesh: &MeshAsset,
        backface_cullable: bool,
    ) -> Result<MeshDrawInfo> {
        let has_skin =
            mesh.joints.len() == mesh.positions.len() && mesh.weights.len() == mesh.positions.len();
        let skin_buf = if has_skin {
            let mut skin_verts = Vec::with_capacity(mesh.positions.len());
            for i in 0..mesh.positions.len() {
                skin_verts.push(pack_skin_vertex(mesh.joints[i], mesh.weights[i]));
            }
            let s_bytes: &[u8] = bytemuck::cast_slice(&skin_verts);
            let dst = GpuBuffer::new(
                Arc::clone(&self.shared.device),
                MemoryClass::Geometry,
                &format!("MeshSkin_{}", mesh.name),
                s_bytes.len() as u64,
                BufferUsage::TRANSFER_DST | BufferUsage::STORAGE_BUFFER,
                MemoryLocation::GpuOnly,
            )?;
            self.world
                .pending_mesh_data
                .push((dst.handle, s_bytes.to_vec()));
            Some(dst)
        } else {
            None
        };

        let (vertex_buf, index_buf, index_type, v_bda, i_bda, idx_flag) =
            self.stage_base_vertex_index_buffers(mesh, "MeshV", "MeshI")?;
        let s_bda = skin_buf.as_ref().map(|b| b.device_address).unwrap_or(0);

        let count = mesh.indices.len() as u32;
        let revision = self.next_geometry_revision();
        let mesh_idx = self.next_mesh_index();
        Ok(self.publish_mesh(
            key,
            GpuMeshBuffers {
                touched: self.world.frame_stamp,
                revision,
                vertex_buf: Some(vertex_buf),
                skin_buf,
                index_buf: Some(index_buf),
                index_type,
                index_count: count,
                mesh_idx,
                bvh_depth: 1,
                dag_asset_id: None,
                backface_cullable,
            },
            GpuMeshTableEntry {
                vertex_bda: v_bda,
                skin_verts_bda: s_bda,
                index_bda: i_bda,
                cluster_asset_bda: 0,
                mesh_flags: idx_flag,
                index_count: count,
            },
        ))
    }

    /// Compact disk-backed DAGs after upload and any pending static BLAS builds.
    pub(crate) fn release_cold_mesh_cpu_geometry(
        &mut self,
        assets: &AssetRegistry,
        ray_tracing_active: bool,
    ) {
        let world = &mut self.world;
        if world.pending_cold_mesh_release.is_empty() {
            return;
        }
        world.pending_cold_mesh_release.retain(|&id, uploaded| {
            if !world.asset_dag_id.contains_key(&id)
                || world.meshes.contains_key(&(id, false, false))
                || uploaded.strong_count() == 0
            {
                return false;
            }
            if ray_tracing_active && !world.rays.has_static_blas(id) {
                return true;
            }
            if let Some(mesh) = uploaded.upgrade() {
                assets.release_mesh_cpu_geometry(id, &mesh);
            }
            false
        });
    }

    /// Publish per-asset page revisions to the shadow cache and refresh streaming bank BDAs
    /// in `CameraPacket` if `install_ready_pages` allocated a new 32 MiB stream bank this frame.
    pub fn publish_geometry_revisions(&mut self, frame_slot: usize) -> Result<()> {
        // Only write the retired slot, after staging this frame's geometry fixups.
        self.slots.frame_bufs[frame_slot].camera_buf.write_mapped(
            std::mem::offset_of!(crate::snapshot::CameraPacket, stream_addresses),
            bytemuck::bytes_of(&self.world.geom_streaming.stream_addresses()),
        )?;
        self.slots.frame_bufs[frame_slot]
            .vsm_frame_buf
            .write_mapped(
                std::mem::size_of::<GpuVsmFrame>(),
                bytemuck::cast_slice(&self.world.geom_streaming.revisions),
            )
    }
}
