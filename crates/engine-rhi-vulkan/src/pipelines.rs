//! Own a set of pipelines sharing the same bindless layout, backed by a Vulkan `VkPipelineCache`
//! with optional persistent disk caching. A failed build releases transient shader modules and all earlier pipelines.

use crate::VulkanDevice;
use crate::convert::{
    from_vk_pipeline, vk_color_blend_attachment, vk_compare_op, vk_cull_mode, vk_format,
    vk_front_face, vk_pipeline_layout, vk_polygon_mode, vk_sample_count,
};
use crate::device::spirv_words;
use anyhow::{Result, anyhow, ensure};
use ash::vk::{self, TaggedStructure as _};
use engine_rhi::{
    ColorBlendAttachment, ComputePipelineDesc, GraphicsPipelineDesc, GraphicsShaderStages,
    PipelineHandle, PipelineLayoutHandle, SpecializationEntry,
};
use std::borrow::Cow;
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::Arc;

struct PackedSpecialization {
    entries: Vec<vk::SpecializationMapEntry>,
    data: Vec<u8>,
}

impl PackedSpecialization {
    fn from_slice(specs: &[SpecializationEntry]) -> Option<Self> {
        if specs.is_empty() {
            return None;
        }
        let mut entries = Vec::with_capacity(specs.len());
        let mut data = Vec::with_capacity(specs.len() * 4);
        for spec in specs {
            let offset = data.len() as u32;
            data.extend_from_slice(&spec.value.to_le_bytes());
            entries.push(vk::SpecializationMapEntry {
                constant_id: spec.constant_id,
                offset,
                size: 4,
            });
        }
        Some(Self { entries, data })
    }

    fn as_vk_info(&self) -> vk::SpecializationInfo<'_> {
        vk::SpecializationInfo::default()
            .map_entries(&self.entries)
            .data(&self.data)
    }
}

/// Shader stage source: uses Vulkan 1.4 / `VK_KHR_maintenance5` inline `ShaderModuleCreateInfo`
/// when available (zero `vkCreateShaderModule`/`vkDestroyShaderModule` driver calls) with a clean
/// `VkShaderModule` RAII fallback on older Vulkan 1.3 devices.
enum Shader<'a, 'c> {
    Inline(Cow<'c, [u32]>),
    Module {
        device: &'a VulkanDevice,
        handle: vk::ShaderModule,
    },
}

impl<'a, 'c> Shader<'a, 'c> {
    fn new(device: &'a VulkanDevice, code: &'c [u8]) -> Result<Self> {
        if device.supports_maintenance5 {
            Ok(Self::Inline(spirv_words(code)?))
        } else {
            Ok(Self::Module {
                device,
                handle: device.create_shader_module(code)?,
            })
        }
    }

    fn inline_create_info(&self) -> Option<vk::ShaderModuleCreateInfo<'_>> {
        match self {
            Self::Inline(words) => Some(vk::ShaderModuleCreateInfo::default().code(words)),
            Self::Module { .. } => None,
        }
    }

    fn stage<'n>(
        &self,
        stage: vk::ShaderStageFlags,
        entry: &'n CString,
        spec: Option<&'n vk::SpecializationInfo<'n>>,
        inline_mod: Option<&'n mut vk::ShaderModuleCreateInfo<'n>>,
    ) -> vk::PipelineShaderStageCreateInfo<'n> {
        let mut info = vk::PipelineShaderStageCreateInfo::default()
            .stage(stage)
            .name(entry.as_c_str());
        if let Some(mod_info) = inline_mod {
            info = info.push(mod_info);
        } else if let Self::Module { handle, .. } = self {
            info = info.module(*handle);
        }
        if let Some(spec) = spec {
            info = info.specialization_info(spec);
        }
        info
    }
}

impl Drop for Shader<'_, '_> {
    fn drop(&mut self) {
        if let Self::Module { device, handle } = self {
            unsafe { device.device.destroy_shader_module(*handle, None) }
        }
    }
}

