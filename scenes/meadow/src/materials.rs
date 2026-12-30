//! Procedural texture & material registration for Stylized Diving Bell Meadow.

use crate::season::palette;
use crate::textures;
use engine_sim::authoring::{
    AssetHandle, AssetId, AssetRegistry, MaterialAsset, MaterialFlags, ShadingModel, TextureAsset,
};

const MEADOW_TIP_COLOR: [f32; 3] = [0.48, 0.64, 0.12];
const MEADOW_PALETTE_VARIATION: f32 = 0.92;

pub(crate) struct MeadowMaterials {
    pub terrain_id: AssetId,
    pub grass_id: AssetId,
    pub canopy_id: AssetId,
    pub bush_id: AssetId,
    pub bell_mat: AssetId,
    pub cavity_mat: AssetId,
    pub glass_mat: AssetId,
    pub bark_mat: AssetId,
    pub rock_mat: AssetId,
    pub fence_pipe_mat: AssetId,
    pub fence_wire_mat: AssetId,
    pub warn_mat: AssetId,
    pub nowalk_mat: AssetId,
    pub flower_blue_mat: AssetId,
    pub flower_yellow_mat: AssetId,
    pub snow_mat: AssetId,
    pub scarf_mat: AssetId,
    pub pack_mat: AssetId,
}

fn toon(name: &str, base_color: [f32; 4], roughness: f32) -> MaterialAsset {
    MaterialAsset {
        name: name.into(),
        shading: ShadingModel::TOON,
        base_color,
        roughness,
        ..Default::default()
    }
}

fn terrain_material() -> MaterialAsset {
    MaterialAsset {
        vertex_palette_secondary: palette::PATCH,
        vertex_palette_tip: MEADOW_TIP_COLOR,
        vertex_palette_tip_blend: 0.25,
        vertex_palette_variation: MEADOW_PALETTE_VARIATION,
        flags: MaterialFlags::VERTEX_PALETTE
            | MaterialFlags::TOP_COAT
            | MaterialFlags::RVT_WRITER
            | MaterialFlags::RVT_SAMPLE_SURFACE
            | MaterialFlags::RVT_SAMPLE_HEIGHT
            | MaterialFlags::TESSELLATE_DISPLACE
            | MaterialFlags::TESSELLATE_PN,
        coat_strength: 1.0,
        max_world_offset: 0.45,
        displacement_fade_px: 0.75,
        tessellation_pn_strength: 0.35,
        tessellation_dice_rate: 2.0,
        ..toon("MeadowTerrainMat", palette::GROUND, 0.90)
    }
}

fn grass_material() -> MaterialAsset {
    MaterialAsset {
        vertex_palette_secondary: palette::PATCH,
        vertex_palette_tip: MEADOW_TIP_COLOR,
        vertex_palette_tip_blend: 0.58,
        vertex_palette_variation: MEADOW_PALETTE_VARIATION,
        flags: MaterialFlags::VERTEX_PALETTE
            | MaterialFlags::DOUBLE_SIDED
            | MaterialFlags::TOP_COAT
            | MaterialFlags::RVT_SAMPLE_SURFACE
            | MaterialFlags::RVT_SAMPLE_HEIGHT,
        coat_strength: 1.0,
        ..toon("MeadowGrassMat", palette::GROUND, 0.85)
    }
}

fn foliage_material(
    name: &str,
    leaf_tex: AssetHandle<TextureAsset>,
    roughness: f32,
) -> MaterialAsset {
    MaterialAsset {
        albedo_tex: Some(leaf_tex),
        alpha_cutoff: 0.48,
        flags: MaterialFlags::DOUBLE_SIDED,
        coat_strength: 0.0,
        ..toon(name, palette::LEAF_BASE, roughness)
    }
}

fn rock_material(rock_disp_tex: AssetHandle<TextureAsset>) -> MaterialAsset {
    MaterialAsset {
        displacement_tex: Some(rock_disp_tex),
        flags: MaterialFlags::TOP_COAT
            | MaterialFlags::RVT_SAMPLE_SURFACE
            | MaterialFlags::RVT_SAMPLE_HEIGHT
            | MaterialFlags::TESSELLATE_DISPLACE
            | MaterialFlags::TESSELLATE_PN
            | MaterialFlags::TESSELLATE_HEIGHT_MAP,
        coat_strength: 1.0,
        max_local_displacement: 0.11,
        displacement_center: 0.5,
        displacement_fade_px: 1.0,
        tessellation_pn_strength: 0.60,
        displacement_uv_scale: 2.0,
        tessellation_dice_rate: 2.5,
        ..toon("MeadowRockMat", [0.34, 0.36, 0.40, 1.0], 0.82)
    }
}

fn sign_material(name: &str, tex: AssetHandle<TextureAsset>) -> MaterialAsset {
    MaterialAsset {
        albedo_tex: Some(tex),
        alpha_cutoff: 0.45,
        flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::TOP_COAT,
        coat_strength: 0.75,
        ..toon(name, [1.0, 1.0, 1.0, 1.0], 0.48)
    }
}

fn flower_material(name: &str, base_color: [f32; 4]) -> MaterialAsset {
    MaterialAsset {
        flags: MaterialFlags::DOUBLE_SIDED,
        ..toon(name, base_color, 0.7)
    }
}

