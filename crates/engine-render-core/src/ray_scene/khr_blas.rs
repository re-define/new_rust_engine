//! Vendor-agnostic standard Vulkan KHR triangle BLAS pool and dual Near/Far-Field TLAS.
//!
//! When `VK_NV_cluster_acceleration_structure` is unavailable (AMD RDNA2/3/4, Intel Arc,
//! RTX 20/30), `KhrBlasPool` caches per-`AssetId` standard KHR triangle BLASes
//! (`PREFER_FAST_TRACE` static + `ALLOW_UPDATE` dynamic refit) and feeds the standard KHR
//! `RayTopLevel`. `FarFieldTlas` manages distant HLOD/proxy aggregate instances beyond the
//! configurable near/far dither handoff radius (`[180, 220] m` default).

use super::static_emit::static_row_transform;
use super::surfaces::{Attribute, Blas, Header, Instances, Surface};
use super::{RayInput, RayScene, is_valid_affine, transform};
use crate::{GpuCommand, GpuSystemGraph, RenderSnapshot, snapshot::pack_unorm8x4};
use anyhow::Result;
use engine_assets::{AssetRegistry, MaterialKey, MeshAsset};
use engine_core::{AssetHandle, AssetId};
use engine_rhi::{BufferHandle, BufferUsage};
use engine_rhi_vulkan::{
    DeferredDeletionQueue, GpuBuffer, KhrBlas, KhrBlasInput, MAX_FRAMES_IN_FLIGHT, MemoryClass,
    MemoryLocation, ResourceFrame, ResourceSite, VulkanDevice,
    mega::{AccelerationBuild, BuildResources, RayInstance, RayTopLevel},
};
use std::collections::HashMap;
use std::sync::Arc;

/// Configuration for dual Near/Far-Field TLAS handoff (UE 5.10 Lumen Far Field equivalent).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FarFieldTlasConfig {
    /// Enable separate far-field HLOD/proxy TLAS beyond the near ray-tracing radius.
    pub enabled: bool,
    /// Distance (meters) where near TLAS begins dithering into the far-field TLAS.
    pub handoff_start_m: f32,
    /// Distance (meters) where rays transition 100% to the far-field TLAS.
    pub handoff_end_m: f32,
    /// Maximum far-field ray-tracing extent (meters).
    pub max_far_distance_m: f32,
}

impl Default for FarFieldTlasConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            handoff_start_m: 180.0,
            handoff_end_m: 220.0,
            max_far_distance_m: 2_000.0,
        }
    }
}

impl FarFieldTlasConfig {
    /// Smooth `[0.0, 1.0]` blend factor across `[handoff_start_m, handoff_end_m]` for
    /// near-to-far TLAS dither handoff.
    #[inline]
    pub fn handoff_weight(self, distance_m: f32) -> f32 {
        if !self.enabled || distance_m <= self.handoff_start_m {
            return 0.0;
        }
        let span = (self.handoff_end_m - self.handoff_start_m).max(1e-3);
        let t = ((distance_m - self.handoff_start_m) / span).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    }

    /// True if an instance centered at `distance_m` with `radius_m` overlaps the far-field range.
    #[inline]
    pub fn includes_far(self, distance_m: f32, radius_m: f32) -> bool {
        self.enabled
            && distance_m + radius_m >= self.handoff_start_m
            && distance_m - radius_m <= self.max_far_distance_m
    }
}

struct KhrBlasEntry {
    blas: KhrBlas,
    /// Surface attribute header + per-vertex `[Attribute]` matching `RayGeometry` layout.
    surface_data: GpuBuffer,
}

/// Per-`AssetId` standard KHR triangle BLAS cache (vendor-agnostic AMD / Intel / NVIDIA).
#[derive(Default)]
pub struct KhrBlasPool {
    static_entries: HashMap<AssetId, KhrBlasEntry>,
    dynamic_entries: HashMap<(AssetId, u32), KhrBlas>,
}

