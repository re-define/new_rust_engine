//! Zero-overhead conversions between backend-agnostic `engine-rhi` types and `ash::vk` / `gpu-allocator`.

use ash::vk::{self, Handle};
use engine_rhi::*;

#[inline]
pub(crate) fn vk_buffer(h: BufferHandle) -> vk::Buffer {
    vk::Buffer::from_raw(h.as_raw())
}
#[inline]
pub(crate) fn from_vk_buffer(h: vk::Buffer) -> BufferHandle {
    BufferHandle::from_raw(h.as_raw())
}

#[inline]
pub(crate) fn vk_image(h: ImageHandle) -> vk::Image {
    vk::Image::from_raw(h.as_raw())
}
#[inline]
pub(crate) fn from_vk_image(h: vk::Image) -> ImageHandle {
    ImageHandle::from_raw(h.as_raw())
}

#[inline]
pub(crate) fn vk_image_view(h: ImageViewHandle) -> vk::ImageView {
    vk::ImageView::from_raw(h.as_raw())
}
#[inline]
pub(crate) fn from_vk_image_view(h: vk::ImageView) -> ImageViewHandle {
    ImageViewHandle::from_raw(h.as_raw())
}

#[inline]
pub(crate) fn vk_sampler(h: SamplerHandle) -> vk::Sampler {
    vk::Sampler::from_raw(h.as_raw())
}
#[inline]
pub(crate) fn from_vk_sampler(h: vk::Sampler) -> SamplerHandle {
    SamplerHandle::from_raw(h.as_raw())
}

#[inline]
pub(crate) fn vk_pipeline(h: PipelineHandle) -> vk::Pipeline {
    vk::Pipeline::from_raw(h.as_raw())
}
#[inline]
pub(crate) fn from_vk_pipeline(h: vk::Pipeline) -> PipelineHandle {
    PipelineHandle::from_raw(h.as_raw())
}

#[inline]
pub(crate) fn vk_pipeline_layout(h: PipelineLayoutHandle) -> vk::PipelineLayout {
    vk::PipelineLayout::from_raw(h.as_raw())
}
#[inline]
pub(crate) fn from_vk_pipeline_layout(h: vk::PipelineLayout) -> PipelineLayoutHandle {
    PipelineLayoutHandle::from_raw(h.as_raw())
}

#[inline]
pub(crate) fn vk_cmd(h: CommandBufferHandle) -> vk::CommandBuffer {
    vk::CommandBuffer::from_raw(h.as_raw())
}
#[inline]
pub(crate) fn from_vk_cmd(h: vk::CommandBuffer) -> CommandBufferHandle {
    CommandBufferHandle::from_raw(h.as_raw())
}

#[inline]
pub(crate) fn vk_descriptor_set(h: DescriptorSetHandle) -> vk::DescriptorSet {
    vk::DescriptorSet::from_raw(h.as_raw())
}
#[inline]
pub(crate) fn from_vk_descriptor_set(h: vk::DescriptorSet) -> DescriptorSetHandle {
    DescriptorSetHandle::from_raw(h.as_raw())
}

#[inline]
pub(crate) fn vk_extent2d(e: Extent2D) -> vk::Extent2D {
    vk::Extent2D {
        width: e.width,
        height: e.height,
    }
}
#[inline]
pub(crate) fn from_vk_extent2d(e: vk::Extent2D) -> Extent2D {
    Extent2D {
        width: e.width,
        height: e.height,
    }
}

#[inline]
pub(crate) fn vk_extent3d(e: Extent3D) -> vk::Extent3D {
    vk::Extent3D {
        width: e.width,
        height: e.height,
        depth: e.depth,
    }
}

#[inline]
pub(crate) fn vk_rect2d(r: Rect2D) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D {
            x: r.offset.x,
            y: r.offset.y,
        },
        extent: vk_extent2d(r.extent),
    }
}