struct MeadowTextures {
    rust: AssetHandle<TextureAsset>,
    warn: AssetHandle<TextureAsset>,
    nowalk: AssetHandle<TextureAsset>,
    fence: AssetHandle<TextureAsset>,
    leaf_cluster: AssetHandle<TextureAsset>,
    rock_disp: AssetHandle<TextureAsset>,
}

fn load_meadow_textures(assets: &AssetRegistry) -> MeadowTextures {
    MeadowTextures {
        rust: assets.insert_named(
            "meadow/tex/rust_metal",
            textures::build_rusted_metal_texture(),
        ),
        warn: assets.insert_named(
            "meadow/tex/warn_sign",
            textures::build_warning_sign_texture(),
        ),
        nowalk: assets.insert_named(
            "meadow/tex/nowalk_sign",
            textures::build_no_walk_sign_texture(),
        ),
        fence: assets.insert_named(
            "meadow/tex/chainlink",
            textures::build_chainlink_fence_texture(),
        ),
        leaf_cluster: assets.insert_named(
            "meadow/tex/leaf_sdf",
            textures::build_leaf_cluster_alpha_texture(),
        ),
        rock_disp: assets.insert_named(
            "meadow/tex/rock_height",
            textures::build_rock_displacement_texture(),
        ),
    }
}

pub(crate) fn register_meadow_materials(assets: &AssetRegistry) -> MeadowMaterials {
    let tex = load_meadow_textures(assets);
    let insert = |key: &str, mat: MaterialAsset| assets.insert_named(key, mat).id;

    MeadowMaterials {
        terrain_id: insert("meadow/mat/terrain", terrain_material()),
        grass_id: insert("meadow/mat/grass", grass_material()),
        canopy_id: insert(
            "meadow/mat/canopy",
            foliage_material("MeadowCanopyMat", tex.leaf_cluster, 0.82),
        ),
        bush_id: insert(
            "meadow/mat/bush",
            foliage_material("MeadowBushMat", tex.leaf_cluster, 0.84),
        ),
        bell_mat: insert(
            "meadow/mat/diving_bell",
            MaterialAsset {
                albedo_tex: Some(tex.rust),
                metallic: 0.28,
                flags: MaterialFlags::TOP_COAT | MaterialFlags::DOUBLE_SIDED,
                coat_strength: 1.0,
                ..toon("DivingBellRustMat", [1.0, 1.0, 1.0, 1.0], 0.54)
            },
        ),
        cavity_mat: insert(
            "meadow/mat/cavity",
            toon("DivingBellCavityMat", [0.04, 0.035, 0.04, 1.0], 0.95),
        ),
        glass_mat: insert(
            "meadow/mat/porthole_glass",
            MaterialAsset {
                metallic: 0.42,
                ..toon("PortholeGlassMat", [0.16, 0.28, 0.34, 1.0], 0.14)
            },
        ),
        bark_mat: insert(
            "meadow/mat/bark",
            MaterialAsset {
                flags: MaterialFlags::TOP_COAT,
                coat_strength: 0.90,
                ..toon("MeadowBarkMat", [0.14, 0.10, 0.08, 1.0], 0.88)
            },
        ),
        rock_mat: insert("meadow/mat/rock", rock_material(tex.rock_disp)),
        fence_pipe_mat: insert(
            "meadow/mat/fence_pipe",
            MaterialAsset {
                metallic: 0.35,
                flags: MaterialFlags::TOP_COAT,
                coat_strength: 0.95,
                ..toon("MeadowFencePipeMat", [0.28, 0.24, 0.22, 1.0], 0.65)
            },
        ),
        fence_wire_mat: insert(
            "meadow/mat/fence_wire",
            MaterialAsset {
                albedo_tex: Some(tex.fence),
                alpha_cutoff: 0.45,
                flags: MaterialFlags::DOUBLE_SIDED,
                ..toon("MeadowFenceWireMat", [1.0, 1.0, 1.0, 1.0], 0.55)
            },
        ),
        warn_mat: insert(
            "meadow/mat/warn_sign",
            sign_material("WarningSignMat", tex.warn),
        ),
        nowalk_mat: insert(
            "meadow/mat/nowalk_sign",
            sign_material("NoWalkSignMat", tex.nowalk),
        ),
        flower_blue_mat: insert(
            "meadow/mat/flower_blue",
            flower_material("WildflowerBlue", [0.36, 0.56, 0.96, 1.0]),
        ),
        flower_yellow_mat: insert(
            "meadow/mat/flower_yellow",
            flower_material("WildflowerYellow", [0.96, 0.86, 0.24, 1.0]),
        ),
        snow_mat: insert(
            "meadow/mat/snowman",
            toon("SnowmanBodyMat", [0.95, 0.97, 1.0, 1.0], 0.42),
        ),
        scarf_mat: insert(
            "meadow/mat/scarf",
            toon("SnowmanScarfMat", [0.84, 0.16, 0.12, 1.0], 0.72),
        ),
        pack_mat: insert(
            "meadow/mat/backpack",
            MaterialAsset {
                flags: MaterialFlags::TOP_COAT,
                coat_strength: 0.85,
                ..toon("TravelerPackMat", [0.56, 0.34, 0.15, 1.0], 0.68)
            },
        ),
    }
}
