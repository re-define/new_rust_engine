//! Opaque, backend-agnostic GPU resource handles (`u64`).

pub type DeviceSize = u64;

pub const WHOLE_SIZE: u64 = u64::MAX;
pub const REMAINING_MIP_LEVELS: u32 = u32::MAX;
pub const REMAINING_ARRAY_LAYERS: u32 = u32::MAX;

macro_rules! define_handle {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(u64);

        impl $name {
            pub const NULL: Self = Self(0);

            #[inline]
            pub const fn null() -> Self {
                Self(0)
            }

            #[inline]
            pub const fn is_null(self) -> bool {
                self.0 == 0
            }

            #[inline]
            pub const fn from_raw(raw: u64) -> Self {
                Self(raw)
            }

            #[inline]
            pub const fn as_raw(self) -> u64 {
                self.0
            }
        }
    };
}

define_handle!(
    /// Opaque handle to a GPU buffer resource.
    BufferHandle
);
define_handle!(
    /// Opaque handle to a GPU image resource.
    ImageHandle
);
define_handle!(
    /// Opaque handle to a GPU image view.
    ImageViewHandle
);
define_handle!(
    /// Opaque handle to a GPU texture sampler.
    SamplerHandle
);
define_handle!(
    /// Opaque handle to a compiled graphics or compute pipeline.
    PipelineHandle
);
define_handle!(
    /// Opaque handle to a pipeline binding layout.
    PipelineLayoutHandle
);
define_handle!(
    /// Opaque handle to a recorded primary or secondary command buffer.
    CommandBufferHandle
);
define_handle!(
    /// Opaque handle to a descriptor set / bindless table.
    DescriptorSetHandle
);