#[inline]
pub(crate) fn vk_format(f: Format) -> vk::Format {
    match f {
        Format::Undefined => vk::Format::UNDEFINED,
        Format::R8Unorm => vk::Format::R8_UNORM,
        Format::R8G8Unorm => vk::Format::R8G8_UNORM,
        Format::R8G8B8A8Unorm => vk::Format::R8G8B8A8_UNORM,
        Format::R8G8B8A8Srgb => vk::Format::R8G8B8A8_SRGB,
        Format::B8G8R8A8Unorm => vk::Format::B8G8R8A8_UNORM,
        Format::B8G8R8A8Srgb => vk::Format::B8G8R8A8_SRGB,
        Format::A2B10G10R10UnormPack32 => vk::Format::A2B10G10R10_UNORM_PACK32,
        Format::R16Sfloat => vk::Format::R16_SFLOAT,
        Format::R16G16Sfloat => vk::Format::R16G16_SFLOAT,
        Format::R16G16B16A16Sfloat => vk::Format::R16G16B16A16_SFLOAT,
        Format::R32Uint => vk::Format::R32_UINT,
        Format::R32G32Uint => vk::Format::R32G32_UINT,
        Format::R32Sfloat => vk::Format::R32_SFLOAT,
        Format::R32G32Sfloat => vk::Format::R32G32_SFLOAT,
        Format::R32G32B32Sfloat => vk::Format::R32G32B32_SFLOAT,
        Format::R32G32B32A32Sfloat => vk::Format::R32G32B32A32_SFLOAT,
        Format::D32Sfloat => vk::Format::D32_SFLOAT,
        Format::D32SfloatS8Uint => vk::Format::D32_SFLOAT_S8_UINT,
        Format::D24UnormS8Uint => vk::Format::D24_UNORM_S8_UINT,
        Format::Bc5UnormBlock => vk::Format::BC5_UNORM_BLOCK,
        Format::Bc7UnormBlock => vk::Format::BC7_UNORM_BLOCK,
        Format::Bc7SrgbBlock => vk::Format::BC7_SRGB_BLOCK,
        Format::Custom(raw) => vk::Format::from_raw(raw),
    }
}

#[inline]
pub(crate) fn from_vk_format(f: vk::Format) -> Format {
    match f {
        vk::Format::UNDEFINED => Format::Undefined,
        vk::Format::R8_UNORM => Format::R8Unorm,
        vk::Format::R8G8_UNORM => Format::R8G8Unorm,
        vk::Format::R8G8B8A8_UNORM => Format::R8G8B8A8Unorm,
        vk::Format::R8G8B8A8_SRGB => Format::R8G8B8A8Srgb,
        vk::Format::B8G8R8A8_UNORM => Format::B8G8R8A8Unorm,
        vk::Format::B8G8R8A8_SRGB => Format::B8G8R8A8Srgb,
        vk::Format::A2B10G10R10_UNORM_PACK32 => Format::A2B10G10R10UnormPack32,
        vk::Format::R16_SFLOAT => Format::R16Sfloat,
        vk::Format::R16G16_SFLOAT => Format::R16G16Sfloat,
        vk::Format::R16G16B16A16_SFLOAT => Format::R16G16B16A16Sfloat,
        vk::Format::R32_UINT => Format::R32Uint,
        vk::Format::R32G32_UINT => Format::R32G32Uint,
        vk::Format::R32_SFLOAT => Format::R32Sfloat,
        vk::Format::R32G32_SFLOAT => Format::R32G32Sfloat,
        vk::Format::R32G32B32_SFLOAT => Format::R32G32B32Sfloat,
        vk::Format::R32G32B32A32_SFLOAT => Format::R32G32B32A32Sfloat,
        vk::Format::D32_SFLOAT => Format::D32Sfloat,
        vk::Format::D32_SFLOAT_S8_UINT => Format::D32SfloatS8Uint,
        vk::Format::D24_UNORM_S8_UINT => Format::D24UnormS8Uint,
        vk::Format::BC5_UNORM_BLOCK => Format::Bc5UnormBlock,
        vk::Format::BC7_UNORM_BLOCK => Format::Bc7UnormBlock,
        vk::Format::BC7_SRGB_BLOCK => Format::Bc7SrgbBlock,
        other => Format::Custom(other.as_raw()),
    }
}

#[inline]
pub(crate) fn gpu_memory_location(loc: MemoryLocation) -> gpu_allocator::MemoryLocation {
    match loc {
        MemoryLocation::Unknown => gpu_allocator::MemoryLocation::Unknown,
        MemoryLocation::GpuOnly => gpu_allocator::MemoryLocation::GpuOnly,
        MemoryLocation::CpuToGpu => gpu_allocator::MemoryLocation::CpuToGpu,
        MemoryLocation::GpuToCpu => gpu_allocator::MemoryLocation::GpuToCpu,
    }
}