impl KhrBlasPool {
    /// Ensure a static `PREFER_FAST_TRACE` standard KHR BLAS exists for `(id, mesh)`.
    /// Any newly built BLAS appends its `AccelerationBuild` command to `builds`.
    pub(super) fn ensure_static(
        &mut self,
        d: &Arc<VulkanDevice>,
        id: AssetId,
        mesh: &MeshAsset,
        opaque: bool,
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<Option<Blas>> {
        if let Some(entry) = self.static_entries.get(&id) {
            return Ok(Some(Blas {
                address: entry.blas.address,
                data: entry.surface_data.device_address,
            }));
        }
        if mesh.positions.is_empty() || mesh.indices.len() < 3 {
            return Ok(None);
        }
        let tri_indices = &mesh.indices[..(mesh.indices.len() / 3) * 3];
        let (blas, build_cmd) = KhrBlas::build(
            d,
            &KhrBlasInput {
                positions: &mesh.positions,
                indices: tri_indices,
                opaque,
                allow_update: false,
            },
        )?;

        let mut attrs = Vec::with_capacity(mesh.positions.len());
        for i in 0..mesh.positions.len() {
            let normal = engine_assets::pack_oct_normal_snorm16x2(
                mesh.normals.get(i).copied().unwrap_or([0.0, 1.0, 0.0]),
            );
            let uv = mesh.uvs.get(i).copied().unwrap_or_default();
            attrs.push(Attribute::new(normal, uv));
        }
        let attrs_bytes = bytemuck::cast_slice(&attrs);
        let mut surface_data = GpuBuffer::new(
            Arc::clone(d),
            MemoryClass::RayTracing,
            "KhrBlasSurfaceData",
            (std::mem::size_of::<Header>() + attrs_bytes.len()) as u64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;
        let header = Header {
            indices: blas.index_address(),
            positions: blas.vertex_address(),
            dynamic_normals: 0,
            topology: surface_data.device_address + std::mem::size_of::<Header>() as u64,
            clusters: 0,
            vertices: blas.vertex_count,
            _pad: [0; 2],
        };
        surface_data.write_mapped(0, bytemuck::bytes_of(&header))?;
        surface_data.write_mapped(std::mem::size_of::<Header>(), attrs_bytes)?;

        let handle = Blas {
            address: blas.address,
            data: surface_data.device_address,
        };
        builds.push(build_cmd);
        self.static_entries
            .insert(id, KhrBlasEntry { blas, surface_data });
        Ok(Some(handle))
    }

    /// Build or in-place refit a dynamic `ALLOW_UPDATE` KHR BLAS for skinned/deforming geometry.
    pub fn ensure_or_refit_dynamic(
        &mut self,
        d: &Arc<VulkanDevice>,
        key: (AssetId, u32),
        positions: &[[f32; 3]],
        indices: &[u32],
        opaque: bool,
        builds: &mut Vec<AccelerationBuild>,
    ) -> Result<u64> {
        if let Some(existing) = self.dynamic_entries.get_mut(&key)
            && existing.vertex_count as usize == positions.len()
            && existing.triangle_count as usize == indices.len() / 3
        {
            let cmd = existing.refit(d, positions)?;
            builds.push(cmd);
            return Ok(existing.address);
        }
        let tri_indices = &indices[..(indices.len() / 3) * 3];
        let (blas, cmd) = KhrBlas::build(
            d,
            &KhrBlasInput {
                positions,
                indices: tri_indices,
                opaque,
                allow_update: true,
            },
        )?;
        let address = blas.address;
        builds.push(cmd);
        self.dynamic_entries.insert(key, blas);
        Ok(address)
    }

    pub fn retire(
        &mut self,
        dirty: impl Fn(AssetId) -> bool,
        retire: u64,
        deferred: &DeferredDeletionQueue,
    ) {
        for (_, entry) in self.static_entries.extract_if(|&id, _| dirty(id)) {
            deferred.push(retire, entry);
        }
        for (_, blas) in self.dynamic_entries.extract_if(|&(id, _), _| dirty(id)) {
            deferred.push(retire, blas);
        }
    }

    pub fn handles(&self) -> impl Iterator<Item = BufferHandle> + '_ {
        self.static_entries.values().flat_map(|e| {
            [
                e.surface_data.handle,
                e.blas.vertex_buffer_handle(),
                e.blas.index_buffer_handle(),
            ]
        })
    }

    pub fn declare(&self, frame: &mut ResourceFrame, site: ResourceSite) -> Result<()> {
        for entry in self.static_entries.values() {
            frame.buffer(entry.surface_data.handle, site, false)?;
            entry.blas.declare(frame, site)?;
        }
        for blas in self.dynamic_entries.values() {
            blas.declare(frame, site)?;
        }
        Ok(())
    }

    pub fn static_count(&self) -> usize {
        self.static_entries.len()
    }

    pub fn dynamic_count(&self) -> usize {
        self.dynamic_entries.len()
    }
}

/// Secondary Far-Field TLAS storing HLOD / distant aggregate instances beyond `handoff_start_m`.
#[derive(Default)]
pub struct FarFieldTlas {
    slots: [Option<RayTopLevel>; MAX_FRAMES_IN_FLIGHT],
    active_address: u64,
    active_instances: u32,
}

impl FarFieldTlas {
    #[inline]
    pub fn address(&self) -> u64 {
        self.active_address
    }

