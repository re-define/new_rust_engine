use super::*;
use crate::{
    BlendRotationSpace::{Local, MeshSpace},
    BoneDemand,
};
use glam::Vec3;

#[test]
fn sparse_blends_use_bank_indices_preserve_values_and_ignore_stale_scratch() {
    let mut bank = crate::test_motion::bank();
    let count = bank.bone_names.len();
    let bone = |name: &str| bank.bank_bone_index(name).unwrap();
    let root = bone("hips");
    let chest = bone("chest");
    let arm = |upper, lower, hand| [root, chest, bone(upper), bone(lower), bone(hand)];
    let left = arm("arm_l", "elbow_l", "wrist_l");
    let right = arm("arm_r", "elbow_r", "wrist_r");
    let mut parents = vec![None; count];
    for chain in [left, right] {
        for pair in chain.windows(2) {
            parents[pair[1]] = Some(pair[0] as u16);
        }
    }
    bank.bone_parents = Some(parents);
    bank.set_evaluation_graph(br#"{
        "root":"mix",
        "channels":{"lean":{"default":0.0,"bone":"spine"}},
        "masks":{"arms":{"hip":0.4,"default":0.3,"bones":{"hips":0.0,"chest":0.6,"arm_l":0.75,"elbow_l":0.0,"wrist_r":1.0}}},
        "nodes":[
            {"id":"start","op":"sequence","clip":"walk_41"},
            {"id":"end","op":"sequence","clip":"run_41"},
            {"id":"mix","op":"blend","a":"start","b":"end","weight":0.5,"mask":"arms","rotation_space":"mesh_space"}
        ]
    }"#).unwrap();
    let profile = serde_json::from_str::<blend::Spec>(
        r#"{"hip":1.5,"bones":{"arm_l":0.75,"wrist_l":2.0,"spine":0.6}}"#,
    )
    .unwrap()
    .compile(&bank.bone_names, None, None)
    .unwrap();
    let graph = bank.graph.evaluation();
    let lean = graph.channel::<f32>("lean").unwrap();
    let mut source = CompactPose::identity(count);
    let mut target = CompactPose::identity(count);
    source.values.reset(&graph.schema);
    target.values.reset(&graph.schema);
    assert!(lean.set(&mut source, 0.2) && lean.set(&mut target, 0.8));
    source.hip = Vec3::Y;
    target.hip = Vec3::X;
    for i in 0..count {
        source.rotations[i] = Quat::from_rotation_x(0.05 * (i + 1) as f32);
        target.rotations[i] = Quat::from_rotation_y(-0.03 * (i + 2) as f32);
    }

    let poison = Quat::from_array([f32::NAN; 4]);
    let mut mesh_a = vec![poison; count];
    let mut mesh_b = vec![poison; count];
    for (space, additive, mask, profiled) in [
        (Local, false, Mask::Named(0), true),
        (Local, true, Mask::UpperBody, false),
        (MeshSpace, false, Mask::Named(0), true),
        (MeshSpace, false, Mask::FullBody, false),
        (MeshSpace, true, Mask::Named(0), false),
    ] {
        let spec = || BlendSpec {
            map: if profiled {
                WeightMap::Profile(
                    &profile,
                    blend::Ramp {
                        enter: 0.65,
                        leave: 0.1,
                    },
                )
            } else {
                WeightMap::Uniform(0.45)
            },
            mask,
            additive,
            rotation_space: space,
        };
        let mut dense = target.clone();
        combine(
            &mut BlendCtx {
                blended: &mut 0,
                graph,
                bank: &bank,
                demand: BoneDemand::default(),
                mesh_a: &mut Vec::new(),
                mesh_b: &mut Vec::new(),
            },
            &source,
            &mut dense,
            spec(),
        );

        // Switch between sibling branches without clearing the shared mesh
        // buffers. The new branch must use only this evaluation's ancestors.
        for channels in [left.as_slice(), &right, &[], &left] {
            let demand = BoneDemand::sparse(channels);
            let mut partial = source.clone();
            let mut sparse = target.clone();
            for (i, q) in partial.rotations.iter_mut().enumerate() {
                if !demand.contains(i) {
                    *q = poison;
                }
            }
            combine(
                &mut BlendCtx {
                    blended: &mut 0,
                    graph,
                    bank: &bank,
                    demand,
                    mesh_a: &mut mesh_a,
                    mesh_b: &mut mesh_b,
                },
                &partial,
                &mut sparse,
                spec(),
            );
            assert_eq!(sparse.hip, dense.hip);
            assert_eq!(lean.get(&sparse), lean.get(&dense));
            assert_ne!(lean.get(&sparse), lean.get(&source));
            for (i, &q) in sparse.rotations.iter().enumerate() {
                let expected = if demand.contains(i) {
                    dense.rotations[i]
                } else {
                    target.rotations[i]
                };
                assert_eq!(
                    q, expected,
                    "{space:?} additive={additive} mask={mask:?} channel={i}"
                );
            }
        }
    }
}