#[inline]
pub(crate) fn vk_buffer_usage(u: BufferUsage) -> vk::BufferUsageFlags {
    let mut out = vk::BufferUsageFlags::empty();
    if u.contains(BufferUsage::TRANSFER_SRC) {
        out |= vk::BufferUsageFlags::TRANSFER_SRC;
    }
    if u.contains(BufferUsage::TRANSFER_DST) {
        out |= vk::BufferUsageFlags::TRANSFER_DST;
    }
    if u.contains(BufferUsage::UNIFORM_BUFFER) {
        out |= vk::BufferUsageFlags::UNIFORM_BUFFER;
    }
    if u.contains(BufferUsage::STORAGE_BUFFER) {
        out |= vk::BufferUsageFlags::STORAGE_BUFFER;
    }
    if u.contains(BufferUsage::INDEX_BUFFER) {
        out |= vk::BufferUsageFlags::INDEX_BUFFER;
    }
    if u.contains(BufferUsage::VERTEX_BUFFER) {
        out |= vk::BufferUsageFlags::VERTEX_BUFFER;
    }
    if u.contains(BufferUsage::INDIRECT_BUFFER) {
        out |= vk::BufferUsageFlags::INDIRECT_BUFFER;
    }
    if u.contains(BufferUsage::SHADER_DEVICE_ADDRESS) {
        out |= vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS;
    }
    if u.contains(BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY) {
        out |= vk::BufferUsageFlags::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_KHR;
    }
    if u.contains(BufferUsage::ACCELERATION_STRUCTURE_STORAGE) {
        out |= vk::BufferUsageFlags::ACCELERATION_STRUCTURE_STORAGE_KHR;
    }
    out
}

#[inline]
pub(crate) fn vk_image_usage(u: ImageUsage) -> vk::ImageUsageFlags {
    let mut out = vk::ImageUsageFlags::empty();
    if u.contains(ImageUsage::TRANSFER_SRC) {
        out |= vk::ImageUsageFlags::TRANSFER_SRC;
    }
    if u.contains(ImageUsage::TRANSFER_DST) {
        out |= vk::ImageUsageFlags::TRANSFER_DST;
    }
    if u.contains(ImageUsage::SAMPLED) {
        out |= vk::ImageUsageFlags::SAMPLED;
    }
    if u.contains(ImageUsage::STORAGE) {
        out |= vk::ImageUsageFlags::STORAGE;
    }
    if u.contains(ImageUsage::COLOR_ATTACHMENT) {
        out |= vk::ImageUsageFlags::COLOR_ATTACHMENT;
    }
    if u.contains(ImageUsage::DEPTH_STENCIL_ATTACHMENT) {
        out |= vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT;
    }
    out
}

#[inline]
pub(crate) fn vk_image_aspect(a: ImageAspect) -> vk::ImageAspectFlags {
    let mut out = vk::ImageAspectFlags::empty();
    if a.contains(ImageAspect::COLOR) {
        out |= vk::ImageAspectFlags::COLOR;
    }
    if a.contains(ImageAspect::DEPTH) {
        out |= vk::ImageAspectFlags::DEPTH;
    }
    if a.contains(ImageAspect::STENCIL) {
        out |= vk::ImageAspectFlags::STENCIL;
    }
    out
}

#[inline]
pub(crate) fn vk_shader_stage(s: ShaderStage) -> vk::ShaderStageFlags {
    if s == ShaderStage::ALL {
        return vk::ShaderStageFlags::ALL;
    }
    let mut out = vk::ShaderStageFlags::empty();
    if s.contains(ShaderStage::VERTEX) {
        out |= vk::ShaderStageFlags::VERTEX;
    }
    if s.contains(ShaderStage::FRAGMENT) {
        out |= vk::ShaderStageFlags::FRAGMENT;
    }
    if s.contains(ShaderStage::COMPUTE) {
        out |= vk::ShaderStageFlags::COMPUTE;
    }
    if s.contains(ShaderStage::TASK) {
        out |= vk::ShaderStageFlags::TASK_EXT;
    }
    if s.contains(ShaderStage::MESH) {
        out |= vk::ShaderStageFlags::MESH_EXT;
    }
    out
}

