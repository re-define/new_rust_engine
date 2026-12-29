//! Scene dressing in stable spawn order. HiGen shares the authored landmark positions.
use crate::{
    assets,
    materials::MeadowMaterials,
    season::{HangingGarment, SeasonalProp},
    spawn_prop,
    terrain::terrain_height,
};
use anyhow::Result;
use engine_sim::{
    authoring::{AssetId, MaterialAsset, ShadingModel},
    scene::SceneBuilder,
};
use glam::{DVec3, Quat, Vec3};

pub(super) const BELL_XZ: [f32; 2] = [-0.8, -2.6];
pub(super) const HATCH_XZ: [f32; 2] = [5.4, 5.4];

pub(super) struct Bell {
    pub position: DVec3,
    pub rotation: Quat,
    pub canopy: [SeasonalProp; 3],
}

pub(super) fn spawn_bell(builder: &mut SceneBuilder, mats: &MeadowMaterials) -> Result<Bell> {
    let assets = builder.assets();
    let [bell_x, bell_z] = BELL_XZ;
    let bell_y = terrain_height(bell_x, bell_z) - 0.48;
    let bell_pos = DVec3::new(bell_x as f64, bell_y as f64, bell_z as f64);
    let bell_rot = Quat::from_euler(glam::EulerRot::YXZ, 0.12, -0.06, -0.23);

    let bell_mesh = assets.insert_named(
        "meadow/mesh/bell_hull",
        assets::build_diving_bell_hull_mesh(),
    );
    let (cav_mesh_raw, glass_mesh_raw) = assets::build_diving_bell_glass_and_cavity_mesh();
    let cav_mesh = assets.insert_named("meadow/mesh/bell_cavity", cav_mesh_raw);
    let glass_mesh = assets.insert_named("meadow/mesh/bell_glass", glass_mesh_raw);
    let branches_mesh = assets.insert_named(
        "meadow/mesh/canopy_branches",
        assets::build_canopy_branches_mesh(),
    );
    let [leaf_s0, leaf_s1, leaf_s2] = assets::build_canopy_leaf_stages();
    let leaf_m0 = assets.insert_named("meadow/mesh/canopy_s0", leaf_s0);
    let leaf_m1 = assets.insert_named("meadow/mesh/canopy_s1", leaf_s1);
    let leaf_m2 = assets.insert_named("meadow/mesh/canopy_s2", leaf_s2);

    spawn_prop(
        builder,
        "DivingBell_Hull",
        bell_pos,
        bell_rot,
        Vec3::ONE,
        bell_mesh.id,
        mats.bell_mat,
        true,
        8.0,
        false,
    )?;
    spawn_prop(
        builder,
        "DivingBell_Cavity",
        bell_pos,
        bell_rot,
        Vec3::ONE,
        cav_mesh.id,
        mats.cavity_mat,
        false,
        4.0,
        false,
    )?;
    spawn_prop(
        builder,
        "DivingBell_Glass",
        bell_pos,
        bell_rot,
        Vec3::ONE,
        glass_mesh.id,
        mats.glass_mat,
        false,
        4.0,
        false,
    )?;
    spawn_prop(
        builder,
        "DivingBell_Branches",
        bell_pos,
        bell_rot,
        Vec3::ONE,
        branches_mesh.id,
        mats.bark_mat,
        true,
        9.0,
        false,
    )?;

    let mut spawn_leaves = |name, mesh| -> Result<SeasonalProp> {
        let entity = spawn_prop(
            builder,
            name,
            bell_pos,
            bell_rot,
            Vec3::ONE,
            mesh,
            mats.canopy_id,
            true,
            9.0,
            true,
        )?;
        Ok(SeasonalProp {
            entity,
            base_pos: bell_pos,
            base_rot: bell_rot,
            base_scale: Vec3::ONE,
        })
    };
    let canopy_stages = [
        spawn_leaves("DivingBell_Leaves0", leaf_m0.id)?,
        spawn_leaves("DivingBell_Leaves1", leaf_m1.id)?,
        spawn_leaves("DivingBell_Leaves2", leaf_m2.id)?,
    ];
    let hatch_mesh = assets.insert_named(
        "meadow/mesh/buried_hatch",
        assets::build_buried_hatch_mesh(),
    );
    let [hx, hz] = HATCH_XZ;
    let hy = terrain_height(hx, hz) - 0.42;
    spawn_prop(
        builder,
        "BuriedHullHatch",
        DVec3::new(hx as f64, hy as f64, hz as f64),
        Quat::from_euler(glam::EulerRot::YXZ, -0.5, 0.25, 0.35),
        Vec3::ONE,
        hatch_mesh.id,
        mats.bell_mat,
        true,
        4.0,
        false,
    )?;

    Ok(Bell {
        position: bell_pos,
        rotation: bell_rot,
        canopy: canopy_stages,
    })
}

