//! Zero-flatten `NaniteAssembly` vehicle fleet registration and initial road-grid placement.

use super::{
    ParkedObstacle, STRAIGHT_LEN_M, Segment, choose_next_dir, parked_overtake_shift, straight_pose,
};
use crate::library;
use crate::traffic::{Dir, GRID_HALF};
use anyhow::{Context, Result};
use engine_assets::{
    AssemblyPartPlacement, MaterialAsset, MeshAsset, MeshFlags, NaniteAssemblyAsset,
    NaniteAssemblyPart,
};
use engine_core::{AssetHandle, AssetId};
use engine_sim::scene::SceneBuilder;
use glam::{DVec3, Mat4, Vec2};
use std::collections::HashMap;

/// Eight vivid cyberpunk vehicle body paint liveries applied cleanly to the `"Postal"` shell.
const FLEET_LIVERIES: [[f32; 4]; 8] = [
    [0.86, 0.39, 0.02, 1.0], // Classic Port Meridian Amber Taxi
    [0.08, 0.62, 0.88, 1.0], // Electric Cyan EV
    [0.78, 0.06, 0.12, 1.0], // Crimson Night Coupe
    [0.76, 0.80, 0.86, 1.0], // Pearl Silver Executive Sedan
    [0.06, 0.58, 0.34, 1.0], // Emerald Express Courier
    [0.10, 0.22, 0.78, 1.0], // Midnight Cobalt Interceptor
    [0.46, 0.12, 0.78, 1.0], // Neon Violet Runner
    [0.82, 0.24, 0.05, 1.0], // Sunset Copper Cab
];

/// Pack all 20 `FireflyEV` primitives into 8 shared Zero-Flatten `NaniteAssemblyAsset`s
/// (one per body livery) so every moving vehicle spawns as ONE ECS entity!
pub(in crate::traffic) fn register_vehicle_assemblies(
    builder: &SceneBuilder,
    model: &library::Model,
) -> Result<([AssetId; FLEET_LIVERIES.len()], usize)> {
    let assets = builder.assets();
    let mut shared_meshes = Vec::with_capacity(model.parts.len());
    let mut total_tris = 0usize;

    for (idx, part) in model.parts.iter().enumerate() {
        total_tris += part.triangles;
        let base_handle = AssetHandle::<MeshAsset>::new(part.mesh);
        let src_mesh = assets.get(base_handle).context("missing FireflyEV part")?;
        let mesh_handle = if src_mesh.flags.contains(MeshFlags::DAG_ELIGIBLE) {
            base_handle
        } else {
            let mut dag_mesh = (*src_mesh).clone();
            dag_mesh.flags |= MeshFlags::DAG_ELIGIBLE;
            dag_mesh.name = format!("afterlight/assembly/FireflyEV/part_{idx:02}");
            let name = dag_mesh.name.clone();
            assets.insert_named(&name, dag_mesh)
        };
        shared_meshes.push(mesh_handle);
    }

    let base_paint_mat = model
        .parts
        .iter()
        .find(|p| p.paintable)
        .and_then(|p| assets.get(AssetHandle::<MaterialAsset>::new(p.material)));
    let livery_mats: Vec<Option<AssetHandle<MaterialAsset>>> = FLEET_LIVERIES
        .iter()
        .enumerate()
        .map(|(livery_idx, &albedo)| {
            base_paint_mat.as_ref().map(|src| {
                if livery_idx == 0 {
                    AssetHandle::<MaterialAsset>::new(
                        model.parts.iter().find(|p| p.paintable).unwrap().material,
                    )
                } else {
                    let mut mat = (**src).clone();
                    mat.base_color = albedo;
                    mat.name = format!("afterlight/surface/FireflyLivery/{livery_idx}");
                    let key = mat.name.clone();
                    assets.insert_named(&key, mat)
                }
            })
        })
        .collect();

    let mut assembly_ids = [AssetId::INVALID; FLEET_LIVERIES.len()];
    for (livery_idx, livery_mat) in livery_mats.into_iter().enumerate() {
        let parts: Vec<NaniteAssemblyPart> = model
            .parts
            .iter()
            .enumerate()
            .map(|(part_idx, part)| {
                let material = if part.paintable {
                    livery_mat.unwrap_or_else(|| AssetHandle::<MaterialAsset>::new(part.material))
                } else {
                    AssetHandle::<MaterialAsset>::new(part.material)
                };
                NaniteAssemblyPart {
                    name: format!("FireflyEV_part_{part_idx:02}"),
                    mesh: shared_meshes[part_idx],
                    material,
                }
            })
            .collect();
        let placements: Vec<AssemblyPartPlacement> = (0..model.parts.len())
            .map(|part_idx| AssemblyPartPlacement {
                part_index: part_idx as u32,
                local_transform: Mat4::IDENTITY,
                bone_index: u32::MAX,
                tint: [1.0; 4],
            })
            .collect();
        let name = format!("afterlight/assembly/FireflyEV/livery_{livery_idx}");
        let asm = NaniteAssemblyAsset {
            name: name.clone(),
            parts,
            placements,
            bounds_radius: 2.85,
        };
        assembly_ids[livery_idx] = assets.insert_named(&name, asm).id;
    }

    Ok((assembly_ids, total_tris))
}