#[inline]
pub(crate) fn vk_stage_flags(s: StageFlags) -> vk::PipelineStageFlags2 {
    let mut out = vk::PipelineStageFlags2::NONE;
    if s.contains(StageFlags::TOP_OF_PIPE) {
        out |= vk::PipelineStageFlags2::TOP_OF_PIPE;
    }
    if s.contains(StageFlags::DRAW_INDIRECT) {
        out |= vk::PipelineStageFlags2::DRAW_INDIRECT;
    }
    if s.contains(StageFlags::VERTEX_SHADER) {
        out |= vk::PipelineStageFlags2::VERTEX_SHADER;
    }
    if s.contains(StageFlags::FRAGMENT_SHADER) {
        out |= vk::PipelineStageFlags2::FRAGMENT_SHADER;
    }
    if s.contains(StageFlags::EARLY_FRAGMENT_TESTS) {
        out |= vk::PipelineStageFlags2::EARLY_FRAGMENT_TESTS;
    }
    if s.contains(StageFlags::LATE_FRAGMENT_TESTS) {
        out |= vk::PipelineStageFlags2::LATE_FRAGMENT_TESTS;
    }
    if s.contains(StageFlags::COLOR_ATTACHMENT_OUTPUT) {
        out |= vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT;
    }
    if s.contains(StageFlags::COMPUTE_SHADER) {
        out |= vk::PipelineStageFlags2::COMPUTE_SHADER;
    }
    if s.contains(StageFlags::ALL_TRANSFER) {
        out |= vk::PipelineStageFlags2::ALL_TRANSFER;
    }
    if s.contains(StageFlags::COPY) {
        out |= vk::PipelineStageFlags2::COPY;
    }
    if s.contains(StageFlags::ALL_GRAPHICS) {
        out |= vk::PipelineStageFlags2::ALL_GRAPHICS;
    }
    if s.contains(StageFlags::ALL_COMMANDS) {
        out |= vk::PipelineStageFlags2::ALL_COMMANDS;
    }
    if s.contains(StageFlags::ACCELERATION_STRUCTURE_BUILD) {
        out |= vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR;
    }
    if s.contains(StageFlags::MESH_SHADER) {
        out |= vk::PipelineStageFlags2::MESH_SHADER_EXT;
    }
    if s.contains(StageFlags::TASK_SHADER) {
        out |= vk::PipelineStageFlags2::TASK_SHADER_EXT;
    }
    out
}

#[inline]
pub(crate) fn vk_access_flags(a: AccessFlags) -> vk::AccessFlags2 {
    let mut out = vk::AccessFlags2::NONE;
    if a.contains(AccessFlags::INDIRECT_COMMAND_READ) {
        out |= vk::AccessFlags2::INDIRECT_COMMAND_READ;
    }
    if a.contains(AccessFlags::INDEX_READ) {
        out |= vk::AccessFlags2::INDEX_READ;
    }
    if a.contains(AccessFlags::VERTEX_ATTRIBUTE_READ) {
        out |= vk::AccessFlags2::VERTEX_ATTRIBUTE_READ;
    }
    if a.contains(AccessFlags::UNIFORM_READ) {
        out |= vk::AccessFlags2::UNIFORM_READ;
    }
    if a.contains(AccessFlags::SHADER_READ) {
        out |= vk::AccessFlags2::SHADER_READ;
    }
    if a.contains(AccessFlags::SHADER_WRITE) {
        out |= vk::AccessFlags2::SHADER_WRITE;
    }
    if a.contains(AccessFlags::SHADER_SAMPLED_READ) {
        out |= vk::AccessFlags2::SHADER_SAMPLED_READ;
    }
    if a.contains(AccessFlags::SHADER_STORAGE_READ) {
        out |= vk::AccessFlags2::SHADER_STORAGE_READ;
    }
    if a.contains(AccessFlags::SHADER_STORAGE_WRITE) {
        out |= vk::AccessFlags2::SHADER_STORAGE_WRITE;
    }
    if a.contains(AccessFlags::COLOR_ATTACHMENT_READ) {
        out |= vk::AccessFlags2::COLOR_ATTACHMENT_READ;
    }
    if a.contains(AccessFlags::COLOR_ATTACHMENT_WRITE) {
        out |= vk::AccessFlags2::COLOR_ATTACHMENT_WRITE;
    }
    if a.contains(AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ) {
        out |= vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_READ;
    }
    if a.contains(AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE) {
        out |= vk::AccessFlags2::DEPTH_STENCIL_ATTACHMENT_WRITE;
    }
    if a.contains(AccessFlags::TRANSFER_READ) {
        out |= vk::AccessFlags2::TRANSFER_READ;
    }
    if a.contains(AccessFlags::TRANSFER_WRITE) {
        out |= vk::AccessFlags2::TRANSFER_WRITE;
    }
    if a.contains(AccessFlags::MEMORY_READ) {
        out |= vk::AccessFlags2::MEMORY_READ;
    }
    if a.contains(AccessFlags::MEMORY_WRITE) {
        out |= vk::AccessFlags2::MEMORY_WRITE;
    }
    if a.contains(AccessFlags::ACCELERATION_STRUCTURE_READ) {
        out |= vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR;
    }
    if a.contains(AccessFlags::ACCELERATION_STRUCTURE_WRITE) {
        out |= vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR;
    }
    out
}

