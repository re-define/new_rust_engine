use engine_shader_build::{ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs("material/material_bin_count"),
        ShaderTarget::cs_entry(
            "material_bin_count_audit",
            "material/material_bin_count",
            "cs_audit",
        ),
        ShaderTarget::cs("material/material_bin_reserve"),
        ShaderTarget::cs("material/material_bin_scatter"),
        ShaderTarget::cs_entry("material_resolve_pbr", "material/material_resolve", "cs_pbr"),
        ShaderTarget::cs_entry(
            "material_resolve_pbr_extended",
            "material/material_resolve",
            "cs_pbr_extended",
        ),
        ShaderTarget::cs_entry(
            "material_resolve_toon",
            "material/material_resolve",
            "cs_toon",
        ),
        ShaderTarget::cs_entry(
            "material_resolve_foliage",
            "material/material_resolve",
            "cs_foliage",
        ),
        ShaderTarget::cs_entry(
            "material_resolve_water",
            "material/material_resolve",
            "cs_water",
        ),
        ShaderTarget::cs_entry(
            "material_resolve_emitter",
            "material/material_resolve",
            "cs_emitter",
        ),
        ShaderTarget::cs_entry(
            "material_resolve_terrain",
            "material/material_resolve",
            "cs_terrain",
        ),
        ShaderTarget::raster(
            "RVT_BAKE_VERT",
            "material/rvt_bake",
            "vs_rvt_bake",
            "vertex",
            "rvt_bake.vert",
            &[],
        ),
        ShaderTarget::raster(
            "RVT_BAKE_FRAG",
            "material/rvt_bake",
            "fs_rvt_bake",
            "fragment",
            "rvt_bake.frag",
            &[],
        ),
        ShaderTarget::cs_entry("rvt_finalize", "material/rvt_bake", "cs_rvt_finalize"),
    ];
    compile_crate_shaders(&targets);
}
