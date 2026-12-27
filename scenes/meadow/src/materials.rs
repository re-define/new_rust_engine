//! Procedural texture & material registration for Stylized Diving Bell Meadow.

use crate::season::SeasonalMaterials;
use crate::textures;
use engine_assets::{AssetRegistry, MaterialAsset, MaterialFlags, ShadingModel};
use engine_core::AssetId;

pub(crate) struct MeadowMaterials {
    pub seasonal: SeasonalMaterials,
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

pub(crate) fn register_meadow_materials(assets: &AssetRegistry) -> MeadowMaterials {
    let rust_tex = assets.insert_named("meadow/tex/rust_metal", textures::build_rusted_metal_texture());
    let warn_tex = assets.insert_named("meadow/tex/warn_sign", textures::build_warning_sign_texture());
    let nowalk_tex =
        assets.insert_named("meadow/tex/nowalk_sign", textures::build_no_walk_sign_texture());
    let fence_tex =
        assets.insert_named("meadow/tex/chainlink", textures::build_chainlink_fence_texture());
    let leaf_cluster_tex = assets.insert_named(
        "meadow/tex/leaf_sdf",
        textures::build_leaf_cluster_alpha_texture(),
    );
    let rock_disp_tex = assets.insert_named(
        "meadow/tex/rock_height",
        textures::build_rock_displacement_texture(),
    );

    let terrain_base = MaterialAsset {
        name: "MeadowTerrainMat".into(),
        shading: ShadingModel::TOON,
        base_color: [0.13, 0.36, 0.07, 1.0],
        vertex_palette_secondary: [0.34, 0.50, 0.08],
        vertex_palette_tip: [0.48, 0.64, 0.12],
        vertex_palette_tip_blend: 0.25,
        vertex_palette_variation: 0.92,
        roughness: 0.90,
        metallic: 0.0,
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
        ..Default::default()
    };
    let terrain_mat = assets.insert_named("meadow/mat/terrain", terrain_base.clone());

    let grass_base = MaterialAsset {
        name: "MeadowGrassMat".into(),
        shading: ShadingModel::TOON,
        base_color: [0.13, 0.36, 0.07, 1.0],
        vertex_palette_secondary: [0.34, 0.50, 0.08],
        vertex_palette_tip: [0.48, 0.64, 0.12],
        vertex_palette_tip_blend: 0.58,
        vertex_palette_variation: 0.92,
        roughness: 0.85,
        metallic: 0.0,
        flags: MaterialFlags::VERTEX_PALETTE
            | MaterialFlags::DOUBLE_SIDED
            | MaterialFlags::TOP_COAT
            | MaterialFlags::RVT_SAMPLE_SURFACE
            | MaterialFlags::RVT_SAMPLE_HEIGHT,
        coat_strength: 1.0,
        ..Default::default()
    };
    let grass_mat = assets.insert_named("meadow/mat/grass", grass_base.clone());

    let canopy_base = MaterialAsset {
        name: "MeadowCanopyMat".into(),
        shading: ShadingModel::TOON,
        base_color: [0.24, 0.56, 0.14, 1.0],
        albedo_tex: Some(leaf_cluster_tex),
        alpha_cutoff: 0.48,
        roughness: 0.82,
        metallic: 0.0,
        flags: MaterialFlags::DOUBLE_SIDED,
        coat_strength: 0.0,
        ..Default::default()
    };
    let canopy_mat = assets.insert_named("meadow/mat/canopy", canopy_base.clone());

    let bush_base = MaterialAsset {
        name: "MeadowBushMat".into(),
        shading: ShadingModel::TOON,
        base_color: [0.16, 0.44, 0.11, 1.0],
        albedo_tex: Some(leaf_cluster_tex),
        alpha_cutoff: 0.48,
        roughness: 0.84,
        metallic: 0.0,
        flags: MaterialFlags::DOUBLE_SIDED,
        coat_strength: 0.0,
        ..Default::default()
    };
    let bush_mat = assets.insert_named("meadow/mat/bush", bush_base.clone());

    let bell_mat = assets
        .insert_named(
            "meadow/mat/diving_bell",
            MaterialAsset {
                name: "DivingBellRustMat".into(),
                shading: ShadingModel::TOON,
                base_color: [1.0, 1.0, 1.0, 1.0],
                albedo_tex: Some(rust_tex),
                roughness: 0.54,
                metallic: 0.28,
                flags: MaterialFlags::TOP_COAT | MaterialFlags::DOUBLE_SIDED,
                coat_strength: 1.0,
                ..Default::default()
            },
        )
        .id;
    let cavity_mat = assets
        .insert_named(
            "meadow/mat/cavity",
            MaterialAsset {
                name: "DivingBellCavityMat".into(),
                shading: ShadingModel::TOON,
                base_color: [0.04, 0.035, 0.04, 1.0],
                roughness: 0.95,
                ..Default::default()
            },
        )
        .id;
    let glass_mat = assets
        .insert_named(
            "meadow/mat/porthole_glass",
            MaterialAsset {
                name: "PortholeGlassMat".into(),
                shading: ShadingModel::TOON,
                base_color: [0.16, 0.28, 0.34, 1.0],
                roughness: 0.14,
                metallic: 0.42,
                ..Default::default()
            },
        )
        .id;
    let bark_mat = assets
        .insert_named(
            "meadow/mat/bark",
            MaterialAsset {
                name: "MeadowBarkMat".into(),
                shading: ShadingModel::TOON,
                base_color: [0.14, 0.10, 0.08, 1.0],
                roughness: 0.88,
                flags: MaterialFlags::TOP_COAT,
                coat_strength: 0.90,
                ..Default::default()
            },
        )
        .id;
    let rock_mat = assets
        .insert_named(
            "meadow/mat/rock",
            MaterialAsset {
                name: "MeadowRockMat".into(),
                shading: ShadingModel::TOON,
                base_color: [0.34, 0.36, 0.40, 1.0],
                roughness: 0.82,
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
                ..Default::default()
            },
        )
        .id;
    let fence_pipe_mat = assets
        .insert_named(
            "meadow/mat/fence_pipe",
            MaterialAsset {
                name: "MeadowFencePipeMat".into(),
                shading: ShadingModel::TOON,
                base_color: [0.28, 0.24, 0.22, 1.0],
                roughness: 0.65,
                metallic: 0.35,
                flags: MaterialFlags::TOP_COAT,
                coat_strength: 0.95,
                ..Default::default()
            },
        )
        .id;
    let fence_wire_mat = assets
        .insert_named(
            "meadow/mat/fence_wire",
            MaterialAsset {
                name: "MeadowFenceWireMat".into(),
                shading: ShadingModel::TOON,
                base_color: [1.0, 1.0, 1.0, 1.0],
                albedo_tex: Some(fence_tex),
                alpha_cutoff: 0.45,
                roughness: 0.55,
                flags: MaterialFlags::DOUBLE_SIDED,
                ..Default::default()
            },
        )
        .id;
    let warn_mat = assets
        .insert_named(
            "meadow/mat/warn_sign",
            MaterialAsset {
                name: "WarningSignMat".into(),
                shading: ShadingModel::TOON,
                base_color: [1.0, 1.0, 1.0, 1.0],
                albedo_tex: Some(warn_tex),
                alpha_cutoff: 0.45,
                roughness: 0.48,
                flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::TOP_COAT,
                coat_strength: 0.75,
                ..Default::default()
            },
        )
        .id;
    let nowalk_mat = assets
        .insert_named(
            "meadow/mat/nowalk_sign",
            MaterialAsset {
                name: "NoWalkSignMat".into(),
                shading: ShadingModel::TOON,
                base_color: [1.0, 1.0, 1.0, 1.0],
                albedo_tex: Some(nowalk_tex),
                alpha_cutoff: 0.45,
                roughness: 0.48,
                flags: MaterialFlags::DOUBLE_SIDED | MaterialFlags::TOP_COAT,
                coat_strength: 0.75,
                ..Default::default()
            },
        )
        .id;
    let flower_blue_mat = assets
        .insert_named(
            "meadow/mat/flower_blue",
            MaterialAsset {
                name: "WildflowerBlue".into(),
                shading: ShadingModel::TOON,
                base_color: [0.36, 0.56, 0.96, 1.0],
                roughness: 0.7,
                flags: MaterialFlags::DOUBLE_SIDED,
                ..Default::default()
            },
        )
        .id;
    let flower_yellow_mat = assets
        .insert_named(
            "meadow/mat/flower_yellow",
            MaterialAsset {
                name: "WildflowerYellow".into(),
                shading: ShadingModel::TOON,
                base_color: [0.96, 0.86, 0.24, 1.0],
                roughness: 0.7,
                flags: MaterialFlags::DOUBLE_SIDED,
                ..Default::default()
            },
        )
        .id;
    let snow_mat = assets
        .insert_named(
            "meadow/mat/snowman",
            MaterialAsset {
                name: "SnowmanBodyMat".into(),
                shading: ShadingModel::TOON,
                base_color: [0.95, 0.97, 1.0, 1.0],
                roughness: 0.42,
                ..Default::default()
            },
        )
        .id;
    let scarf_mat = assets
        .insert_named(
            "meadow/mat/scarf",
            MaterialAsset {
                name: "SnowmanScarfMat".into(),
                shading: ShadingModel::TOON,
                base_color: [0.84, 0.16, 0.12, 1.0],
                roughness: 0.72,
                ..Default::default()
            },
        )
        .id;
    let pack_mat = assets
        .insert_named(
            "meadow/mat/backpack",
            MaterialAsset {
                name: "TravelerPackMat".into(),
                shading: ShadingModel::TOON,
                base_color: [0.56, 0.34, 0.15, 1.0],
                roughness: 0.68,
                flags: MaterialFlags::TOP_COAT,
                coat_strength: 0.85,
                ..Default::default()
            },
        )
        .id;

    MeadowMaterials {
        seasonal: SeasonalMaterials {
            terrain_id: terrain_mat.id,
            terrain_base,
            grass_id: grass_mat.id,
            grass_base,
            canopy_id: canopy_mat.id,
            canopy_base,
            bush_id: bush_mat.id,
            bush_base,
        },
        bell_mat,
        cavity_mat,
        glass_mat,
        bark_mat,
        rock_mat,
        fence_pipe_mat,
        fence_wire_mat,
        warn_mat,
        nowalk_mat,
        flower_blue_mat,
        flower_yellow_mat,
        snow_mat,
        scarf_mat,
        pack_mat,
    }
}