#[inline]
pub(crate) fn vk_image_layout(l: ImageLayout) -> vk::ImageLayout {
    match l {
        ImageLayout::Undefined => vk::ImageLayout::UNDEFINED,
        ImageLayout::General => vk::ImageLayout::GENERAL,
        ImageLayout::ColorAttachmentOptimal => vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        ImageLayout::DepthStencilAttachmentOptimal => {
            vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL
        }
        ImageLayout::DepthStencilReadOnlyOptimal => {
            vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL
        }
        ImageLayout::ShaderReadOnlyOptimal => vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        ImageLayout::TransferSrcOptimal => vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
        ImageLayout::TransferDstOptimal => vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        ImageLayout::DepthAttachmentOptimal => vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL,
        ImageLayout::DepthReadOnlyOptimal => vk::ImageLayout::DEPTH_READ_ONLY_OPTIMAL,
        ImageLayout::PresentSrc => vk::ImageLayout::PRESENT_SRC_KHR,
    }
}

#[inline]
pub(crate) fn vk_index_type(t: IndexType) -> vk::IndexType {
    match t {
        IndexType::Uint16 => vk::IndexType::UINT16,
        IndexType::Uint32 => vk::IndexType::UINT32,
    }
}

#[inline]
pub(crate) fn vk_load_op(op: LoadOp) -> vk::AttachmentLoadOp {
    match op {
        LoadOp::Load => vk::AttachmentLoadOp::LOAD,
        LoadOp::Clear => vk::AttachmentLoadOp::CLEAR,
        LoadOp::DontCare => vk::AttachmentLoadOp::DONT_CARE,
    }
}

#[inline]
pub(crate) fn vk_store_op(op: StoreOp) -> vk::AttachmentStoreOp {
    match op {
        StoreOp::Store => vk::AttachmentStoreOp::STORE,
        StoreOp::DontCare => vk::AttachmentStoreOp::DONT_CARE,
    }
}

#[inline]
pub(crate) fn vk_clear_value(c: ClearValue) -> vk::ClearValue {
    match c {
        ClearValue::Color(ClearColorValue::Float(v)) => vk::ClearValue {
            color: vk::ClearColorValue { float32: v },
        },
        ClearValue::Color(ClearColorValue::Int(v)) => vk::ClearValue {
            color: vk::ClearColorValue { int32: v },
        },
        ClearValue::Color(ClearColorValue::Uint(v)) => vk::ClearValue {
            color: vk::ClearColorValue { uint32: v },
        },
        ClearValue::DepthStencil(ds) => vk::ClearValue {
            depth_stencil: vk::ClearDepthStencilValue {
                depth: ds.depth,
                stencil: ds.stencil,
            },
        },
    }
}

#[inline]
pub(crate) fn vk_compare_op(op: CompareOp) -> vk::CompareOp {
    match op {
        CompareOp::Never => vk::CompareOp::NEVER,
        CompareOp::Less => vk::CompareOp::LESS,
        CompareOp::Equal => vk::CompareOp::EQUAL,
        CompareOp::LessOrEqual => vk::CompareOp::LESS_OR_EQUAL,
        CompareOp::Greater => vk::CompareOp::GREATER,
        CompareOp::NotEqual => vk::CompareOp::NOT_EQUAL,
        CompareOp::GreaterOrEqual => vk::CompareOp::GREATER_OR_EQUAL,
        CompareOp::Always => vk::CompareOp::ALWAYS,
    }
}

#[inline]
pub(crate) fn vk_cull_mode(mode: CullMode) -> vk::CullModeFlags {
    match mode {
        CullMode::None => vk::CullModeFlags::NONE,
        CullMode::Front => vk::CullModeFlags::FRONT,
        CullMode::Back => vk::CullModeFlags::BACK,
        CullMode::FrontAndBack => vk::CullModeFlags::FRONT_AND_BACK,
    }
}

#[inline]
pub(crate) fn vk_front_face(face: FrontFace) -> vk::FrontFace {
    match face {
        FrontFace::CounterClockwise => vk::FrontFace::COUNTER_CLOCKWISE,
        FrontFace::Clockwise => vk::FrontFace::CLOCKWISE,
    }
}