pub(super) fn spawn_clothesline(
    builder: &mut SceneBuilder,
    mats: &MeadowMaterials,
    bell_pos: DVec3,
    bell_rot: Quat,
) -> Result<Vec<HangingGarment>> {
    let assets = builder.assets();
    let pole_x = -5.5_f32;
    let pole_z = -1.6_f32;
    let pole_base = DVec3::new(
        pole_x as f64,
        terrain_height(pole_x, pole_z) as f64,
        pole_z as f64,
    );
    let pole_top_local = Vec3::new(-0.18, 2.75, 0.0);
    let bell_collar_world = bell_pos + (bell_rot * Vec3::new(-2.45, 3.35, 0.55)).as_dvec3();
    let anchor_local = (bell_collar_world - pole_base).as_vec3();
    let line_mesh = assets.insert_named(
        "meadow/mesh/clothesline",
        assets::build_clothesline_pole_and_rope_mesh(pole_top_local, anchor_local),
    );
    spawn_prop(
        builder,
        "Clothesline_PoleRope",
        pole_base,
        Quat::IDENTITY,
        Vec3::ONE,
        line_mesh.id,
        mats.bark_mat,
        true,
        6.0,
        false,
    )?;

    let shirt_mesh = assets.insert_named("meadow/mesh/shirt", assets::build_garment_mesh(false));
    let pants_mesh = assets.insert_named("meadow/mesh/pants", assets::build_garment_mesh(true));
    let garment_specs = [
        (0.18_f32, true, [0.22, 0.38, 0.64, 1.0], "Clothes_BluePants"),
        (
            0.42_f32,
            false,
            [0.95, 0.78, 0.14, 1.0],
            "Clothes_YellowShirt",
        ),
        (0.68_f32, false, [0.80, 0.18, 0.18, 1.0], "Clothes_RedShirt"),
        (
            0.92_f32,
            false,
            [0.92, 0.92, 0.90, 1.0],
            "Clothes_WhiteShirt",
        ),
    ];
    let rope_dir = (anchor_local - pole_top_local).normalize_or(Vec3::X);
    let garment_yaw = Quat::from_rotation_y((-rope_dir.z).atan2(rope_dir.x));
    let mut garments = Vec::new();
    for (idx, (t_rope, is_pants, col, gname)) in garment_specs.into_iter().enumerate() {
        let p_local = assets::clothesline_point(pole_top_local, anchor_local, t_rope);
        let gpos = pole_base + p_local.as_dvec3();
        let gmat = assets.insert_named(
            &format!("meadow/mat/garment_{idx}"),
            MaterialAsset {
                name: gname.into(),
                shading: ShadingModel::TOON,
                base_color: col,
                roughness: 0.78,
                ..Default::default()
            },
        );
        let ent = spawn_prop(
            builder,
            gname,
            gpos,
            garment_yaw,
            Vec3::ONE,
            if is_pants {
                pants_mesh.id
            } else {
                shirt_mesh.id
            },
            gmat.id,
            true,
            1.4,
            true,
        )?;
        garments.push(HangingGarment {
            entity: ent,
            base_pos: gpos,
            base_rot: garment_yaw,
            phase: idx as f32 * 1.4,
        });
    }

    Ok(garments)
}