fn compile_graphics_stages<'a, 'c>(
    device: &'a VulkanDevice,
    stages: GraphicsShaderStages<'c>,
) -> Result<(Vec<(vk::ShaderStageFlags, Shader<'a, 'c>)>, bool)> {
    let mut owned_shaders: Vec<(vk::ShaderStageFlags, Shader<'a, 'c>)> = Vec::with_capacity(3);
    let is_vertex_pipeline = match stages {
        GraphicsShaderStages::Vertex { vertex, fragment } => {
            owned_shaders.push((vk::ShaderStageFlags::VERTEX, Shader::new(device, vertex)?));
            if let Some(fs) = fragment {
                owned_shaders.push((vk::ShaderStageFlags::FRAGMENT, Shader::new(device, fs)?));
            }
            true
        }
        GraphicsShaderStages::Mesh {
            task,
            mesh,
            fragment,
        } => {
            if let Some(ts) = task {
                ensure!(
                    device.supports_task_shader,
                    "task shader stage requested on device without task_shader support"
                );
                owned_shaders.push((vk::ShaderStageFlags::TASK_EXT, Shader::new(device, ts)?));
            }
            owned_shaders.push((vk::ShaderStageFlags::MESH_EXT, Shader::new(device, mesh)?));
            if let Some(fs) = fragment {
                owned_shaders.push((vk::ShaderStageFlags::FRAGMENT, Shader::new(device, fs)?));
            }
            false
        }
    };
    Ok((owned_shaders, is_vertex_pipeline))
}

/// Returned `PipelineHandle`s are borrowed by render systems. Keep the pool alive
/// until every submission using its pipelines has completed.
pub struct PipelinePool {
    device: Arc<VulkanDevice>,
    layout: vk::PipelineLayout,
    cache: vk::PipelineCache,
    cache_path: Option<PathBuf>,
    cache_dirty: bool,
    handles: Vec<vk::Pipeline>,
}

impl PipelinePool {
    pub fn new(device: Arc<VulkanDevice>, layout: PipelineLayoutHandle) -> Self {
        Self::with_initial_cache(device, layout, None, &[])
    }

    /// Create a pipeline pool backed by a persistent on-disk `VkPipelineCache`.
    pub fn with_cache_path(
        device: Arc<VulkanDevice>,
        layout: PipelineLayoutHandle,
        cache_path: PathBuf,
    ) -> Self {
        let initial_bytes = std::fs::read(&cache_path).unwrap_or_default();
        Self::with_initial_cache(device, layout, Some(cache_path), &initial_bytes)
    }