#[inline]
pub(crate) fn vk_polygon_mode(mode: PolygonMode) -> vk::PolygonMode {
    match mode {
        PolygonMode::Fill => vk::PolygonMode::FILL,
        PolygonMode::Line => vk::PolygonMode::LINE,
        PolygonMode::Point => vk::PolygonMode::POINT,
    }
}

#[inline]
pub(crate) fn vk_sample_count(samples: SampleCount) -> vk::SampleCountFlags {
    match samples {
        SampleCount::Type1 => vk::SampleCountFlags::TYPE_1,
        SampleCount::Type2 => vk::SampleCountFlags::TYPE_2,
        SampleCount::Type4 => vk::SampleCountFlags::TYPE_4,
        SampleCount::Type8 => vk::SampleCountFlags::TYPE_8,
    }
}

#[inline]
pub(crate) fn vk_blend_factor(f: BlendFactor) -> vk::BlendFactor {
    match f {
        BlendFactor::Zero => vk::BlendFactor::ZERO,
        BlendFactor::One => vk::BlendFactor::ONE,
        BlendFactor::SrcColor => vk::BlendFactor::SRC_COLOR,
        BlendFactor::OneMinusSrcColor => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
        BlendFactor::DstColor => vk::BlendFactor::DST_COLOR,
        BlendFactor::OneMinusDstColor => vk::BlendFactor::ONE_MINUS_DST_COLOR,
        BlendFactor::SrcAlpha => vk::BlendFactor::SRC_ALPHA,
        BlendFactor::OneMinusSrcAlpha => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
        BlendFactor::DstAlpha => vk::BlendFactor::DST_ALPHA,
        BlendFactor::OneMinusDstAlpha => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
    }
}

#[inline]
pub(crate) fn vk_blend_op(op: BlendOp) -> vk::BlendOp {
    match op {
        BlendOp::Add => vk::BlendOp::ADD,
        BlendOp::Subtract => vk::BlendOp::SUBTRACT,
        BlendOp::ReverseSubtract => vk::BlendOp::REVERSE_SUBTRACT,
        BlendOp::Min => vk::BlendOp::MIN,
        BlendOp::Max => vk::BlendOp::MAX,
    }
}

#[inline]
pub(crate) fn vk_color_blend_attachment(
    a: ColorBlendAttachment,
) -> vk::PipelineColorBlendAttachmentState {
    vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(a.blend_enable)
        .src_color_blend_factor(vk_blend_factor(a.src_color))
        .dst_color_blend_factor(vk_blend_factor(a.dst_color))
        .color_blend_op(vk_blend_op(a.color_op))
        .src_alpha_blend_factor(vk_blend_factor(a.src_alpha))
        .dst_alpha_blend_factor(vk_blend_factor(a.dst_alpha))
        .alpha_blend_op(vk_blend_op(a.alpha_op))
        .color_write_mask(vk::ColorComponentFlags::from_raw(a.write_mask.as_raw()))
}

#[inline]
pub(crate) fn vk_present_mode(mode: PresentMode) -> vk::PresentModeKHR {
    match mode {
        PresentMode::Immediate => vk::PresentModeKHR::IMMEDIATE,
        PresentMode::Mailbox => vk::PresentModeKHR::MAILBOX,
        PresentMode::Fifo => vk::PresentModeKHR::FIFO,
        PresentMode::FifoRelaxed => vk::PresentModeKHR::FIFO_RELAXED,
    }
}

#[inline]
pub(crate) fn from_vk_present_mode(mode: vk::PresentModeKHR) -> PresentMode {
    match mode {
        vk::PresentModeKHR::IMMEDIATE => PresentMode::Immediate,
        vk::PresentModeKHR::MAILBOX => PresentMode::Mailbox,
        vk::PresentModeKHR::FIFO_RELAXED => PresentMode::FifoRelaxed,
        _ => PresentMode::Fifo,
    }
}

#[inline]
pub(crate) fn vk_color_space(cs: SurfaceColorSpace) -> vk::ColorSpaceKHR {
    match cs {
        SurfaceColorSpace::SrgbNonlinear => vk::ColorSpaceKHR::SRGB_NONLINEAR,
        SurfaceColorSpace::Hdr10St2084 => vk::ColorSpaceKHR::HDR10_ST2084_EXT,
        SurfaceColorSpace::ExtendedSrgbLinear => vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT,
    }
}