pub(super) fn spawn_signs_and_fences(
    builder: &mut SceneBuilder,
    mats: &MeadowMaterials,
) -> Result<()> {
    let assets = builder.assets();
    let sx = 3.85_f32;
    let sz = 5.45_f32;
    let sign_base = DVec3::new(sx as f64, terrain_height(sx, sz) as f64, sz as f64);
    let sign_rot = Quat::from_euler(glam::EulerRot::YXZ, -0.32, 0.05, -0.09);
    let post_mesh = assets.insert_named("meadow/mesh/sign_post", assets::build_sign_post_mesh());
    let plate_tri = assets.insert_named(
        "meadow/mesh/sign_plate_tri",
        assets::build_sign_plate_mesh(0.95),
    );
    let plate_cir = assets.insert_named(
        "meadow/mesh/sign_plate_cir",
        assets::build_sign_plate_mesh(0.86),
    );
    spawn_prop(
        builder,
        "WarningSign_Post",
        sign_base,
        sign_rot,
        Vec3::ONE,
        post_mesh.id,
        mats.fence_pipe_mat,
        true,
        3.0,
        false,
    )?;
    spawn_prop(
        builder,
        "WarningSign_YellowTri",
        sign_base + (sign_rot * Vec3::new(0.0, 2.02, 0.06)).as_dvec3(),
        sign_rot,
        Vec3::ONE,
        plate_tri.id,
        mats.warn_mat,
        true,
        1.5,
        false,
    )?;
    spawn_prop(
        builder,
        "WarningSign_NoWalk",
        sign_base + (sign_rot * Vec3::new(-0.04, 1.18, 0.06)).as_dvec3(),
        sign_rot * Quat::from_rotation_z(0.08),
        Vec3::ONE,
        plate_cir.id,
        mats.nowalk_mat,
        true,
        1.5,
        false,
    )?;

    let (fence_frame_raw, fence_wire_raw) = assets::build_fence_segment_meshes(3.8, 0.96);
    let fence_frame = assets.insert_named("meadow/mesh/fence_frame", fence_frame_raw);
    let fence_wire = assets.insert_named("meadow/mesh/fence_wire", fence_wire_raw);
    for (i, (fx, fz, yaw, tilt)) in [
        (-5.2_f32, 7.6_f32, 0.28_f32, 0.14_f32),
        (-2.3_f32, 8.6_f32, -0.06_f32, -0.10_f32),
        (4.1_f32, 7.5_f32, -0.22_f32, 0.12_f32),
        (7.2_f32, 6.8_f32, -0.35_f32, -0.08_f32),
    ]
    .into_iter()
    .enumerate()
    {
        let fpos = DVec3::new(fx as f64, terrain_height(fx, fz) as f64, fz as f64);
        let frot = Quat::from_euler(glam::EulerRot::YXZ, yaw, 0.08, tilt);
        spawn_prop(
            builder,
            &format!("FenceFrame_{i}"),
            fpos,
            frot,
            Vec3::ONE,
            fence_frame.id,
            mats.fence_pipe_mat,
            true,
            3.0,
            false,
        )?;
        spawn_prop(
            builder,
            &format!("FenceWire_{i}"),
            fpos,
            frot,
            Vec3::ONE,
            fence_wire.id,
            mats.fence_wire_mat,
            false,
            3.0,
            false,
        )?;
    }

    Ok(())
}