    #[inline]
    pub fn instance_count(&self) -> u32 {
        self.active_instances
    }

    pub fn reset(&mut self) {
        self.active_address = 0;
        self.active_instances = 0;
    }

    /// Prepare and record the far-field TLAS build into the RDG when far instances are present.
    pub fn prepare(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        frame_slot: usize,
        instances: &[RayInstance],
    ) -> Result<()> {
        if instances.is_empty() {
            self.reset();
            return Ok(());
        }
        let slot = &mut self.slots[frame_slot % MAX_FRAMES_IN_FLIGHT];
        let build = RayTopLevel::prepare(d, slot, instances)?;
        rdg.add_image_system(
            "RaySceneBuildFarFieldTLAS",
            vec![],
            GpuCommand::acceleration(build),
            true,
        );
        self.active_address = slot.as_ref().map_or(0, |s| s.address);
        self.active_instances = instances.len() as u32;
        Ok(())
    }
}

impl RayScene {
    /// Standard Vulkan KHR triangle BLAS + TLAS fallback path for GPUs without `VK_NV_cluster_acceleration_structure`
    /// (AMD RDNA2/3/4, Intel Arc, RTX 20/30), including optional far-field HLOD TLAS separation.
    pub(super) fn prepare_standard_khr(
        &mut self,
        d: &Arc<VulkanDevice>,
        rdg: &mut GpuSystemGraph,
        snapshot: &RenderSnapshot,
        assets: &AssetRegistry,
        input: RayInput<'_>,
    ) -> Result<()> {
        let frame_slot = snapshot.time.frame_id as usize % MAX_FRAMES_IN_FLIGHT;
        let slot = &mut self.slots[frame_slot];
        slot.resources = BuildResources::default();
        let origin = input.scene_origin;
        let cam_world_pos = snapshot.camera.world_pos;
        let mut blas_builds = Vec::new();
        let mut instances = Instances::new(snapshot.scene.entity_instance_count());
        let mut far_instances = Vec::new();

        for item in snapshot.scene.instances() {
            let model = item.model_at(origin);
            let id = item.geometry().mesh.id;
            if !id.is_valid() || !is_valid_affine(model) {
                continue;
            }
            let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(id)) else {
                continue;
            };
            self.touched.insert(id, self.epoch);
            let mat = (input.materials)(item.surface().material);
            let surface = Surface {
                material: mat,
                tint: pack_unorm8x4(item.surface().tint),
                casts: item.geometry().cast_shadow,
            };
            let Some(blas) =
                self.khr_pool
                    .ensure_static(d, id, &mesh, !mat.cutout, &mut blas_builds)?
            else {
                continue;
            };
            let dist = item.model_at(cam_world_pos).w_axis.truncate().length();
            if self
                .far_field_config
                .includes_far(dist, item.bounds().radius)
            {
                let mask = 2 | u32::from(surface.casts);
                far_instances.push(RayInstance {
                    transform: transform(model),
                    id_and_mask: (far_instances.len() as u32) | (mask << 24),
                    flags: 0,
                    blas: blas.address,
                });
            }
            if dist <= self.far_field_config.handoff_end_m || !self.far_field_config.enabled {
                let prev = if item.motion_valid() {
                    item.previous_model_at(origin)
                } else {
                    model
                };
                instances.emit_animated(model, prev, blas, surface);
            }
        }

        let blocks = &snapshot.scene.static_frame;
        for page in blocks.all_ray_sources() {
            let Some(mesh) = assets.get(AssetHandle::<MeshAsset>::new(page.mesh)) else {
                continue;
            };
            self.touched.insert(page.mesh, self.epoch);
            let mat = (input.materials)(MaterialKey::new(page.material));
            let surface = Surface {
                material: mat,
                tint: page.tint,
                casts: page.cast_shadow,
            };
            let Some(blas) =
                self.khr_pool
                    .ensure_static(d, page.mesh, &mesh, !mat.cutout, &mut blas_builds)?
            else {
                continue;
            };
            let delta = (page.origin - origin).as_vec3();
            for row in &page.rows {
                if let Some(xform) = static_row_transform(row.model, delta) {
                    instances.emit_raw(xform, blas, surface);
                }
            }
        }

        for build in blas_builds {
            rdg.add_image_system(
                "RaySceneBuildKhrBLAS",
                vec![],
                GpuCommand::acceleration(build),
                true,
            );
        }