#[inline]
pub(crate) fn from_vk_color_space(cs: vk::ColorSpaceKHR) -> SurfaceColorSpace {
    match cs {
        vk::ColorSpaceKHR::HDR10_ST2084_EXT => SurfaceColorSpace::Hdr10St2084,
        vk::ColorSpaceKHR::EXTENDED_SRGB_LINEAR_EXT => SurfaceColorSpace::ExtendedSrgbLinear,
        _ => SurfaceColorSpace::SrgbNonlinear,
    }
}

/// Telemetry summary of Sync2 global memory barrier folding (`r.Vulkan.UseMemoryBarrierOpt`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BarrierFoldStats {
    pub input_barriers: usize,
    pub output_barriers: usize,
    pub folded_buffer_barriers: usize,
    pub folded_image_barriers: usize,
}

impl BarrierFoldStats {
    #[inline]
    pub const fn saved_barriers(self) -> usize {
        self.input_barriers.saturating_sub(self.output_barriers)
    }
}

/// Lower a logical `BarrierPlan` to minimal Vulkan 1.3 Synchronization2 structures using
/// global memory barrier folding:
/// - All `MemoryBarrierDesc`, all `BufferBarrierDesc` (no queue-family ownership transfer),
///   and all layout-preserving `ImageBarrierDesc` (`old_layout == new_layout`) merge their
///   `(src_stage, src_access, dst_stage, dst_access)` masks into a single `VkMemoryBarrier2`.
/// - Only actual image layout transitions (`old_layout != new_layout`) emit `VkImageMemoryBarrier2`.
pub(crate) fn build_vk_barriers_with_stats(
    plan: &BarrierPlan,
) -> (
    Vec<vk::MemoryBarrier2<'static>>,
    Vec<vk::ImageMemoryBarrier2<'static>>,
    Vec<vk::BufferMemoryBarrier2<'static>>,
    BarrierFoldStats,
) {
    let input_barriers =
        plan.memory_barriers.len() + plan.image_barriers.len() + plan.buffer_barriers.len();
    let mut has_global = false;
    let mut g_src_stage = vk::PipelineStageFlags2::NONE;
    let mut g_src_access = vk::AccessFlags2::NONE;
    let mut g_dst_stage = vk::PipelineStageFlags2::NONE;
    let mut g_dst_access = vk::AccessFlags2::NONE;

    for b in &plan.memory_barriers {
        has_global = true;
        g_src_stage |= vk_stage_flags(b.src_stage);
        g_src_access |= vk_access_flags(b.src_access);
        g_dst_stage |= vk_stage_flags(b.dst_stage);
        g_dst_access |= vk_access_flags(b.dst_access);
    }

    let mut folded_buffer_barriers = 0usize;
    for b in &plan.buffer_barriers {
        has_global = true;
        folded_buffer_barriers += 1;
        g_src_stage |= vk_stage_flags(b.src_stage);
        g_src_access |= vk_access_flags(b.src_access);
        g_dst_stage |= vk_stage_flags(b.dst_stage);
        g_dst_access |= vk_access_flags(b.dst_access);
    }

    let mut folded_image_barriers = 0usize;
    let mut img_barriers = Vec::with_capacity(plan.image_barriers.len());
    for b in &plan.image_barriers {
        if b.old_layout == b.new_layout {
            has_global = true;
            folded_image_barriers += 1;
            g_src_stage |= vk_stage_flags(b.src_stage);
            g_src_access |= vk_access_flags(b.src_access);
            g_dst_stage |= vk_stage_flags(b.dst_stage);
            g_dst_access |= vk_access_flags(b.dst_access);
        } else {
            img_barriers.push(
                vk::ImageMemoryBarrier2::default()
                    .src_stage_mask(vk_stage_flags(b.src_stage))
                    .src_access_mask(vk_access_flags(b.src_access))
                    .dst_stage_mask(vk_stage_flags(b.dst_stage))
                    .dst_access_mask(vk_access_flags(b.dst_access))
                    .old_layout(vk_image_layout(b.old_layout))
                    .new_layout(vk_image_layout(b.new_layout))
                    .image(vk_image(b.image))
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk_image_aspect(b.aspect),
                        base_mip_level: b.base_mip,
                        level_count: b.mip_count,
                        base_array_layer: b.base_layer,
                        layer_count: b.layer_count,
                    }),
            );
        }
    }

    let mem_barriers = if has_global {
        vec![
            vk::MemoryBarrier2::default()
                .src_stage_mask(g_src_stage)
                .src_access_mask(g_src_access)
                .dst_stage_mask(g_dst_stage)
                .dst_access_mask(g_dst_access),
        ]
    } else {
        Vec::new()
    };

    let output_barriers = mem_barriers.len() + img_barriers.len();
    let stats = BarrierFoldStats {
        input_barriers,
        output_barriers,
        folded_buffer_barriers,
        folded_image_barriers,
    };
    (mem_barriers, img_barriers, Vec::new(), stats)
}

