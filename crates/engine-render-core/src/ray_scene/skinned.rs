//! Articulated rigid-part instancing and per-slot skinned CLAS+BLAS batches.

use super::surfaces::{Batch, append_attributes};
use super::{cached_template, is_valid_affine};
use crate::{GpuCommand, GpuSystemGraph, RdgBufferUsage, RdgQueue};
use anyhow::Result;
use engine_assets::MeshAsset;
use engine_assets::cluster_templates::ClusterTemplate;
use engine_core::AssetId;
use engine_rhi::{BufferHandle, BufferUsage, PipelineHandle};
use engine_rhi_vulkan::{GpuBuffer, VulkanDevice, mega::*};
use glam::Mat4;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// Validate the complete palette before emitting the first part. An
/// invalid joint or a collapsed transform needs the skinned BLAS fallback.
pub(super) fn instance_parts<T: Copy>(
    parts: &[(u32, T)],
    model: Mat4,
    palette: &[Mat4],
    mut emit: impl FnMut(Mat4, T, u32),
) -> bool {
    if parts.is_empty()
        || parts.iter().any(|&(index, _)| {
            palette
                .get(index as usize)
                .is_none_or(|bone| !is_valid_affine(model * *bone))
        })
    {
        return false;
    }
    for &(index, blas) in parts {
        emit(model * palette[index as usize], blas, index);
    }
    true
}

