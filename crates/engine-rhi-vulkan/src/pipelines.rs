//! Own a set of pipelines sharing the same bindless layout. A failed build
//! releases both the transient shader modules and all earlier pipelines.
use crate::VulkanDevice;
use anyhow::{Result, anyhow};
use ash::vk;
use std::sync::Arc;

pub enum RasterSource<'a> {
    Vertex(&'a [u8]),
    Mesh(&'a [u8]),
}

struct Shader<'a> {
    device: &'a VulkanDevice,
    handle: vk::ShaderModule,
}

impl<'a> Shader<'a> {
    fn new(device: &'a VulkanDevice, code: &[u8]) -> Result<Self> {
        Ok(Self {
            device,
            handle: device.create_shader_module(code)?,
        })
    }

    fn stage(&self, stage: vk::ShaderStageFlags) -> vk::PipelineShaderStageCreateInfo<'static> {
        vk::PipelineShaderStageCreateInfo::default()
            .stage(stage)
            .module(self.handle)
            .name(c"main")
    }
}

impl Drop for Shader<'_> {
    fn drop(&mut self) {
        unsafe { self.device.device.destroy_shader_module(self.handle, None) }
    }
}

/// Returned handles are borrowed by render systems. Keep the pool alive
/// until every submission using its pipelines has completed.
pub struct PipelinePool {
    device: Arc<VulkanDevice>,
    layout: vk::PipelineLayout,
    handles: Vec<vk::Pipeline>,
}

impl PipelinePool {
    pub fn new(device: Arc<VulkanDevice>, layout: vk::PipelineLayout) -> Self {
        Self {
            device,
            layout,
            handles: Vec::new(),
        }
    }

    pub fn compute(&mut self, code: &[u8]) -> Result<vk::Pipeline> {
        let shader = Shader::new(&self.device, code)?;
        let info = vk::ComputePipelineCreateInfo::default()
            .stage(shader.stage(vk::ShaderStageFlags::COMPUTE))
            .layout(self.layout);
        let result = unsafe {
            self.device
                .device
                .create_compute_pipelines(vk::PipelineCache::null(), &[info], None)
        };
        Self::track(&mut self.handles, result, "compute")
    }

    /// Visibility and shadow rasterizers have no color attachments. Depth
    /// uses reverse Z, or UNDEFINED when a shader writes the depth atlas.
    pub fn raster(
        &mut self,
        source: RasterSource<'_>,
        fragment: Option<&[u8]>,
        depth_format: vk::Format,
    ) -> Result<vk::Pipeline> {
        let (stage, code) = match source {
            RasterSource::Vertex(code) => (vk::ShaderStageFlags::VERTEX, code),
            RasterSource::Mesh(code) => (vk::ShaderStageFlags::MESH_EXT, code),
        };
        let shader = Shader::new(&self.device, code)?;
        let fragment = fragment
            .map(|code| Shader::new(&self.device, code))
            .transpose()?;
        let mut stages = [
            shader.stage(stage),
            vk::PipelineShaderStageCreateInfo::default(),
        ];
        if let Some(fs) = &fragment {
            stages[1] = fs.stage(vk::ShaderStageFlags::FRAGMENT);
        }

        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            .cull_mode(vk::CullModeFlags::NONE)
            .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
            .line_width(1.0);
        let msaa = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let depth = vk::PipelineDepthStencilStateCreateInfo::default()
            .depth_test_enable(depth_format != vk::Format::UNDEFINED)
            .depth_write_enable(depth_format != vk::Format::UNDEFINED)
            .depth_compare_op(vk::CompareOp::GREATER_OR_EQUAL);
        let blend = vk::PipelineColorBlendStateCreateInfo::default();
        let states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&states);
        let mut rendering =
            vk::PipelineRenderingCreateInfo::default().depth_attachment_format(depth_format);
        let mut info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages[..1 + usize::from(fragment.is_some())])
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&msaa)
            .depth_stencil_state(&depth)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(self.layout)
            .push_next(&mut rendering);

        // Mesh stages supply primitives directly and must omit both states.
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        if stage == vk::ShaderStageFlags::VERTEX {
            info = info
                .vertex_input_state(&vertex_input)
                .input_assembly_state(&assembly);
        }
        let result = unsafe {
            self.device
                .device
                .create_graphics_pipelines(vk::PipelineCache::null(), &[info], None)
        };
        Self::track(&mut self.handles, result, "graphics")
    }

    fn track(
        handles: &mut Vec<vk::Pipeline>,
        result: Result<Vec<vk::Pipeline>, (Vec<vk::Pipeline>, vk::Result)>,
        kind: &str,
    ) -> Result<vk::Pipeline> {
        let created = result.map_err(|(partial, err)| {
            // Vulkan can return successful handles alongside a batch error.
            handles.extend(partial.into_iter().filter(|p| *p != vk::Pipeline::null()));
            anyhow!("create {kind} pipeline failed: {err}")
        })?;
        let pipeline = created[0];
        handles.push(pipeline);
        Ok(pipeline)
    }
}

impl Drop for PipelinePool {
    fn drop(&mut self) {
        for pipeline in self.handles.drain(..) {
            unsafe { self.device.device.destroy_pipeline(pipeline, None) }
        }
    }
}
