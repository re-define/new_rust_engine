//! Shader selection and capability gates for the default render systems.
use crate::shaders;
use anyhow::{Context, Result};
use ash::vk;
use engine_jobs::WorkerPool;
use engine_rhi_vulkan::{
    BindlessHeap, VulkanDevice,
    pipelines::{
        PipelinePool,
        RasterSource::{Mesh, Vertex},
    },
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

type Program = (&'static str, &'static [u8]);

/// Each worker owns the handles it creates, including partial success
/// during unwinding. The returned handles keep the declaration order.
fn compile_programs(
    device: &Arc<VulkanDevice>,
    layout: vk::PipelineLayout,
    workers: &WorkerPool,
    programs: &[Program],
) -> Result<(Vec<PipelinePool>, Vec<vk::Pipeline>)> {
    let mut order: Vec<_> = (0..programs.len()).collect();
    // Start the largest programs together. Size is only a hint: driver
    // compilation times vary even for similarly sized shaders. Let each
    // free worker claim the next program instead of waiting for a lane.
    order.sort_unstable_by_key(|&i| std::cmp::Reverse(programs[i].1.len()));
    let (first, pending) = order.split_at(workers.total_slots().min(order.len()));
    let next = AtomicUsize::new(0);
    let groups = workers.try_map_chunks(first, |initial, _| -> Result<_> {
        let mut pool = PipelinePool::new(device.clone(), layout);
        let mut handles = Vec::new();
        // No data is published through the counter. The join below owns
        // the synchronization and restores declaration order by index.
        let more = std::iter::from_fn(|| pending.get(next.fetch_add(1, Ordering::Relaxed)));
        for &i in initial.iter().chain(more) {
            let (name, code) = programs[i];
            let _span = device.trace.startup().span("ComputePipeline", name);
            let handle = pool.compute(code).with_context(|| name)?;
            handles.push((i, handle));
        }
        Ok((pool, handles))
    })?;
    let mut pipelines = vec![vk::Pipeline::null(); programs.len()];
    let mut owners = Vec::with_capacity(groups.len() + 1);
    for (pool, handles) in groups {
        for (i, handle) in handles {
            pipelines[i] = handle;
        }
        owners.push(pool);
    }
    Ok((owners, pipelines))
}

// The same ordered list supplies the fields, compilation inputs and
// assignments. Unsupported ray pipelines never reach the Vulkan driver.
macro_rules! declare_pipelines {
    (compute { $($field:ident => $program:ident,)* }
     rays { $($ray:ident => $query:ident,)* }) => {
        pub struct RenderPipelines {
            _owners: Vec<PipelinePool>,
            $(pub $field: vk::Pipeline,)*
            $(pub $ray: vk::Pipeline,)*
            pub geometry_vis: vk::Pipeline,
            pub shadow_depth: vk::Pipeline,
            pub cluster_mesh: vk::Pipeline,
            pub cluster_mesh_audit: vk::Pipeline,
            pub cluster_opaque: vk::Pipeline,
            pub cluster_opaque_audit: vk::Pipeline,
            pub brick_mesh: vk::Pipeline,
            pub cluster_shadow_mesh: vk::Pipeline,
            pub brick_shadow_mesh: vk::Pipeline,
            pub vsm_raster: vk::Pipeline,
            pub vsm_tri: vk::Pipeline,
            pub vsm_brick: vk::Pipeline,
        }

        impl RenderPipelines {
            pub fn new(device: Arc<VulkanDevice>, bindless: &BindlessHeap, workers: &WorkerPool) -> Result<Self> {
                let rays = device.mega.is_some();
                let mut programs: Vec<Program> = vec![
                    $((stringify!($program), shaders::$program),)*
                ];
                if rays {
                    programs.extend([
                        $((stringify!($query), shaders::$query),)*
                    ]);
                }
                let (mut owners, handles) = compile_programs(
                    &device, bindless.pipeline_layout, workers, &programs,
                )?;
                let mut ordered = handles.into_iter();
                let (pool, raster) = raster_pipelines(device, bindless)?;
                owners.push(pool);
                Ok(Self {
                    _owners: owners,
                    $($field: ordered.next().unwrap(),)*
                    $($ray: if rays { ordered.next().unwrap() } else { vk::Pipeline::null() },)*
                    geometry_vis: raster.geometry_vis,
                    shadow_depth: raster.shadow_depth,
                    cluster_mesh: raster.cluster_mesh,
                    cluster_mesh_audit: raster.cluster_mesh_audit,
                    cluster_opaque: raster.cluster_opaque,
                    cluster_opaque_audit: raster.cluster_opaque_audit,
                    brick_mesh: raster.brick_mesh,
                    cluster_shadow_mesh: raster.cluster_shadow_mesh,
                    brick_shadow_mesh: raster.brick_shadow_mesh,
                    vsm_raster: raster.vsm_raster,
                    vsm_tri: raster.vsm_tri,
                    vsm_brick: raster.vsm_brick,
                })
            }
        }
    };
}

include!(concat!(env!("OUT_DIR"), "/compute_pipelines.rs"));

struct RasterPipelines {
    geometry_vis: vk::Pipeline,
    shadow_depth: vk::Pipeline,
    cluster_mesh: vk::Pipeline,
    cluster_mesh_audit: vk::Pipeline,
    cluster_opaque: vk::Pipeline,
    cluster_opaque_audit: vk::Pipeline,
    brick_mesh: vk::Pipeline,
    cluster_shadow_mesh: vk::Pipeline,
    brick_shadow_mesh: vk::Pipeline,
    vsm_raster: vk::Pipeline,
    vsm_tri: vk::Pipeline,
    vsm_brick: vk::Pipeline,
}

fn raster_pipelines(
    device: Arc<VulkanDevice>,
    bindless: &BindlessHeap,
) -> Result<(PipelinePool, RasterPipelines)> {
    let mesh = device.supports_mesh_shader;
    let depth = vk::Format::D32_SFLOAT;
    let atlas = vk::Format::UNDEFINED;
    let mut pool = PipelinePool::new(device, bindless.pipeline_layout);
    let [
        cluster_mesh,
        cluster_mesh_audit,
        cluster_opaque,
        cluster_opaque_audit,
        brick_mesh,
        cluster_shadow_mesh,
        brick_shadow_mesh,
        vsm_tri,
        vsm_brick,
    ] = if mesh {
        [
            pool.raster(
                Mesh(shaders::CLUSTER_MESH_MESH),
                Some(shaders::VIS_TRI_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::CLUSTER_MESH_MESH),
                Some(shaders::VIS_TRI_AUDIT_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::CLUSTER_MESH_MESH),
                Some(shaders::VIS_OPAQUE_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::CLUSTER_MESH_MESH),
                Some(shaders::VIS_OPAQUE_AUDIT_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::BRICK_MESH_MESH),
                Some(shaders::BRICK_FRAG_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::CLUSTER_SHADOW_MESH),
                Some(shaders::FAR_COVERAGE_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::BRICK_SHADOW_MESH),
                Some(shaders::BRICK_SHADOW_FRAG),
                depth,
            )?,
            pool.raster(
                Mesh(shaders::CLUSTER_SHADOW_MESH),
                Some(shaders::VSM_RASTER_FRAG),
                atlas,
            )?,
            pool.raster(
                Mesh(shaders::BRICK_SHADOW_MESH),
                Some(shaders::VSM_BRICK_FRAG),
                atlas,
            )?,
        ]
    } else {
        [vk::Pipeline::null(); 9]
    };
    let raster = RasterPipelines {
        geometry_vis: pool.raster(
            Vertex(shaders::GEOMETRY_VIS_VERT),
            Some(shaders::GEOMETRY_VIS_FRAG),
            depth,
        )?,
        shadow_depth: pool.raster(
            Vertex(shaders::SHADOW_DEPTH_VERT),
            Some(shaders::FAR_COVERAGE_FRAG),
            depth,
        )?,
        cluster_mesh,
        cluster_mesh_audit,
        cluster_opaque,
        cluster_opaque_audit,
        brick_mesh,
        cluster_shadow_mesh,
        brick_shadow_mesh,
        vsm_raster: pool.raster(
            Vertex(shaders::SHADOW_DEPTH_VERT),
            Some(shaders::VSM_RASTER_FRAG),
            atlas,
        )?,
        vsm_tri,
        vsm_brick,
    };
    Ok((pool, raster))
}