#[derive(Clone, Copy)]
pub(super) struct Pose<'a> {
    pub(super) id: AssetId,
    pub(super) mesh: &'a MeshAsset,
    pub(super) range: [u32; 2],
    pub(super) previous: u32,
    pub(super) strength: f32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct BindVertex {
    pub(super) position: [f32; 3],
    pub(super) skin: crate::GpuSkinVertex,
    pub(super) actor: u32,
    pub(super) normal: u32,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct SkinPush {
    pub(super) input: u64,
    pub(super) actors: u64,
    pub(super) matrices: u64,
    pub(super) output: u64,
    pub(super) count: u32,
    pub(super) vertex_count: u32,
    pub(super) pose_stride: u32,
    pub(super) _pad: u32,
}

/// One copy per frame slot. Only the pose table is uploaded each frame.
/// As long as the mesh sequence is unchanged the NV templates, input
/// addresses and scratch allocation can be used again after slot retirement.
pub(super) struct SkinnedBatch {
    pub(super) meshes: Vec<AssetId>,
    bind: GpuBuffer,
    actors: GpuBuffer,
    positions: GpuBuffer,
    vertex_count: u32,
    resources: BuildResources,
    pub(super) resident: Batch,
    commands: [AccelerationBuild; 3],
}

impl SkinnedBatch {
    pub(super) fn matches(&self, poses: &[Pose<'_>]) -> bool {
        self.meshes.iter().copied().eq(poses.iter().map(|p| p.id))
    }

    pub(super) fn new(
        d: &Arc<VulkanDevice>,
        items: &[Pose<'_>],
        dir: Option<&Path>,
        templates: &mut HashMap<AssetId, Arc<ClusterTemplate>>,
    ) -> Result<Self> {
        use engine_rhi_vulkan::MemoryLocation::*;
        let mut data = GeometryInput::default();
        let mut input = Vec::new();
        let mut attributes = Vec::new();
        for (actor, pose) in items.iter().enumerate() {
            let mesh = pose.mesh;
            let t = cached_template(templates, pose.id, mesh, dir)?;
            t.append(mesh, &mut data);
            append_attributes(&t, mesh, &mut attributes);
            input.extend(t.vertices.iter().map(|&v| {
                let i = v as usize;
                BindVertex {
                    position: mesh.positions[i],
                    skin: engine_assets::pack_skin_vertex(mesh.joints[i], mesh.weights[i]),
                    actor: actor as u32,
                    normal: engine_assets::pack_oct_normal_snorm16x2(
                        mesh.normals.get(i).copied().unwrap_or([0., 1., 0.]),
                    ),
                }
            }));
        }
        let storage = BufferUsage::STORAGE_BUFFER;
        let bytes = bytemuck::cast_slice(&input);
        let mut bind = GpuBuffer::new(
            d.clone(),
            engine_rhi_vulkan::MemoryClass::RayTracing,
            "CLAS bind vertices",
            bytes.len() as u64,
            storage,
            CpuToGpu,
        )?;
        bind.write_mapped(0, bytes)?;
        let actors = GpuBuffer::new(
            d.clone(),
            engine_rhi_vulkan::MemoryClass::RayTracing,
            "CLAS pose ranges",
            items.len() as u64 * 16,
            storage,
            CpuToGpu,
        )?;
        let vertex_count = u32::try_from(input.len())?;
        let positions = GpuBuffer::new(
            d.clone(),
            engine_rhi_vulkan::MemoryClass::RayTracing,
            "Skinned CLAS vertices",
            // Current positions, packed normals and previous-minus-current positions.
            u64::from(vertex_count) * 28,
            storage | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            GpuOnly,
        )?;
        let mut resources = BuildResources::default();
        let (resident, commands) =
            Batch::compile(d, &mut resources, &data, &attributes, Some(&positions))?;
        Ok(Self {
            meshes: items.iter().map(|i| i.id).collect(),
            bind,
            actors,
            positions,
            vertex_count,
            resources,
            resident,
            commands,
        })
    }

    pub(super) fn record(
        &mut self,
        rdg: &mut GpuSystemGraph,
        items: &[Pose<'_>],
        (pipeline, matrices): (PipelineHandle, u64),
        compile: bool,
        reads: &mut Vec<BufferHandle>,
    ) -> Result<()> {
        let ranges: Vec<_> = items
            .iter()
            .map(|i| [i.range[0], i.range[1], i.strength.to_bits(), i.previous])
            .collect();
        self.actors.write_mapped(0, bytemuck::cast_slice(&ranges))?;
        let out = rdg.track_buffer(self.positions.handle);
        let pc = SkinPush {
            input: self.bind.device_address,
            actors: self.actors.device_address,
            matrices,
            output: self.positions.device_address,
            count: self.vertex_count,
            vertex_count: 0,
            pose_stride: 0,
            _pad: 0,
        };
        let groups = self.vertex_count.div_ceil(128);
        rdg.add_system(
            "MegaGeometrySkinVertices",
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
        let names = [
            "MegaGeometryCompileSkinTemplates",
            "MegaGeometryInstantiateSkinCLAS",
            "MegaGeometryBuildSkinBLAS",
        ];
        for (i, name) in names.iter().enumerate() {
            if !compile && i == 0 {
                continue;
            }
            let inputs = if i < 2 {
                vec![(out, RdgBufferUsage::AccelerationInput)]
            } else {
                vec![]
            };
            rdg.add_system(
                name,
                RdgQueue::AsyncCompute,
                vec![],
                inputs,
                GpuCommand::acceleration(self.commands[i].clone()),
                true,
            );
        }
        if let Some(frame) = rdg.resources_mut().and_then(|r| {
            r.as_any_mut()
                .downcast_mut::<engine_rhi_vulkan::ResourceFrame>()
        }) {
            let site =
                engine_rhi_vulkan::ResourceSite::new("RayScene", "SkinnedClusters", "Graphics");
            frame.device_address(matrices, 1, site, false)?;
            frame.buffer(self.bind.handle, site, false)?;
            frame.buffer(self.actors.handle, site, false)?;
            frame.buffer(self.positions.handle, site, true)?;
            self.resources.declare(frame, site)?;
            self.resident.declare(frame, site)?;
        }
        reads.extend(self.resident.handles());
        reads.push(self.positions.handle);
        Ok(())
    }
}