        let (address, buffer) = instances.upload(d, &mut slot.bindings)?;
        self.bindings = address;
        self.fixed_opaque = instances.fixed_opaque;
        self.cutouts = if instances.needs_coverage { address } else { 0 };
        self.reads.push(buffer);
        self.reads.extend(self.khr_pool.handles());
        if let Some(frame) = rdg
            .resources_mut()
            .and_then(|r| r.as_any_mut().downcast_mut::<ResourceFrame>())
        {
            let site = ResourceSite::new("RayScene", "KhrBlasPool", "Graphics");
            frame.buffer(buffer, site, false)?;
            self.khr_pool.declare(frame, site)?;
        }
        let build = RayTopLevel::prepare(d, &mut slot.top, instances.tlas_slice())?;
        rdg.add_image_system(
            "RaySceneBuildKhrTLAS",
            vec![],
            GpuCommand::acceleration(build),
            true,
        );
        self.tlas = slot.top.as_ref().unwrap().address;
        self.far_field.prepare(d, rdg, frame_slot, &far_instances)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_rhi::RayTracingBackend;

    #[test]
    fn far_field_handoff_weight_ramps_smoothly_across_band() {
        let cfg = FarFieldTlasConfig::default();
        assert_eq!(cfg.handoff_weight(0.0), 0.0);
        assert_eq!(cfg.handoff_weight(180.0), 0.0);
        assert!((cfg.handoff_weight(200.0) - 0.5).abs() < 1e-6);
        assert_eq!(cfg.handoff_weight(220.0), 1.0);
        assert_eq!(cfg.handoff_weight(500.0), 1.0);
        assert!(!cfg.includes_far(50.0, 10.0));
        assert!(cfg.includes_far(175.0, 10.0));
        assert!(cfg.includes_far(450.0, 25.0));
        assert!(!cfg.includes_far(2500.0, 50.0));
    }

    #[test]
    fn khr_blas_pool_caches_static_and_refits_dynamic_on_gpu() -> Result<()> {
        let device = VulkanDevice::new(false)?;
        if !device.ray_tracing_capabilities().supports_standard_khr() {
            return Ok(());
        }
        let mesh = MeshAsset {
            bake_surface: None,
            name: "test_tri".into(),
            positions: vec![[0.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
            normals: vec![[0.0, 0.0, 1.0]; 3],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            joints: Vec::new(),
            weights: Vec::new(),
            indices: vec![0, 1, 2],
            bounds_center: [0.5, 0.5, 0.0],
            bounds_radius: 1.5,
            flags: engine_assets::MeshFlags::NONE,
        };
        let id = AssetId::from_path("test_khr_tri");
        let mut pool = KhrBlasPool::default();
        let mut builds = Vec::new();
        let first = pool
            .ensure_static(&device, id, &mesh, true, &mut builds)?
            .expect("built static KHR BLAS");
        assert_eq!(builds.len(), 1);
        assert_eq!(pool.static_count(), 1);

        // Cache hit emits zero additional builds.
        let second = pool
            .ensure_static(&device, id, &mesh, true, &mut builds)?
            .expect("cached static KHR BLAS");
        assert_eq!(first.address, second.address);
        assert_eq!(builds.len(), 1);

        // Dynamic BLAS builds once then refits in place.
        let dyn_addr0 = pool.ensure_or_refit_dynamic(
            &device,
            (id, 0),
            &mesh.positions,
            &mesh.indices,
            true,
            &mut builds,
        )?;
        assert_eq!(builds.len(), 2);
        let shifted = [[0.0, 1.0, 0.0], [2.0, 1.0, 0.0], [0.0, 3.0, 0.0]];
        let dyn_addr1 = pool.ensure_or_refit_dynamic(
            &device,
            (id, 0),
            &shifted,
            &mesh.indices,
            true,
            &mut builds,
        )?;
        assert_eq!(dyn_addr0, dyn_addr1);
        assert_eq!(builds.len(), 3);

        // Verify far-field TLAS prepare with KHR BLAS instance.
        let mut rdg = GpuSystemGraph::new();
        let mut far = FarFieldTlas::default();
        far.prepare(
            &device,
            &mut rdg,
            0,
            &[RayInstance {
                transform: [1., 0., 0., 300., 0., 1., 0., 0., 0., 0., 1., 0.],
                id_and_mask: 0x0300_0000,
                flags: 0,
                blas: first.address,
            }],
        )?;
        assert_ne!(far.address(), 0);
        assert_eq!(far.instance_count(), 1);
        Ok(())
    }
}