pub(super) fn spawn_boulders(
    builder: &mut SceneBuilder,
    mats: &MeadowMaterials,
) -> Result<AssetId> {
    let assets = builder.assets();
    let boulder_meshes = [
        assets.insert_named(
            "meadow/mesh/rock_0",
            assets::build_stylized_boulder_mesh(101),
        ),
        assets.insert_named(
            "meadow/mesh/rock_1",
            assets::build_stylized_boulder_mesh(202),
        ),
        assets.insert_named(
            "meadow/mesh/rock_2",
            assets::build_stylized_boulder_mesh(303),
        ),
    ];
    let rock_placements: &[(f32, f32, f32, f32)] = &[
        (-5.9, 2.2, 1.35, 0.4),
        (-6.7, 1.4, 0.88, 1.8),
        (-5.0, 2.9, 0.65, 2.5),
        (4.8, 0.4, 1.10, 0.9),
        (5.7, -0.3, 0.78, 2.1),
        (3.9, 0.9, 0.56, 3.4),
        (-9.5, -5.5, 1.25, 1.1),
        (9.2, -6.2, 1.15, 2.8),
        (-14.5, -14.0, 1.45, 0.6),
        (13.0, -16.5, 1.35, 1.9),
        (-4.5, -18.0, 1.05, 3.1),
        (6.8, -22.0, 1.25, 0.2),
        (-19.0, -28.0, 1.65, 2.4),
        (18.5, -26.0, 1.50, 1.4),
    ];
    for (i, &(rx, rz, rs, ryaw)) in rock_placements.iter().enumerate() {
        let ry = terrain_height(rx, rz) + rs * 0.22;
        spawn_prop(
            builder,
            &format!("MeadowBoulder_{i}"),
            DVec3::new(rx as f64, ry as f64, rz as f64),
            Quat::from_rotation_y(ryaw),
            Vec3::new(rs * 1.1, rs * 0.85, rs),
            boulder_meshes[i % boulder_meshes.len()].id,
            mats.rock_mat,
            true,
            rs * 2.0,
            false,
        )?;
    }

    Ok(boulder_meshes[0].id)
}

pub(super) fn spawn_bushes(
    builder: &mut SceneBuilder,
    mats: &MeadowMaterials,
) -> Result<(Vec<SeasonalProp>, Vec<SeasonalProp>)> {
    let assets = builder.assets();
    let (twig_raw, bs0_raw, bs1_raw) = assets::build_stylized_bush_meshes();
    let bush_twig_mesh = assets.insert_named("meadow/mesh/bush_twigs", twig_raw);
    let bush_s0_mesh = assets.insert_named("meadow/mesh/bush_s0", bs0_raw);
    let bush_s1_mesh = assets.insert_named("meadow/mesh/bush_s1", bs1_raw);

    let bush_spots: &[(f32, f32, f32)] = &[
        (-8.2, 6.2, 2.3),
        (-7.4, 4.4, 1.7),
        (7.8, 6.4, 2.5),
        (8.4, 4.2, 1.9),
        (6.4, 3.6, 1.45),
        (-7.2, 0.6, 1.35),
        (-5.2, -4.6, 1.25),
        (3.4, -1.8, 1.20),
        (6.2, -3.2, 1.40),
        (10.5, -5.8, 1.55),
        (-10.8, -6.4, 1.60),
        (-15.0, -15.5, 1.8),
        (-6.0, -19.5, 1.5),
        (8.5, -18.0, 1.7),
        (16.0, -16.5, 1.9),
        (-12.0, -30.0, 2.1),
        (3.5, -34.0, 1.9),
        (15.5, -32.0, 2.2),
    ];
    let mut bush_stage0 = Vec::new();
    let mut bush_stage1 = Vec::new();
    for (i, &(bx, bz, bs)) in bush_spots.iter().enumerate() {
        let bpos = DVec3::new(bx as f64, terrain_height(bx, bz) as f64 - 0.12, bz as f64);
        let brot = Quat::from_rotation_y(i as f32 * 1.17);
        let bscale = Vec3::splat(bs);
        spawn_prop(
            builder,
            &format!("BushTwigs_{i}"),
            bpos,
            brot,
            bscale,
            bush_twig_mesh.id,
            mats.bark_mat,
            true,
            bs * 1.8,
            false,
        )?;
        let e0 = spawn_prop(
            builder,
            &format!("BushLeaf0_{i}"),
            bpos,
            brot,
            bscale,
            bush_s0_mesh.id,
            mats.bush_id,
            true,
            bs * 1.8,
            true,
        )?;
        let e1 = spawn_prop(
            builder,
            &format!("BushLeaf1_{i}"),
            bpos,
            brot,
            bscale,
            bush_s1_mesh.id,
            mats.bush_id,
            true,
            bs * 1.8,
            true,
        )?;
        bush_stage0.push(SeasonalProp {
            entity: e0,
            base_pos: bpos,
            base_rot: brot,
            base_scale: bscale,
        });
        bush_stage1.push(SeasonalProp {
            entity: e1,
            base_pos: bpos,
            base_rot: brot,
            base_scale: bscale,
        });
    }

    Ok((bush_stage0, bush_stage1))
}

