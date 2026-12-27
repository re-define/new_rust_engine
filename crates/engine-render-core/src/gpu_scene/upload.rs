//! Mesh GPU upload (paged `.ndag` + traditional VS/FS), cold CPU compaction, and geometry revision publishing.

use super::*;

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
        let dag =
            self.shared.device.supports_mesh_shader && policy.mode != GeometryMode::Traditional;
        let key = (id, dag, dag && policy.allow_voxel_fallback);
        if let Some(m) = self.world.meshes.get_mut(&key) {
            m.touched = self.world.frame_stamp;
            return Ok(Some(m.draw_info()));
        }
        let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
            return Ok(None);
        };
        if mesh.positions.is_empty() || mesh.indices.is_empty() {
            return Ok(None);
        }
        anyhow::ensure!(
            self.world.meshes.len() < Self::MAX_MESHES,
            "mesh table exhausted ({} variants)",
            Self::MAX_MESHES
        );

        let revision = self.next_geometry_revision();
        let dag_eligible = dag && is_dag_eligible_mesh(&mesh);
        let allow_voxels = policy.allow_voxel_fallback && is_voxel_dag_mesh(&mesh);
        let count = mesh.indices.len() as u32;
        let backface_cullable = mesh.is_backface_cullable();
        let cull_flag = if backface_cullable {
            MESH_FLAG_BACKFACE_CULLABLE
        } else {
            0
        };

        if dag_eligible
            && let Some(info) = self.try_upload_dag_mesh(
                id,
                key,
                &mesh,
                allow_voxels,
                revision,
                count,
                backface_cullable,
                cull_flag,
            )?
        {
            return Ok(Some(info));
        }

        self.upload_traditional_mesh(key, &mesh, revision, count, backface_cullable, cull_flag)
            .map(Some)
    }

    #[allow(clippy::too_many_arguments)]
    fn try_upload_dag_mesh(
        &mut self,
        id: AssetId,
        key: (AssetId, bool, bool),
        mesh: &MeshAsset,
        allow_voxels: bool,
        revision: u32,
        count: u32,
        backface_cullable: bool,
        cull_flag: u32,
    ) -> Result<Option<MeshDrawInfo>> {
        let Some((meta, cache_hit)) = load_or_bake_paged_dag_metadata(
            mesh,
            allow_voxels,
            self.shared.dag_cache_dir.as_deref(),
        ) else {
            return Ok(None);
        };
        let bvh_depth = meta.bvh_depth.max(1);
        let Some((runtime_aid, ca_bda)) =
            self.world.geom_streaming.register_asset(&mesh.name, meta)?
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
        let mesh_idx = self
            .world
            .free_mesh_indices
            .pop()
            .unwrap_or(self.world.meshes.len() as u32);
        self.world.pending_mesh_uploads.insert(
            mesh_idx,
            GpuMeshTableEntry {
                vertex_bda: v_bda,
                skin_verts_bda: 0,
                index_bda: i_bda,
                cluster_asset_bda: ca_bda,
                mesh_flags: cull_flag | idx_flag,
                index_count: count,
            },
        );
        if (mesh_idx as usize) >= self.world.mesh_index_info.len() {
            self.world
                .mesh_index_info
                .resize(mesh_idx as usize + 1, None);
        }
        self.world.mesh_index_info[mesh_idx as usize] =
            index_buf.as_ref().map(|ib| (ib.handle, index_type, count));
        if (mesh_idx as usize) >= self.world.mesh_dag_handles.len() {
            self.world
                .mesh_dag_handles
                .resize(mesh_idx as usize + 1, None);
        }
        self.world.mesh_dag_handles[mesh_idx as usize] = Some(runtime_aid);
        self.world.asset_dag_id.insert(id, runtime_aid);
        self.world.meshes.insert(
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
        );
        self.world.mesh_edits = self.world.mesh_edits.wrapping_add(1);
        if mesh.cpu_retention() == engine_assets::MeshCpuRetention::ReleaseAfterGpuUpload {
            self.world
                .pending_cold_mesh_release
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(Some(self.world.meshes[&key].draw_info()))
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
        key: (AssetId, bool, bool),
        mesh: &MeshAsset,
        revision: u32,
        count: u32,
        backface_cullable: bool,
        cull_flag: u32,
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

        let mesh_idx = self
            .world
            .free_mesh_indices
            .pop()
            .unwrap_or(self.world.meshes.len() as u32);
        self.world.pending_mesh_uploads.insert(
            mesh_idx,
            GpuMeshTableEntry {
                vertex_bda: v_bda,
                skin_verts_bda: s_bda,
                index_bda: i_bda,
                cluster_asset_bda: 0,
                mesh_flags: idx_flag | cull_flag,
                index_count: count,
            },
        );
        if (mesh_idx as usize) >= self.world.mesh_index_info.len() {
            self.world
                .mesh_index_info
                .resize(mesh_idx as usize + 1, None);
        }
        self.world.mesh_index_info[mesh_idx as usize] = Some((index_buf.handle, index_type, count));
        if (mesh_idx as usize) >= self.world.mesh_dag_handles.len() {
            self.world
                .mesh_dag_handles
                .resize(mesh_idx as usize + 1, None);
        }
        self.world.mesh_dag_handles[mesh_idx as usize] = None;
        self.world.meshes.insert(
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
        );
        self.world.mesh_edits = self.world.mesh_edits.wrapping_add(1);
        if mesh.cpu_retention() == engine_assets::MeshCpuRetention::ReleaseAfterGpuUpload {
            self.world
                .pending_cold_mesh_release
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(self.world.meshes[&key].draw_info())
    }

    /// Compact cold CPU geometry arrays on static resident meshes opted into
    /// [`engine_assets::MeshCpuRetention::ReleaseAfterGpuUpload`].
    /// When `ray_tracing_active` is true, waits until the mesh's static BLAS is resident in
    /// `RayScene` before releasing CPU geometry so lazy RT builds never lose source vertices.
    pub fn release_cold_mesh_cpu_geometry(
        &self,
        assets: &AssetRegistry,
        ray_tracing_active: bool,
    ) -> usize {
        if !self
            .world
            .pending_cold_mesh_release
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return 0;
        }
        let mut freed = 0usize;
        let mut still_pending = false;
        for &(id, _, _) in self.world.meshes.keys() {
            let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                continue;
            };
            if mesh.cpu_retention() != engine_assets::MeshCpuRetention::ReleaseAfterGpuUpload
                || mesh.is_cpu_geometry_released()
            {
                continue;
            }
            if ray_tracing_active
                && !self.world.asset_dag_id.contains_key(&id)
                && !self.world.rays.has_static_blas(id)
            {
                still_pending = true;
                continue;
            }
            freed += assets.release_mesh_cpu_geometry(id);
        }
        if !still_pending {
            self.world
                .pending_cold_mesh_release
                .store(false, std::sync::atomic::Ordering::Relaxed);
        }
        freed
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
