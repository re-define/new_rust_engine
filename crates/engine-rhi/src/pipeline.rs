//! Backend-agnostic graphics and compute pipeline descriptors.

use crate::types::Format;
use std::ops::{BitOr, BitOrAssign};

/// Legacy two-stage raster source shorthand for depth-only visibility/shadow pipelines.
#[derive(Clone, Copy, Debug)]
pub enum RasterSource<'a> {
    Vertex(&'a [u8]),
    Mesh(&'a [u8]),
}

/// Complete shader stage configuration for a graphics pipeline (Vertex or optional Task + Mesh).
#[derive(Clone, Copy, Debug)]
pub enum GraphicsShaderStages<'a> {
    Vertex {
        vertex: &'a [u8],
        fragment: Option<&'a [u8]>,
    },
    Mesh {
        task: Option<&'a [u8]>,
        mesh: &'a [u8],
        fragment: Option<&'a [u8]>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CompareOp {
    Never,
    Less,
    Equal,
    LessOrEqual,
    Greater,
    NotEqual,
    #[default]
    GreaterOrEqual,
    Always,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CullMode {
    #[default]
    None,
    Front,
    Back,
    FrontAndBack,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FrontFace {
    #[default]
    CounterClockwise,
    Clockwise,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PolygonMode {
    #[default]
    Fill,
    Line,
    Point,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SampleCount {
    #[default]
    Type1,
    Type2,
    Type4,
    Type8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlendFactor {
    Zero,
    #[default]
    One,
    SrcColor,
    OneMinusSrcColor,
    DstColor,
    OneMinusDstColor,
    SrcAlpha,
    OneMinusSrcAlpha,
    DstAlpha,
    OneMinusDstAlpha,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlendOp {
    #[default]
    Add,
    Subtract,
    ReverseSubtract,
    Min,
    Max,
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorWriteMask(u32);

impl ColorWriteMask {
    pub const R: Self = Self(1 << 0);
    pub const G: Self = Self(1 << 1);
    pub const B: Self = Self(1 << 2);
    pub const A: Self = Self(1 << 3);
    pub const ALL: Self = Self(0b1111);

    #[inline]
    pub const fn as_raw(self) -> u32 {
        self.0
    }
}

impl Default for ColorWriteMask {
    fn default() -> Self {
        Self::ALL
    }
}

impl BitOr for ColorWriteMask {
    type Output = Self;
    #[inline]
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for ColorWriteMask {
    #[inline]
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ColorBlendAttachment {
    pub blend_enable: bool,
    pub src_color: BlendFactor,
    pub dst_color: BlendFactor,
    pub color_op: BlendOp,
    pub src_alpha: BlendFactor,
    pub dst_alpha: BlendFactor,
    pub alpha_op: BlendOp,
    pub write_mask: ColorWriteMask,
}

impl Default for ColorBlendAttachment {
    fn default() -> Self {
        Self::opaque()
    }
}

impl ColorBlendAttachment {
    pub const fn opaque() -> Self {
        Self {
            blend_enable: false,
            src_color: BlendFactor::One,
            dst_color: BlendFactor::Zero,
            color_op: BlendOp::Add,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::Zero,
            alpha_op: BlendOp::Add,
            write_mask: ColorWriteMask::ALL,
        }
    }

    pub const fn alpha_blend() -> Self {
        Self {
            blend_enable: true,
            src_color: BlendFactor::SrcAlpha,
            dst_color: BlendFactor::OneMinusSrcAlpha,
            color_op: BlendOp::Add,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            alpha_op: BlendOp::Add,
            write_mask: ColorWriteMask::ALL,
        }
    }

    pub const fn additive() -> Self {
        Self {
            blend_enable: true,
            src_color: BlendFactor::One,
            dst_color: BlendFactor::One,
            color_op: BlendOp::Add,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::One,
            alpha_op: BlendOp::Add,
            write_mask: ColorWriteMask::ALL,
        }
    }
}

/// Complete graphics pipeline descriptor supporting color attachments, blending,
/// depth/stencil configuration, raster state, MSAA, and Vertex or Task+Mesh stages.
#[derive(Clone, Copy, Debug)]
pub struct GraphicsPipelineDesc<'a> {
    pub stages: GraphicsShaderStages<'a>,
    pub entry_point: &'a str,
    pub color_formats: &'a [Format],
    /// If empty, defaults to `ColorBlendAttachment::opaque()` per color attachment.
    pub color_blends: &'a [ColorBlendAttachment],
    pub depth_format: Format,
    pub depth_test: bool,
    pub depth_write: bool,
    pub depth_compare: CompareOp,
    pub cull_mode: CullMode,
    pub front_face: FrontFace,
    pub polygon_mode: PolygonMode,
    pub samples: SampleCount,
    /// Optional `(constant_factor, slope_factor)` depth bias.
    pub depth_bias: Option<(f32, f32)>,
}

impl<'a> GraphicsPipelineDesc<'a> {
    /// Depth-only reverse-Z pipeline matching visibility / shadow rasterization defaults.
    pub fn depth_only(
        source: RasterSource<'a>,
        fragment: Option<&'a [u8]>,
        depth_format: Format,
    ) -> Self {
        let stages = match source {
            RasterSource::Vertex(vertex) => GraphicsShaderStages::Vertex { vertex, fragment },
            RasterSource::Mesh(mesh) => GraphicsShaderStages::Mesh {
                task: None,
                mesh,
                fragment,
            },
        };
        let has_depth = depth_format != Format::Undefined;
        Self {
            stages,
            entry_point: "main",
            color_formats: &[],
            color_blends: &[],
            depth_format,
            depth_test: has_depth,
            depth_write: has_depth,
            depth_compare: CompareOp::GreaterOrEqual,
            cull_mode: CullMode::None,
            front_face: FrontFace::CounterClockwise,
            polygon_mode: PolygonMode::Fill,
            samples: SampleCount::Type1,
            depth_bias: None,
        }
    }

    /// Standard color + optional depth pipeline (e.g., forward transparents, decals, debug lines, UI).
    pub fn color(
        stages: GraphicsShaderStages<'a>,
        color_formats: &'a [Format],
        depth_format: Format,
    ) -> Self {
        let has_depth = depth_format != Format::Undefined;
        Self {
            stages,
            entry_point: "main",
            color_formats,
            color_blends: &[],
            depth_format,
            depth_test: has_depth,
            depth_write: has_depth,
            depth_compare: CompareOp::GreaterOrEqual,
            cull_mode: CullMode::Back,
            front_face: FrontFace::CounterClockwise,
            polygon_mode: PolygonMode::Fill,
            samples: SampleCount::Type1,
            depth_bias: None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ComputePipelineDesc<'a> {
    pub code: &'a [u8],
    pub entry_point: &'a str,
}

impl<'a> ComputePipelineDesc<'a> {
    pub const fn new(code: &'a [u8]) -> Self {
        Self {
            code,
            entry_point: "main",
        }
    }
}