pub(super) fn spawn_winter_props(
    builder: &mut SceneBuilder,
    mats: &MeadowMaterials,
) -> Result<Vec<SeasonalProp>> {
    let assets = builder.assets();
    let (sm_body_raw, sm_scarf_raw, pack_raw) = assets::build_winter_snowman_and_backpack_meshes();
    let sm_body = assets.insert_named("meadow/mesh/snowman_body", sm_body_raw);
    let sm_scarf = assets.insert_named("meadow/mesh/snowman_scarf", sm_scarf_raw);
    let pack_mesh = assets.insert_named("meadow/mesh/backpack", pack_raw);

    let sm_x = -2.95_f32;
    let sm_z = -0.15_f32;
    let sm_pos = DVec3::new(sm_x as f64, terrain_height(sm_x, sm_z) as f64, sm_z as f64);
    let sm_rot = Quat::from_rotation_y(0.28);
    let pk_x = -3.65_f32;
    let pk_z = -0.25_f32;
    let pk_pos = DVec3::new(pk_x as f64, terrain_height(pk_x, pk_z) as f64, pk_z as f64);
    let pk_rot = Quat::from_euler(glam::EulerRot::YXZ, 0.45, 0.0, 0.12);

    let sm_e0 = spawn_prop(
        builder,
        "WinterSnowman_Body",
        sm_pos,
        sm_rot,
        Vec3::ONE,
        sm_body.id,
        mats.snow_mat,
        true,
        1.5,
        true,
    )?;
    let sm_e1 = spawn_prop(
        builder,
        "WinterSnowman_Scarf",
        sm_pos,
        sm_rot,
        Vec3::ONE,
        sm_scarf.id,
        mats.scarf_mat,
        true,
        1.5,
        true,
    )?;
    let pk_e = spawn_prop(
        builder,
        "WinterTraveler_Backpack",
        pk_pos,
        pk_rot,
        Vec3::ONE,
        pack_mesh.id,
        mats.pack_mat,
        true,
        1.2,
        true,
    )?;
    builder.world().set_visible(sm_e0, false);
    builder.world().set_visible(sm_e1, false);
    builder.world().set_visible(pk_e, false);
    let winter_props = vec![
        SeasonalProp {
            entity: sm_e0,
            base_pos: sm_pos,
            base_rot: sm_rot,
            base_scale: Vec3::ONE,
        },
        SeasonalProp {
            entity: sm_e1,
            base_pos: sm_pos,
            base_rot: sm_rot,
            base_scale: Vec3::ONE,
        },
        SeasonalProp {
            entity: pk_e,
            base_pos: pk_pos,
            base_rot: pk_rot,
            base_scale: Vec3::ONE,
        },
    ];

    Ok(winter_props)
}