/// Build the initial citywide road fleet layout (shared by live scene install & unit tests).
pub(in crate::traffic) fn build_initial_segments(
    vehicle_count: usize,
    parked: &[ParkedObstacle],
) -> Vec<(Segment, DVec3, Vec2, f64, f64, u64, bool)> {
    let mut hero_segments: Vec<((i32, i32), Dir)> = Vec::new();
    let mut city_segments: Vec<((i32, i32), Dir)> = Vec::new();
    for iz in -GRID_HALF..=GRID_HALF {
        for ix in -GRID_HALF..=GRID_HALF {
            for dir_idx in 0..4 {
                let dir = Dir::from_index(dir_idx);
                let (dx, dz) = dir.step_grid();
                let nx = ix + dx;
                let nz = iz + dz;
                if nx.abs() > GRID_HALF || nz.abs() > GRID_HALF {
                    continue;
                }
                let is_hero = (ix.abs() <= 1 && iz.abs() <= 2) || (nx.abs() <= 1 && nz.abs() <= 2);
                if is_hero {
                    hero_segments.push(((ix, iz), dir));
                } else {
                    city_segments.push(((ix, iz), dir));
                }
            }
        }
    }

    const MAX_PER_SEGMENT: usize = 4;
    let mut seg_fill: HashMap<((i32, i32), Dir), usize> = HashMap::new();
    let mut out = Vec::with_capacity(vehicle_count);

    for i in 0..vehicle_count {
        let want_hero = !hero_segments.is_empty() && (i % 25 < 12 || city_segments.is_empty());
        let pick_from = |list: &[((i32, i32), Dir)], start: usize, fill: &HashMap<_, usize>| {
            for step in 0..list.len() {
                let cand = list[(start + step) % list.len()];
                if fill.get(&cand).copied().unwrap_or(0) < MAX_PER_SEGMENT {
                    return Some(cand);
                }
            }
            None
        };
        let (from, dir, use_hero) = if want_hero {
            if let Some(c) = pick_from(&hero_segments, i * 7 + 3, &seg_fill) {
                (c.0, c.1, true)
            } else if let Some(c) = pick_from(&city_segments, i * 13 + 5, &seg_fill) {
                (c.0, c.1, false)
            } else {
                let c = hero_segments[(i * 7 + 3) % hero_segments.len()];
                (c.0, c.1, true)
            }
        } else if let Some(c) = pick_from(&city_segments, i * 13 + 5, &seg_fill) {
            (c.0, c.1, false)
        } else {
            let c = hero_segments[(i * 7 + 3) % hero_segments.len()];
            (c.0, c.1, true)
        };

        let slot_in_seg = {
            let e = seg_fill.entry((from, dir)).or_insert(0);
            let cur = *e;
            *e += 1;
            cur
        };
        let (dx, dz) = dir.step_grid();
        let to = (from.0 + dx, from.1 + dz);
        let mut s = 6.5 + (slot_in_seg as f64) * 16.0 + ((i * 29) % 5) as f64 * 0.6;
        if s > STRAIGHT_LEN_M - 6.0 {
            s = (s - 4.0).rem_euclid(STRAIGHT_LEN_M - 10.0) + 5.0;
        }

        let mut shift = parked_overtake_shift(from, dir, s, parked);
        let (mut wx, mut wz, mut heading) = straight_pose(from, dir, s, shift);
        if (wx - 0.28).hypot(wz - 22.46) < 10.0 {
            s = (s + 22.0).rem_euclid(STRAIGHT_LEN_M - 10.0) + 5.0;
            shift = parked_overtake_shift(from, dir, s, parked);
            (wx, wz, heading) = straight_pose(from, dir, s, shift);
        }

        let mut rng_state = 0x517c_c1b7_2722_0a95u64.wrapping_mul((i as u64) + 1);
        let next_out = choose_next_dir(&mut rng_state, to, dir);
        let desired_speed = 9.8 + ((i * 37) % 11) as f64 * 0.55;
        out.push((
            Segment::Straight {
                from,
                to,
                dir,
                next_out,
                s,
            },
            DVec3::new(wx, 0.011, wz),
            heading,
            shift,
            desired_speed,
            rng_state,
            use_hero,
        ));
    }
    out
}
