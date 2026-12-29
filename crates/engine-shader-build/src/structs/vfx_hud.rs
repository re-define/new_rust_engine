//! Feature-owned GPU struct ABI schemas for Niagara VFX (`vfx_structs.slang`) and
//! tiled HUD (`hud_structs.slang`).

use super::{FieldSpec as F, FieldType as T, StructSpec};

/// Niagara GPU VFX structs shared between `engine-vfx`, `render-effects`, and `shaders/effects/niagara_common.slang`.
pub(super) const VFX_STRUCTS: &[StructSpec] = &[
    StructSpec {
        slang_name: "GpuVfxParticle",
        rust_path: "engine_vfx::GpuVfxParticle",
        expected_size: 64,
        fields: &[
            F::same("pos_age", T::Float4),
            F::same("vel_life", T::Float4),
            F::same("size_rot", T::Float4),
            F::same("meta", T::Uint4),
        ],
    },
    StructSpec {
        slang_name: "GpuVfxEmitterDesc",
        rust_path: "engine_vfx::GpuVfxEmitterDesc",
        expected_size: 256,
        fields: &[
            F::same("origin_scale", T::Float4),
            F::same("rotation", T::Float4),
            F::same("gravity_drag", T::Float4),
            F::same("curl_ground", T::Float4),
            F::same("vortex_axis_strength", T::Float4),
            F::same("attractor_pos_strength", T::Float4),
            F::same("bounce_render", T::Float4),
            F::same("render_flags", T::Uint4),
            F::same(
                "color_stops",
                T::Array {
                    elem: "float4",
                    count_expr: "4",
                    count_val: 4,
                    elem_size: 16,
                    elem_align: 4,
                },
            ),
            F::same("size_stops", T::Float4),
            F::same("extra", T::Float4),
            F::same("pad0", T::Float4),
            F::same("pad1", T::Float4),
        ],
    },
    StructSpec {
        slang_name: "GpuVfxSpawnBatch",
        rust_path: "engine_vfx::GpuVfxSpawnBatch",
        expected_size: 112,
        fields: &[
            F::same("header", T::Uint4),
            F::same("shape_a", T::Float4),
            F::same("shape_b", T::Float4),
            F::same("vel_dir_spread", T::Float4),
            F::same("speed_life", T::Float4),
            F::same("size_rot", T::Float4),
            F::same("tint_seed", T::Float4),
        ],
    },
    StructSpec {
        slang_name: "GpuVfxRibbonQuad",
        rust_path: "engine_vfx::GpuVfxRibbonQuad",
        expected_size: 112,
        fields: &[
            F::same("p0_u0", T::Float4),
            F::same("p1_u1", T::Float4),
            F::same("p2_erosion", T::Float4),
            F::same("p3_scroll", T::Float4),
            F::same("color0", T::Float4),
            F::same("color1", T::Float4),
            F::same("params", T::Float4),
        ],
    },
];

pub(super) const HUD_STRUCTS: &[StructSpec] = &[
    StructSpec {
        slang_name: "GpuHudPrimitive",
        rust_path: "engine_hud::GpuHudPrimitive",
        expected_size: 32,
        fields: &[
            F::same("x", T::U32),
            F::same("y", T::U32),
            F::same("width", T::U32),
            F::same("height", T::U32),
            F::same("rgba", T::U32),
            F::same("mask_lo", T::U32),
            F::same("mask_hi", T::U32),
            F::same("glyph_scale", T::U32),
        ],
    },
    StructSpec {
        slang_name: "GpuHudTile",
        rust_path: "engine_hud::GpuHudTile",
        expected_size: 16,
        fields: &[
            F::same("x", T::U32),
            F::same("y", T::U32),
            F::same("first", T::U32),
            F::same("count", T::U32),
        ],
    },
];
