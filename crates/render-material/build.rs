use engine_shader_build::{ShaderTarget, compile_crate_shaders};

fn main() {
    let targets = [
        ShaderTarget::cs("material_bin_count"),
        ShaderTarget::cs_entry("material_bin_count_audit", "material_bin_count", "cs_audit"),
        ShaderTarget::cs("material_bin_reserve"),
        ShaderTarget::cs("material_bin_scatter"),
        ShaderTarget::cs_entry("material_resolve_pbr", "material_resolve", "cs_pbr"),
        ShaderTarget::cs_entry(
            "material_resolve_pbr_extended",
            "material_resolve",
            "cs_pbr_extended",
        ),
        ShaderTarget::cs_entry("material_resolve_toon", "material_resolve", "cs_toon"),
        ShaderTarget::cs_entry("material_resolve_foliage", "material_resolve", "cs_foliage"),
        ShaderTarget::cs_entry("material_resolve_water", "material_resolve", "cs_water"),
        ShaderTarget::cs_entry("material_resolve_emitter", "material_resolve", "cs_emitter"),
        ShaderTarget::cs_entry("material_resolve_terrain", "material_resolve", "cs_terrain"),
        ShaderTarget::raster(
            "RVT_BAKE_VERT",
            "rvt_bake",
            "vs_rvt_bake",
            "vertex",
            "rvt_bake.vert",
            &[],
        ),
        ShaderTarget::raster(
            "RVT_BAKE_FRAG",
            "rvt_bake",
            "fs_rvt_bake",
            "fragment",
            "rvt_bake.frag",
            &[],
        ),
        ShaderTarget::cs_entry("rvt_finalize", "rvt_bake", "cs_rvt_finalize"),
    ];
    compile_crate_shaders(&targets);
}
