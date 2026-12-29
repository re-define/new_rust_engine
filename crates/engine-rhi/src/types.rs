//! Backend-agnostic RHI scalar types, formats, layouts, and bitflag masks.

use std::ops::{BitOr, BitOrAssign};

macro_rules! define_flags {
    ($(#[$meta:meta])* $name:ident($repr:ty) { $($const_name:ident = $val:expr;)* }) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name($repr);

        impl $name {
            $(pub const $const_name: Self = Self($val);)*

            #[inline]
            pub const fn as_raw(self) -> $repr {
                self.0
            }

            #[inline]
            pub const fn is_empty(self) -> bool {
                self.0 == 0
            }

            #[inline]
            pub const fn contains(self, other: Self) -> bool {
                (self.0 & other.0) == other.0
            }

            #[inline]
            pub const fn intersects(self, other: Self) -> bool {
                (self.0 & other.0) != 0
            }
        }

        impl BitOr for $name {
            type Output = Self;
            #[inline]
            fn bitor(self, rhs: Self) -> Self {
                Self(self.0 | rhs.0)
            }
        }

        impl BitOrAssign for $name {
            #[inline]
            fn bitor_assign(&mut self, rhs: Self) {
                self.0 |= rhs.0;
            }
        }
    };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Extent2D {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Extent3D {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Offset2D {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Offset3D {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect2D {
    pub offset: Offset2D,
    pub extent: Extent2D,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Format {
    #[default]
    Undefined,
    R8Unorm,
    R8G8Unorm,
    R8G8B8A8Unorm,
    R8G8B8A8Srgb,
    B8G8R8A8Unorm,
    B8G8R8A8Srgb,
    A2B10G10R10UnormPack32,
    B10G11R11UfloatPack32,
    R16Sfloat,
    R16G16Sfloat,
    R16G16B16A16Sfloat,
    R32Uint,
    R32G32Uint,
    R32Sfloat,
    R32G32Sfloat,
    R32G32B32Sfloat,
    R32G32B32A32Sfloat,
    D32Sfloat,
    D32SfloatS8Uint,
    D24UnormS8Uint,
    Bc5UnormBlock,
    Bc7UnormBlock,
    Bc7SrgbBlock,
    /// Backend-specific raw format code (e.g. uncommon swapchain surface formats).
    Custom(i32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MemoryLocation {
    #[default]
    Unknown,
    GpuOnly,
    CpuToGpu,
    GpuToCpu,
}

define_flags!(
    BufferUsage(u32) {
        TRANSFER_SRC = 1 << 0;
        TRANSFER_DST = 1 << 1;
        UNIFORM_BUFFER = 1 << 2;
        STORAGE_BUFFER = 1 << 3;
        INDEX_BUFFER = 1 << 4;
        VERTEX_BUFFER = 1 << 5;
        INDIRECT_BUFFER = 1 << 6;
        SHADER_DEVICE_ADDRESS = 1 << 7;
        ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY = 1 << 8;
        ACCELERATION_STRUCTURE_STORAGE = 1 << 9;
    }
);

define_flags!(
    ImageUsage(u32) {
        TRANSFER_SRC = 1 << 0;
        TRANSFER_DST = 1 << 1;
        SAMPLED = 1 << 2;
        STORAGE = 1 << 3;
        COLOR_ATTACHMENT = 1 << 4;
        DEPTH_STENCIL_ATTACHMENT = 1 << 5;
    }
);

define_flags!(
    ImageAspect(u32) {
        COLOR = 1 << 0;
        DEPTH = 1 << 1;
        STENCIL = 1 << 2;
    }
);

define_flags!(
    ShaderStage(u32) {
        VERTEX = 1 << 0;
        FRAGMENT = 1 << 1;
        COMPUTE = 1 << 2;
        TASK = 1 << 3;
        MESH = 1 << 4;
        ALL_GRAPHICS = (1 << 0) | (1 << 1) | (1 << 3) | (1 << 4);
        ALL = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3) | (1 << 4);
    }
);

define_flags!(
    StageFlags(u64) {
        NONE = 0;
        TOP_OF_PIPE = 1 << 0;
        DRAW_INDIRECT = 1 << 1;
        VERTEX_SHADER = 1 << 2;
        FRAGMENT_SHADER = 1 << 3;
        EARLY_FRAGMENT_TESTS = 1 << 4;
        LATE_FRAGMENT_TESTS = 1 << 5;
        COLOR_ATTACHMENT_OUTPUT = 1 << 6;
        COMPUTE_SHADER = 1 << 7;
        ALL_TRANSFER = 1 << 8;
        TRANSFER = Self::ALL_TRANSFER.0;
        COPY = 1 << 9;
        ALL_GRAPHICS = 1 << 10;
        ALL_COMMANDS = 1 << 11;
        ACCELERATION_STRUCTURE_BUILD = 1 << 12;
        MESH_SHADER = 1 << 13;
        TASK_SHADER = 1 << 14;
    }
);

define_flags!(
    AccessFlags(u64) {
        NONE = 0;
        INDIRECT_COMMAND_READ = 1 << 0;
        INDEX_READ = 1 << 1;
        VERTEX_ATTRIBUTE_READ = 1 << 2;
        UNIFORM_READ = 1 << 3;
        SHADER_READ = 1 << 4;
        SHADER_WRITE = 1 << 5;
        SHADER_SAMPLED_READ = 1 << 6;
        SHADER_STORAGE_READ = 1 << 7;
        SHADER_STORAGE_WRITE = 1 << 8;
        COLOR_ATTACHMENT_READ = 1 << 9;
        COLOR_ATTACHMENT_WRITE = 1 << 10;
        DEPTH_STENCIL_ATTACHMENT_READ = 1 << 11;
        DEPTH_STENCIL_ATTACHMENT_WRITE = 1 << 12;
        TRANSFER_READ = 1 << 13;
        TRANSFER_WRITE = 1 << 14;
        MEMORY_READ = 1 << 15;
        MEMORY_WRITE = 1 << 16;
        ACCELERATION_STRUCTURE_READ = 1 << 17;
        ACCELERATION_STRUCTURE_WRITE = 1 << 18;
    }
);

define_flags!(
    GeometryInstanceFlags(u32) {
        NONE = 0;
        TRIANGLE_FACING_CULL_DISABLE = 1 << 0;
        TRIANGLE_FLIP_FACING = 1 << 1;
        FORCE_OPAQUE = 1 << 2;
        FORCE_NO_OPAQUE = 1 << 3;
    }
);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ImageLayout {
    #[default]
    Undefined,
    General,
    ColorAttachmentOptimal,
    DepthStencilAttachmentOptimal,
    DepthStencilReadOnlyOptimal,
    ShaderReadOnlyOptimal,
    TransferSrcOptimal,
    TransferDstOptimal,
    DepthAttachmentOptimal,
    DepthReadOnlyOptimal,
    PresentSrc,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IndexType {
    #[default]
    Uint16,
    Uint32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadOp {
    #[default]
    Load,
    Clear,
    DontCare,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StoreOp {
    #[default]
    Store,
    DontCare,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClearColorValue {
    Float([f32; 4]),
}

impl Default for ClearColorValue {
    fn default() -> Self {
        Self::Float([0.0; 4])
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ClearDepthStencilValue {
    pub depth: f32,
    pub stencil: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClearValue {
    Color(ClearColorValue),
    DepthStencil(ClearDepthStencilValue),
}

impl Default for ClearValue {
    fn default() -> Self {
        Self::Color(ClearColorValue::default())
    }
}

impl ClearValue {
    #[inline]
    pub const fn color_f32(rgba: [f32; 4]) -> Self {
        Self::Color(ClearColorValue::Float(rgba))
    }

    #[inline]
    pub const fn depth_stencil(depth: f32, stencil: u32) -> Self {
        Self::DepthStencil(ClearDepthStencilValue { depth, stencil })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BufferCopy {
    pub src_offset: u64,
    pub dst_offset: u64,
    pub size: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BufferImageCopy {
    pub buffer_offset: u64,
    pub mip_level: u32,
    pub base_array_layer: u32,
    pub layer_count: u32,
    pub aspect: ImageAspect,
    pub offset: Offset3D,
    pub extent: Extent3D,
}

impl BufferImageCopy {
    pub const fn color_2d(buffer_offset: u64, width: u32, height: u32) -> Self {
        Self {
            buffer_offset,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
            aspect: ImageAspect::COLOR,
            offset: Offset3D { x: 0, y: 0, z: 0 },
            extent: Extent3D {
                width,
                height,
                depth: 1,
            },
        }
    }
}

/// Inline zero-allocation push constant payload matching the Vulkan 1.3 minimum
/// guaranteed 128-byte push constant budget (eliminates per-dispatch heap `Vec<u8>` allocations).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PushConstants {
    data: [u8; Self::MAX_BYTES],
    len: u8,
}

impl Default for PushConstants {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl PushConstants {
    pub const MAX_BYTES: usize = 128;

    pub const EMPTY: Self = Self {
        data: [0u8; Self::MAX_BYTES],
        len: 0,
    };

    /// # Panics
    /// Panics when the payload exceeds the push constant budget. Truncation would silently
    /// change the shader interface on release builds.
    #[inline]
    pub fn from_bytes(bytes: &[u8]) -> Self {
        assert!(
            bytes.len() <= Self::MAX_BYTES,
            "push constants ({} B) exceed {} B limit",
            bytes.len(),
            Self::MAX_BYTES
        );
        let len = bytes.len();
        let mut data = [0u8; Self::MAX_BYTES];
        data[..len].copy_from_slice(bytes);
        Self {
            data,
            len: len as u8,
        }
    }

    #[inline]
    pub fn from_pod<T: bytemuck::Pod>(value: &T) -> Self {
        const { assert!(size_of::<T>() <= PushConstants::MAX_BYTES) };
        Self::from_bytes(bytemuck::bytes_of(value))
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.data[..self.len as usize]
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}