    /// Create a pipeline pool seeded from already-loaded `VkPipelineCache` bytes (avoids
    /// N redundant disk reads when compiling parallel compute batches across worker threads).
    pub fn with_initial_cache(
        device: Arc<VulkanDevice>,
        layout: PipelineLayoutHandle,
        cache_path: Option<PathBuf>,
        initial_bytes: &[u8],
    ) -> Self {
        let empty = || unsafe {
            device
                .device
                .create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None)
        };
        let cache = if initial_bytes.is_empty() {
            empty()
        } else {
            let info = vk::PipelineCacheCreateInfo::default().initial_data(initial_bytes);
            unsafe { device.device.create_pipeline_cache(&info, None) }.or_else(|_| empty())
        }
        .unwrap_or(vk::PipelineCache::null());
        Self {
            device,
            layout: vk_pipeline_layout(layout),
            cache,
            cache_path,
            cache_dirty: false,
            handles: Vec::new(),
        }
    }

    /// Merge sibling worker `VkPipelineCache` handles into this pool before saving to disk.
    pub fn merge_caches(&mut self, others: &[&PipelinePool]) -> Result<()> {
        if self.cache == vk::PipelineCache::null() || others.is_empty() {
            return Ok(());
        }
        let srcs: Vec<vk::PipelineCache> = others
            .iter()
            .map(|p| p.cache)
            .filter(|&c| c != vk::PipelineCache::null())
            .collect();
        if !srcs.is_empty() {
            unsafe {
                self.device
                    .device
                    .merge_pipeline_caches(self.cache, &srcs)?;
            }
            self.cache_dirty = true;
        }
        Ok(())
    }

    /// Flush the current `VkPipelineCache` bytes atomically to disk if a cache path is configured.
    pub fn save_cache(&mut self) -> Result<()> {
        let Some(path) = &self.cache_path else {
            return Ok(());
        };
        if self.cache == vk::PipelineCache::null() {
            return Ok(());
        }
        let data = unsafe { self.device.device.get_pipeline_cache_data(self.cache) }?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        std::fs::write(&tmp, data)?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.into());
        }
        self.cache_dirty = false;
        Ok(())
    }

    pub fn compute(&mut self, code: &[u8]) -> Result<PipelineHandle> {
        self.compute_desc(&ComputePipelineDesc::new(code))
    }

    pub fn compute_desc(&mut self, desc: &ComputePipelineDesc<'_>) -> Result<PipelineHandle> {
        let entry = CString::new(desc.entry_point)?;
        let shader = Shader::new(&self.device, desc.code)?;
        let mut inline_mod = shader.inline_create_info();
        let packed_spec = PackedSpecialization::from_slice(desc.specialization);
        let spec_info = packed_spec.as_ref().map(PackedSpecialization::as_vk_info);
        let stage = shader.stage(
            vk::ShaderStageFlags::COMPUTE,
            &entry,
            spec_info.as_ref(),
            inline_mod.as_mut(),
        );
        let info = vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(self.layout);
        let result = unsafe {
            self.device
                .device
                .create_compute_pipelines(self.cache, &[info], None)
        };
        Self::track(&mut self.handles, &mut self.cache_dirty, result, "compute")
    }

    /// General graphics pipeline builder supporting color attachments, blending,
    /// depth/stencil configuration, raster state, MSAA, and Vertex or Task+Mesh stages.
    pub fn graphics(&mut self, desc: &GraphicsPipelineDesc<'_>) -> Result<PipelineHandle> {
        ensure!(
            desc.color_blends.is_empty() || desc.color_blends.len() == desc.color_formats.len(),
            "color_blends length ({}) must be 0 or match color_formats length ({})",
            desc.color_blends.len(),
            desc.color_formats.len()
        );
        let entry = CString::new(desc.entry_point)?;
        let (owned_shaders, is_vertex_pipeline) =
            compile_graphics_stages(&self.device, desc.stages)?;

        let packed_spec = PackedSpecialization::from_slice(desc.specialization);
        let spec_info = packed_spec.as_ref().map(PackedSpecialization::as_vk_info);
        let mut inline_mods: [Option<vk::ShaderModuleCreateInfo<'_>>; 3] = [None, None, None];
        for (slot, (_, shader)) in inline_mods.iter_mut().zip(owned_shaders.iter()) {
            *slot = shader.inline_create_info();
        }
        let stages: Vec<vk::PipelineShaderStageCreateInfo<'_>> = owned_shaders
            .iter()
            .zip(inline_mods.iter_mut())
            .map(|((flag, shader), inline_mod)| {
                shader.stage(*flag, &entry, spec_info.as_ref(), inline_mod.as_mut())
            })
            .collect();

        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let mut raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk_polygon_mode(desc.polygon_mode))
            .cull_mode(vk_cull_mode(desc.cull_mode))
            .front_face(vk_front_face(desc.front_face))
            .line_width(1.0);
        if let Some((constant, slope)) = desc.depth_bias {
            raster = raster
                .depth_bias_enable(true)
                .depth_bias_constant_factor(constant)
                .depth_bias_slope_factor(slope);
        }
        let msaa = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk_sample_count(desc.samples));
        let depth = vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(desc.depth_test)
            .depth_write_enable(desc.depth_write)
            .depth_compare_op(vk_compare_op(desc.depth_compare));

        let color_formats: Vec<vk::Format> =
            desc.color_formats.iter().copied().map(vk_format).collect();
        let blend_attachments: Vec<vk::PipelineColorBlendAttachmentState> =
            if desc.color_blends.is_empty() {
                vec![vk_color_blend_attachment(ColorBlendAttachment::opaque()); color_formats.len()]
            } else {
                desc.color_blends
                    .iter()
                    .copied()
                    .map(vk_color_blend_attachment)
                    .collect()
            };
        let blend =
            vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
        let states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&states);
        let mut rendering = vk::PipelineRenderingCreateInfo::default()
            .color_attachment_formats(&color_formats)
            .depth_attachment_format(vk_format(desc.depth_format));

        let mut info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&msaa)
            .depth_stencil_state(&depth)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(self.layout)
            .push(&mut rendering);

        // Mesh stages supply primitives directly and must omit vertex input and assembly states.
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        if is_vertex_pipeline {
            info = info
                .vertex_input_state(&vertex_input)
                .input_assembly_state(&assembly);
        }
        let result = unsafe {
            self.device
                .device
                .create_graphics_pipelines(self.cache, &[info], None)
        };
        Self::track(&mut self.handles, &mut self.cache_dirty, result, "graphics")
    }

    fn track(
        handles: &mut Vec<vk::Pipeline>,
        cache_dirty: &mut bool,
        result: Result<Vec<vk::Pipeline>, (Vec<vk::Pipeline>, vk::Result)>,
        kind: &str,
    ) -> Result<PipelineHandle> {
        let created = result.map_err(|(partial, err)| {
            // Vulkan can return successful handles alongside a batch error.
            handles.extend(partial.into_iter().filter(|p| *p != vk::Pipeline::null()));
            anyhow!("create {kind} pipeline failed: {err}")
        })?;
        let pipeline = created[0];
        handles.push(pipeline);
        *cache_dirty = true;
        Ok(from_vk_pipeline(pipeline))
    }
}