pub(crate) fn build_vk_barriers(
    plan: &BarrierPlan,
) -> (
    Vec<vk::MemoryBarrier2<'static>>,
    Vec<vk::ImageMemoryBarrier2<'static>>,
    Vec<vk::BufferMemoryBarrier2<'static>>,
) {
    let (mem, img, buf, _) = build_vk_barriers_with_stats(plan);
    (mem, img, buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine_rhi::{
        BufferBarrierDesc, BufferHandle, ImageAspect, ImageBarrierDesc, ImageHandle, ImageLayout,
        MemoryBarrierDesc, WHOLE_SIZE,
    };

    #[test]
    fn sync2_folds_buffers_and_same_layout_images_into_single_memory_barrier() {
        let plan = BarrierPlan {
            memory_barriers: vec![MemoryBarrierDesc {
                src_stage: StageFlags::TRANSFER,
                src_access: AccessFlags::TRANSFER_WRITE,
                dst_stage: StageFlags::COMPUTE_SHADER,
                dst_access: AccessFlags::SHADER_READ,
            }],
            buffer_barriers: vec![
                BufferBarrierDesc {
                    buffer: BufferHandle::from_raw(1),
                    offset: 0,
                    size: WHOLE_SIZE,
                    src_stage: StageFlags::COMPUTE_SHADER,
                    src_access: AccessFlags::SHADER_STORAGE_WRITE,
                    dst_stage: StageFlags::DRAW_INDIRECT,
                    dst_access: AccessFlags::INDIRECT_COMMAND_READ,
                },
                BufferBarrierDesc {
                    buffer: BufferHandle::from_raw(2),
                    offset: 0,
                    size: WHOLE_SIZE,
                    src_stage: StageFlags::COMPUTE_SHADER,
                    src_access: AccessFlags::SHADER_STORAGE_WRITE,
                    dst_stage: StageFlags::VERTEX_SHADER,
                    dst_access: AccessFlags::SHADER_STORAGE_READ,
                },
            ],
            image_barriers: vec![
                // Same-layout UAV->UAV image barrier: must fold into global MemoryBarrier2.
                ImageBarrierDesc::full_range(
                    ImageHandle::from_raw(10),
                    ImageAspect::COLOR,
                    StageFlags::COMPUTE_SHADER,
                    AccessFlags::SHADER_STORAGE_WRITE,
                    StageFlags::COMPUTE_SHADER,
                    AccessFlags::SHADER_STORAGE_READ,
                    ImageLayout::General,
                    ImageLayout::General,
                ),
                // Layout transition: must remain a VkImageMemoryBarrier2.
                ImageBarrierDesc::full_range(
                    ImageHandle::from_raw(11),
                    ImageAspect::COLOR,
                    StageFlags::COLOR_ATTACHMENT_OUTPUT,
                    AccessFlags::COLOR_ATTACHMENT_WRITE,
                    StageFlags::FRAGMENT_SHADER,
                    AccessFlags::SHADER_SAMPLED_READ,
                    ImageLayout::ColorAttachmentOptimal,
                    ImageLayout::ShaderReadOnlyOptimal,
                ),
            ],
        };

        let (mem, img, buf, stats) = build_vk_barriers_with_stats(&plan);
        assert_eq!(stats.input_barriers, 5);
        assert_eq!(stats.output_barriers, 2);
        assert_eq!(stats.folded_buffer_barriers, 2);
        assert_eq!(stats.folded_image_barriers, 1);
        assert_eq!(stats.saved_barriers(), 3);
        assert_eq!(mem.len(), 1);
        assert_eq!(img.len(), 1);
        assert!(buf.is_empty());
        assert_eq!(img[0].old_layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
        assert_eq!(img[0].new_layout, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        assert!(
            mem[0].src_stage_mask.contains(
                vk::PipelineStageFlags2::TRANSFER | vk::PipelineStageFlags2::COMPUTE_SHADER
            )
        );
        assert!(mem[0].dst_stage_mask.contains(
            vk::PipelineStageFlags2::DRAW_INDIRECT
                | vk::PipelineStageFlags2::VERTEX_SHADER
                | vk::PipelineStageFlags2::COMPUTE_SHADER
        ));
    }
}
