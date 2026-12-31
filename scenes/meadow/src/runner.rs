//! Stylized animated runner character rig, gun-case bone socket, and UAF/Mover wiring for Meadow.

use crate::assets::build_character_guncase_mesh;
use crate::season::{MeadowClock, MeadowRunnerBehavior};
use crate::terrain::terrain_height;
use crate::{PropPose, PropVisual, spawn_prop};
use anyhow::{Context, Result};
use engine_sim::authoring::{
    AssetRegistry, BoneSocketAttachment, DrawDistance, EntityId, EntitySpawnDesc, EntityTags as T,
    MaterialAsset, MaterialFlags, MotionBank, MoverComponent, ShadingModel, SkinComponent,
    TraitStack, UafInstance, load_gltf_scene,
};
use engine_sim::{AgentPart, NpcAgent, scene::SceneBuilder};
use glam::{DVec3, Mat4, Quat, Vec3};
use std::{path::Path, sync::Arc};

fn attach_runner_guncase(
    builder: &mut SceneBuilder,
    runner_ent: EntityId,
    spine_idx: u16,
    start_pos: DVec3,
) -> Result<()> {
    let assets = builder.assets();
    let guncase_mesh = assets.insert_named("meadow/guncase_mesh", build_character_guncase_mesh());
    let guncase_mat = assets.insert_named(
        "meadow/guncase_mat",
        MaterialAsset {
            name: "meadow/guncase_mat".into(),
            shading: ShadingModel::TOON,
            base_color: [0.10, 0.11, 0.14, 1.0],
            roughness: 0.45,
            metallic: 0.25,
            flags: MaterialFlags::TOP_COAT,
            coat_strength: 0.5,
            ..Default::default()
        },
    );
    let guncase_ent = spawn_prop(
        builder,
        "MeadowExplorer_GunCase",
        PropPose::new(
            start_pos + DVec3::Y * 1.1,
            Quat::IDENTITY,
            Vec3::splat(1.16),
        ),
        PropVisual {
            mesh: guncase_mesh.id,
            material: guncase_mat.id,
            cast_shadow: true,
            bounds_radius: 1.2,
        },
        true,
    )?;
    builder.world().insert_component(
        guncase_ent,
        BoneSocketAttachment {
            parent: runner_ent,
            bone_index: spine_idx,
            local_transform: Mat4::from_rotation_translation(
                Quat::from_rotation_z(0.32),
                Vec3::new(0.04, 0.22, -0.22),
            ),
        },
    );
    Ok(())
}

pub(crate) fn spawn_stylized_runner(
    builder: &mut SceneBuilder,
    assets_root: &Path,
    clock: Arc<MeadowClock>,
) -> Result<EntityId> {
    let glb_path = assets_root.join("afterlight").join("dispatch.glb");
    let staged = AssetRegistry::new();
    let data = load_gltf_scene(&staged, "meadow_runner", &glb_path, ShadingModel::TOON)
        .with_context(|| format!("loading runner rig from {}", glb_path.display()))?;

    let assets = builder.assets();
    let rig_staged = *data.skeletons.first().context("missing runner skeleton")?;
    let rig_skel = staged
        .get(rig_staged)
        .context("missing staged skeleton asset")?;
    let spine_idx = rig_skel
        .joint_names
        .iter()
        .position(|n| n == "spine")
        .context("runner skeleton is missing the spine socket")?;
    let spine_idx = u16::try_from(spine_idx).context("spine socket exceeds the rig index range")?;
    let rig = assets.insert_named("meadow/runner/skeleton", (*rig_skel).clone());

    let bank = Arc::new(MotionBank::load_from_assets(
        assets_root,
        Path::new("afterlight/dispatch"),
    )?);
    builder.set_locomotion_for_skeleton(rig, Arc::clone(&bank), TraitStack::default());

    let start_x = 5.6_f32;
    let start_z = 3.2_f32;
    let start_pos = DVec3::new(
        start_x as f64,
        terrain_height(start_x, start_z) as f64,
        start_z as f64,
    );
    let draw = DrawDistance::new(200.0, 300.0).unwrap();

    // Spawn all skinned parts of the explorer character with stylized TOON shading!
    let mut owner: Option<EntityId> = None;
    for (idx, inst) in data.instances.iter().enumerate() {
        let mesh = (*staged.get(inst.mesh).context("missing runner mesh")?).clone();
        let mesh_id = assets
            .insert_named(&format!("meadow/runner/mesh_{idx}"), mesh)
            .id;
        let mut mat = (*staged
            .get(inst.material)
            .context("missing runner material")?)
        .clone();
        mat.name = format!("meadow_runner_mat_{idx}");
        mat.shading = ShadingModel::TOON;
        mat.albedo_tex = None;
        mat.orm_tex = None;
        mat.normal_tex = None;
        mat.roughness = 0.68;
        mat.metallic = 0.06;
        // Sleek stylized crimson-burgundy / charcoal / ivory anime traveler palette
        mat.base_color = match idx % 4 {
            0 => [0.46, 0.12, 0.16, 1.0], // Crimson cloak/jacket
            1 => [0.14, 0.15, 0.20, 1.0], // Dark charcoal tactical trim
            2 => [0.92, 0.86, 0.80, 1.0], // Warm ivory highlights
            _ => [0.24, 0.22, 0.26, 1.0], // Slate boots/gear
        };
        let mat_name = mat.name.clone();
        let mat_id = assets.insert_named(&mat_name, mat).id;

        let id = builder.world().spawn(EntitySpawnDesc {
            name: format!("MeadowExplorer_{idx}"),
            world_position: start_pos,
            rotation: Quat::from_rotation_y(-1.2),
            scale: Vec3::splat(1.16),
            mesh: mesh_id,
            material: mat_id,
            skeleton: rig.id,
            tags: T::VISIBLE
                | T::CLUSTER_LOD
                | T::CAST_SHADOW
                | T::HAS_SKELETON
                | T::MOVABLE
                | T::PERSISTENT,
            bounds_radius: 1.8,
            ..Default::default()
        })?;
        builder.world().insert_component(id, draw);
        if let Some(parent) = owner {
            builder.world().insert_bundle(
                id,
                (
                    AgentPart(parent),
                    SkinComponent {
                        pose_source: parent,
                    },
                ),
            );
        } else {
            owner = Some(id);
        }
    }
    let runner_ent = owner.context("empty runner glb")?;

    // Attach stylized dark tactical rifle/gun-case diagonally on back (`spine` socket)!
    attach_runner_guncase(builder, runner_ent, spine_idx, start_pos)?;

    let mut mover = MoverComponent::new(runner_ent, start_pos, Quat::from_rotation_y(-1.2));
    mover.capsule_radius = 0.34;
    mover.capsule_half_height = 0.48;
    builder.add_agent(NpcAgent {
        entity: runner_ent,
        mover,
        mesh_root_rot: Quat::IDENTITY,
        uaf: UafInstance::new(runner_ent, bank.bone_names.len(), 0.0, false),
        warp_targets: Vec::new(),
        behavior: Box::new(MeadowRunnerBehavior { clock }),
    });

    Ok(runner_ent)
}