impl engine_rhi::RhiPipelineBuilder for PipelinePool {
    fn compute_desc(&mut self, desc: &ComputePipelineDesc<'_>) -> Result<PipelineHandle> {
        PipelinePool::compute_desc(self, desc)
    }

    fn graphics(&mut self, desc: &GraphicsPipelineDesc<'_>) -> Result<PipelineHandle> {
        PipelinePool::graphics(self, desc)
    }
}

impl Drop for PipelinePool {
    fn drop(&mut self) {
        if self.cache_dirty
            && let Err(err) = self.save_cache()
        {
            eprintln!("[PipelinePool] failed to persist pipeline cache: {err:#}");
        }
        for pipeline in self.handles.drain(..) {
            unsafe { self.device.device.destroy_pipeline(pipeline, None) }
        }
        if self.cache != vk::PipelineCache::null() {
            unsafe { self.device.device.destroy_pipeline_cache(self.cache, None) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BindlessHeap;
    use engine_rhi::{Format, RayTracingBackend};

    #[test]
    fn pipeline_pool_persists_cache_and_validates_graphics_blend_count() -> Result<()> {
        let device = VulkanDevice::new(false)?;
        let caps = device.capabilities();
        assert_eq!(caps.ray_tracing, device.ray_tracing_capabilities());

        let bindless = BindlessHeap::new(Arc::clone(&device))?;
        let cache_path = std::env::temp_dir().join(format!(
            "engine-rhi-pipeline-cache-{}.bin",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&cache_path);

        {
            let mut pool = PipelinePool::with_cache_path(
                Arc::clone(&device),
                bindless.pipeline_layout,
                cache_path.clone(),
            );
            // Mismatched color_blends count must fail cleanly before touching Vulkan.
            let bad = GraphicsPipelineDesc {
                stages: GraphicsShaderStages::Vertex {
                    vertex: &[],
                    fragment: None,
                },
                entry_point: "main",
                color_formats: &[Format::R8G8B8A8Unorm],
                color_blends: &[
                    ColorBlendAttachment::opaque(),
                    ColorBlendAttachment::alpha_blend(),
                ],
                depth_format: Format::Undefined,
                depth_test: false,
                depth_write: false,
                depth_compare: engine_rhi::CompareOp::GreaterOrEqual,
                cull_mode: engine_rhi::CullMode::None,
                front_face: engine_rhi::FrontFace::CounterClockwise,
                polygon_mode: engine_rhi::PolygonMode::Fill,
                samples: engine_rhi::SampleCount::Type1,
                depth_bias: None,
                specialization: &[],
            };
            assert!(pool.graphics(&bad).is_err());
            let spec = PackedSpecialization::from_slice(&[
                SpecializationEntry::bool(0, true),
                SpecializationEntry::u32(1, 64),
                SpecializationEntry::f32(2, 0.5),
            ])
            .expect("non-empty specialization");
            assert_eq!(spec.entries.len(), 3);
            assert_eq!(spec.data.len(), 12);
            assert_eq!(spec.entries[1].constant_id, 1);
            assert_eq!(spec.entries[1].offset, 4);
            pool.save_cache()?;
        }

        let bytes = std::fs::read(&cache_path)?;
        assert!(!bytes.is_empty(), "VkPipelineCache should serialize header");
        // Reload existing cache file cleanly.
        let _reloaded =
            PipelinePool::with_cache_path(device, bindless.pipeline_layout, cache_path.clone());
        let _ = std::fs::remove_file(&cache_path);
        Ok(())
    }
}
