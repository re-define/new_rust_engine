//! Comprehensive verification suite covering all 6 P0 + P1 ECS architectural pillars:
//! - P0.1: Component metadata (`requires`, deferred `hooks`, `StoragePolicy::Sparse`)
//! - P0.2: Generic `Relationship` / `RelationshipTarget` (`ChildOf`, `BoneSocketAttachment`, cascade)
//! - P0.3: Unified structural change event outlet (`StructuralEvent` journal + derived messages)
//! - P1.1: Multi-consumer `MessageCursor<M>` & reactive `ObserverRegistry` (`OnAdd/OnRemove/trigger`)
//! - P1.2: Resource change ticks (`ResMut`, `is_resource_changed`, `Schedule`, `StreamingConfig`)
//! - P1.3: Typed queries (`Changed<T>`, `Added<T>`, `Removed<T>`, `With/Without`, `ComponentDelta<T>`)

use super::*;
use crate::{BoneSocketAttachment, ChunkBlueprint, LocalTransform, StreamingConfig};
use glam::{IVec3, Mat4};
use std::sync::{Arc, Mutex};

#[test]
fn p0_1_component_metadata_storage_policy_transitive_requires_and_hook_order() -> anyhow::Result<()>
{
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct BaseConfig(i32);
    impl Default for BaseConfig {
        fn default() -> Self {
            Self(10)
        }
    }
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct MidState(i32);
    impl Default for MidState {
        fn default() -> Self {
            Self(20)
        }
    }
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct HighFeature(i32);
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct SparseAura(u32);
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct HookAuditTag(u32);

    type HookLog = Arc<Mutex<Vec<(&'static str, EntityId, i32)>>>;
    let log: HookLog = Arc::new(Mutex::new(Vec::new()));
    let mut w = World::new(Default::default(), 2)?;

    w.register_component::<MidState>().require::<BaseConfig>();
    let l1 = Arc::clone(&log);
    let l2 = Arc::clone(&log);
    let l3 = Arc::clone(&log);
    let l4 = Arc::clone(&log);
    w.register_component::<HighFeature>()
        .require::<MidState>()
        .on_add(move |world, ctx, queue| {
            let val = world.component::<HighFeature>(ctx.entity).unwrap().0;
            l1.lock().unwrap().push(("add", ctx.entity, val));
            queue.insert(ctx.entity, HookAuditTag(val as u32));
        })
        .on_insert(move |world, ctx, _| {
            let val = world.component::<HighFeature>(ctx.entity).unwrap().0;
            l2.lock().unwrap().push(("insert", ctx.entity, val));
        })
        .on_replace(move |world, ctx, _| {
            let val = world.component::<HighFeature>(ctx.entity).unwrap().0;
            l3.lock().unwrap().push(("replace", ctx.entity, val));
        })
        .on_remove(move |world, ctx, queue| {
            let val = world.component::<HighFeature>(ctx.entity).unwrap().0;
            l4.lock().unwrap().push(("remove", ctx.entity, val));
            queue.remove::<HookAuditTag>(ctx.entity);
        });
    w.register_component::<SparseAura>()
        .storage(StoragePolicy::Sparse);

    let e = w.spawn(Default::default())?;
    // Pre-populate BaseConfig with a custom value — transitive `requires` must NOT clobber it!
    w.insert_component(e, BaseConfig(99));
    w.insert_component(e, HighFeature(1));
    assert_eq!(w.component::<BaseConfig>(e), Some(&BaseConfig(99)));
    assert_eq!(w.component::<MidState>(e), Some(&MidState(20)));
    assert_eq!(w.component::<HookAuditTag>(e), Some(&HookAuditTag(1)));

    // Sparse policy routes transparently through normal `insert_component`/`component`/`component_mut`
    // without moving archetype rows!
    let arch_before = w.location(e).unwrap().archetype_row();
    w.insert_component(e, SparseAura(7));
    assert_eq!(w.location(e).unwrap().archetype_row(), arch_before);
    assert_eq!(w.component::<SparseAura>(e), Some(&SparseAura(7)));
    w.component_mut::<SparseAura>(e).unwrap().0 = 42;
    assert_eq!(w.component::<SparseAura>(e), Some(&SparseAura(42)));
    assert_eq!(
        w.query::<SparseAura>().collect::<Vec<_>>(),
        vec![(e, &SparseAura(42))]
    );

    // Replace fires `on_replace` (seeing old value 1) then `on_insert` (seeing new value 2).
    w.insert_component(e, HighFeature(2));
    // Remove fires `on_remove` (seeing value 2) and deferred hook removes `HookAuditTag`.
    assert_eq!(w.remove_component::<HighFeature>(e), Some(HighFeature(2)));
    assert_eq!(w.component::<HookAuditTag>(e), None);

    let events = log.lock().unwrap().clone();
    assert_eq!(
        events,
        vec![
            ("add", e, 1),
            ("insert", e, 1),
            ("replace", e, 1),
            ("insert", e, 2),
            ("remove", e, 2),
        ]
    );
    Ok(())
}

#[test]
fn registration_rejects_requirement_cycles_and_storage_reinterpretation() -> anyhow::Result<()> {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    let mut w = World::new(Default::default(), 1)?;
    w.register_component::<i32>().require::<i64>();
    w.register_component::<i64>().require::<i16>();
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            w.register_component::<i16>().require::<i32>();
        }))
        .is_err()
    );
    let e = w.spawn(Default::default())?;
    assert!(w.insert_component(e, 1i32));
    assert_eq!(w.component::<i16>(e), Some(&0));
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            w.register_component::<i32>().storage(StoragePolicy::Sparse);
        }))
        .is_err()
    );
    assert_eq!(w.component::<i32>(e), Some(&1));
    assert!(w.insert_sparse(e, 2u32));
    assert_eq!(w.component::<u32>(e), Some(&2));
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            w.register_component::<u32>().storage(StoragePolicy::Table);
        }))
        .is_err()
    );
    assert!(w.insert_component(e, 3u32));
    assert_eq!(w.query::<u32>().collect::<Vec<_>>(), vec![(e, &3)]);
    Ok(())
}

#[test]
fn optional_only_queries_visit_tableless_and_sparse_only_entities_once() -> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 1)?;
    let empty = w.spawn(Default::default())?;
    let table = w.spawn(Default::default())?;
    let sparse = w.spawn(Default::default())?;
    let retired = w.spawn(Default::default())?;
    w.insert_component(table, 99u32);
    w.insert_sparse(sparse, 32i16);
    w.despawn(retired);
    let mut entities = w.query_filtered::<EntityId, ()>(0);
    entities.sort_unstable_by_key(|(id, _)| id.index);
    assert_eq!(
        entities,
        vec![(empty, empty), (table, table), (sparse, sparse)]
    );
    let mut hits = w.query_filtered::<Option<&u32>, Without<i16>>(0);
    hits.sort_unstable_by_key(|(id, _)| id.index);
    assert_eq!(hits, vec![(empty, None), (table, Some(&99))]);
    assert_eq!(
        w.query_filtered::<Option<&i16>, (Without<u32>, With<i16>)>(0),
        vec![(sparse, Some(&32))]
    );
    Ok(())
}

#[test]
fn p0_2_generic_relationships_hierarchy_bone_socket_and_cascade_despawn() -> anyhow::Result<()> {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct OwnedAttachment(EntityId);
    #[derive(Clone, Debug, Default, PartialEq, Eq)]
    struct OwnedAttachments(Vec<EntityId>);

    impl Relationship for OwnedAttachment {
        type Target = OwnedAttachments;
        fn target(&self) -> EntityId {
            self.0
        }
        const CASCADE_DESPAWN: bool = true;
    }
    impl RelationshipTarget for OwnedAttachments {
        type Relationship = OwnedAttachment;
        fn add_source(&mut self, source: EntityId) {
            if !self.0.contains(&source) {
                self.0.push(source);
            }
        }
        fn remove_source(&mut self, source: EntityId) -> bool {
            if let Some(i) = self.0.iter().position(|&x| x == source) {
                self.0.swap_remove(i);
                true
            } else {
                false
            }
        }
        fn sources(&self) -> &[EntityId] {
            &self.0
        }
    }

    let mut w = World::new(Default::default(), 2)?;
    w.register_relationship::<OwnedAttachment>();

    let parent_a = w.spawn(Default::default())?;
    let parent_b = w.spawn(Default::default())?;
    let child = w.spawn(Default::default())?;
    let weapon = w.spawn(Default::default())?;

    // Inserting `BoneSocketAttachment` directly automatically establishes BOTH
    // `BoneSocketChildren` AND `ChildOf`/`Children` + `SceneGraph` hierarchy!
    w.insert_component(
        weapon,
        BoneSocketAttachment {
            parent: parent_a,
            bone_index: 3,
            local_transform: Mat4::IDENTITY,
        },
    );
    assert_eq!(w.parent(weapon), Some(parent_a));
    assert_eq!(w.component::<ChildOf>(weapon), Some(&ChildOf(parent_a)));
    assert_eq!(
        w.component::<BoneSocketChildren>(parent_a)
            .map(RelationshipTarget::sources),
        Some(&[weapon][..])
    );

    // Reparenting `weapon` to `parent_b` clears mismatched `BoneSocketAttachment` & updates `Children`.
    w.insert_component(weapon, ChildOf(parent_b));
    assert_eq!(w.parent(weapon), Some(parent_b));
    assert!(w.component::<BoneSocketAttachment>(weapon).is_none());
    assert!(w.component::<BoneSocketChildren>(parent_a).is_none());
    assert!(w.component::<Children>(parent_a).is_none());
    assert_eq!(
        w.component::<Children>(parent_b)
            .map(RelationshipTarget::sources),
        Some(&[weapon][..])
    );

    // Cycle rejection via direct `ChildOf` insertion!
    w.insert_component(parent_b, ChildOf(weapon));
    assert_eq!(w.parent(parent_b), None);
    assert_eq!(w.component::<ChildOf>(parent_b), None);

    // LocalTransform hook marks hierarchy dirty automatically.
    w.attach(child, parent_a);
    w.insert_component(
        child,
        LocalTransform {
            position: Vec3::new(0.0, 2.0, 0.0),
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        },
    );
    w.set_world_transform(parent_a, DVec3::new(5.0, 0.0, 0.0), Quat::IDENTITY, None);
    w.propagate_hierarchy_transforms();
    assert_eq!(w.world_position(child), Some(DVec3::new(5.0, 2.0, 0.0)));

    // Custom `CASCADE_DESPAWN = true` relationship automatically despawns linked parts when owner dies!
    let owner = w.spawn(Default::default())?;
    let part1 = w.spawn(Default::default())?;
    let part2 = w.spawn(Default::default())?;
    w.insert_component(part1, OwnedAttachment(owner));
    w.insert_component(part2, OwnedAttachment(owner));
    assert_eq!(
        w.component::<OwnedAttachments>(owner)
            .unwrap()
            .sources()
            .len(),
        2
    );
    w.despawn(owner);
    assert!(!w.is_alive(owner));
    assert!(!w.is_alive(part1));
    assert!(!w.is_alive(part2));

    // Ordinary `ChildOf` (`CASCADE_DESPAWN = false`) detaches children instead of despawning them.
    w.despawn(parent_b);
    assert!(w.is_alive(weapon));
    assert_eq!(w.parent(weapon), None);
    assert_eq!(w.component::<ChildOf>(weapon), None);
    Ok(())
}

#[test]
fn p0_3_and_p1_1_unified_structural_events_multi_consumer_messages_and_observers()
-> anyhow::Result<()> {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Marked(u32);
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct DamageEvent {
        target: EntityId,
        amount: u32,
    }

    let mut w = World::new(Default::default(), 2)?;
    let observed_adds = Arc::new(Mutex::new(Vec::new()));
    let observed_removes = Arc::new(Mutex::new(Vec::new()));
    let observed_damage = Arc::new(Mutex::new(0u32));

    let a_log = Arc::clone(&observed_adds);
    w.observe::<OnAdd<Marked>>(move |ev, _, cmd| {
        a_log.lock().unwrap().push(ev.entity);
        cmd.insert(ev.entity, 777u64);
    });
    let r_log = Arc::clone(&observed_removes);
    w.observe::<OnRemove<Marked>>(move |ev, _, _| {
        r_log.lock().unwrap().push(ev.entity);
    });
    let d_log = Arc::clone(&observed_damage);
    let dmg_obs = w.observe::<DamageEvent>(move |ev, _, _| {
        *d_log.lock().unwrap() += ev.amount;
    });

    let seq0 = w.structural_event_seq();
    let mut c_phys = MessageCursor::<PhysicsActivityEvent>::new();
    let mut c_agents = MessageCursor::<PhysicsActivityEvent>::new();
    let mut c_res_a = MessageCursor::<ResidencyEvent>::new();
    let mut c_res_b = MessageCursor::<ResidencyEvent>::new();

    let e = w.spawn(EntitySpawnDesc {
        tags: EntityTags::PHYSICS_CAPABLE,
        ..Default::default()
    })?;
    w.insert_component(e, Marked(1));
    assert_eq!(w.component::<u64>(e), Some(&777u64));
    w.set_entity_sim_active(e, true);
    w.set_world_transform(e, DVec3::new(3.0, 0.0, 0.0), Quat::IDENTITY, None);
    w.trigger(DamageEvent {
        target: e,
        amount: 25,
    });
    assert!(w.unobserve::<DamageEvent>(dmg_obs));
    w.trigger(DamageEvent {
        target: e,
        amount: 100,
    });
    w.remove_component::<Marked>(e);
    w.despawn(e);

    // Both independent cursors observe identical PhysicsActivityEvent and ResidencyEvent streams!
    let ev_phys: Vec<_> = w.read_messages(&mut c_phys).copied().collect();
    let ev_agents: Vec<_> = w.read_messages(&mut c_agents).copied().collect();
    assert_eq!(ev_phys, ev_agents);
    assert_eq!(
        ev_phys,
        vec![
            PhysicsActivityEvent {
                entity: e,
                active: true
            },
            PhysicsActivityEvent {
                entity: e,
                active: false
            },
        ]
    );
    let res_a: Vec<_> = w.read_messages(&mut c_res_a).copied().collect();
    let res_b: Vec<_> = w.read_messages(&mut c_res_b).copied().collect();
    assert_eq!(res_a, res_b);
    assert_eq!(res_a.len(), 2);

    // Unified journal recorded Spawned, ComponentAdded, ActivityChanged, TransformChanged, ComponentRemoved, Despawned.
    let journal: Vec<_> = w.structural_events_since(seq0).map(|(_, ev)| ev).collect();
    assert!(
        journal
            .iter()
            .any(|ev| matches!(ev, StructuralEvent::Spawned { entity, .. } if *entity == e))
    );
    assert!(
        journal.iter().any(
            |ev| matches!(ev, StructuralEvent::TransformChanged { entity, .. } if *entity == e)
        )
    );
    assert!(
        journal
            .iter()
            .any(|ev| matches!(ev, StructuralEvent::Despawned { entity, .. } if *entity == e))
    );
    assert_eq!(*observed_adds.lock().unwrap(), vec![e]);
    assert_eq!(*observed_removes.lock().unwrap(), vec![e]);
    assert_eq!(*observed_damage.lock().unwrap(), 25);

    // Epoch retention prunes messages older than 2 epochs cleanly.
    w.send_message(42_u128);
    w.advance_message_epoch(); // epoch 1
    w.advance_message_epoch(); // epoch 2 (min_epoch = 0 -> retains epoch 0)
    let mut late = MessageCursor::<u128>::new();
    assert_eq!(
        w.peek_messages(&late).copied().collect::<Vec<_>>(),
        vec![42]
    );
    w.advance_message_epoch(); // epoch 3 (min_epoch = 1 -> prunes epoch 0)
    assert!(w.messages_missed(&late));
    assert!(w.read_messages(&mut late).next().is_none());
    Ok(())
}

#[test]
fn p1_2_resource_change_ticks_lazy_res_mut_schedule_and_streaming_config() -> anyhow::Result<()> {
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct SimSettings {
        gravity: f32,
    }

    let mut w = World::new(Default::default(), 2)?;
    let t0 = w.change_tick();
    w.insert_resource(SimSettings { gravity: 9.81 });
    assert!(w.is_resource_added::<SimSettings>(t0));
    assert!(w.is_resource_changed::<SimSettings>(t0));

    let t1 = w.change_tick();
    assert!(!w.is_resource_changed::<SimSettings>(t1));
    // Lazy `ResMut` read-only deref does NOT stamp `changed` tick!
    {
        let r = w.resource_mut_tracked::<SimSettings>().unwrap();
        assert!((r.gravity - 9.81).abs() < 1e-6);
    }
    assert!(!w.is_resource_changed::<SimSettings>(t1));
    // Writing through `ResMut` DOES stamp `changed` tick!
    {
        let mut r = w.resource_mut_tracked::<SimSettings>().unwrap();
        r.gravity = 3.71;
    }
    assert!(w.is_resource_changed::<SimSettings>(t1));
    assert!(!w.is_resource_added::<SimSettings>(t1));

    // Schedule `add_resource_mut` stamps `changed` tick automatically.
    let t2 = w.change_tick();
    let mut sched = Schedule::default();
    sched.add_resource_mut::<SimSettings>(|s, _, _| s.gravity = 1.62);
    sched.run(&mut w, SystemContext::default())?;
    assert!(w.is_resource_changed::<SimSettings>(t2));
    assert_eq!(
        w.resource::<SimSettings>(),
        Some(&SimSettings { gravity: 1.62 })
    );

    // Removing a resource records removal tick cleanly.
    let t3 = w.change_tick();
    assert!(w.remove_resource::<SimSettings>().is_some());
    assert!(w.is_resource_removed::<SimSettings>(t3));
    assert!(w.resource_changed_or_removed::<SimSettings>(t3));

    // Mutating `StreamingConfig` directly via `world.resource_mut::<StreamingConfig>()`
    // automatically invalidates `last_stream_hash` without needing any manual setter!
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::new(3, 0, 0), // center ~448m away from origin
        ..Default::default()
    });
    let s1 = w.stream_frame_view(
        crate::StreamSources::camera(DVec3::ZERO),
        Default::default(),
        1,
        Some(1.0 / 60.0),
    )?;
    assert_eq!(s1.activated_chunks, 0);
    // Second identical frame skips grid scan in O(1).
    let s2 = w.stream_frame_view(
        crate::StreamSources::camera(DVec3::ZERO),
        Default::default(),
        2,
        Some(1.0 / 60.0),
    )?;
    assert_eq!(s2.skipped_updates, 1);
    // Expand `StreamingConfig` directly through `resource_mut` — hash MUST invalidate!
    {
        let cfg = w.resource_mut::<StreamingConfig>().unwrap();
        cfg.loading_range_m = 600.0;
        cfg.preload_margin_m = 128.0;
    }
    let s3 = w.stream_frame_view(
        crate::StreamSources::camera(DVec3::ZERO),
        Default::default(),
        3,
        Some(1.0 / 60.0),
    )?;
    assert_eq!(s3.skipped_updates, 0);
    assert_eq!(s3.activated_chunks, 1);
    Ok(())
}

#[test]
fn p1_3_typed_queries_changed_added_removed_delta_sparse_and_schedule_filters() -> anyhow::Result<()>
{
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Health(i32);
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Armor(i32);
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Frozen;

    let mut w = World::new(Default::default(), 2)?;
    w.register_component::<Frozen>()
        .storage(StoragePolicy::Sparse);

    let a = w.spawn(Default::default())?;
    let b = w.spawn(Default::default())?;
    let c = w.spawn(Default::default())?;
    w.insert_bundle(a, (Health(100), Armor(10)));
    w.insert_bundle(b, (Health(80), Armor(20)));
    w.insert_bundle(c, (Health(60), Armor(30)));
    w.insert_component(b, Frozen);

    let t0 = w.change_tick();
    // Mutate only `a` and `b`, then query `Changed<Health>` combined with `Without<Frozen>` (sparse!).
    w.component_mut::<Health>(a).unwrap().0 = 90;
    w.component_mut::<Health>(b).unwrap().0 = 70;
    let changed_unfrozen =
        w.query_filtered::<(&Health, &Armor), (Changed<Health>, Without<Frozen>)>(t0);
    assert_eq!(changed_unfrozen, vec![(a, (&Health(90), &Armor(10)))]);

    // `Added<Health>` ignores mutated `a`/`b` and only yields newly spawned `d`.
    let d = w.spawn(Default::default())?;
    w.insert_bundle(d, (Health(50), Armor(5)));
    let added = w.query_filtered::<&Health, Added<Health>>(t0);
    assert_eq!(added, vec![(d, &Health(50))]);

    // `ComponentDelta<Health>` combines removed + changed in one call.
    let t1 = w.change_tick();
    w.remove_component::<Health>(c);
    w.component_mut::<Health>(d).unwrap().0 = 45;
    let delta = w.delta::<Health>(t1);
    assert!(!delta.is_overflowed());
    assert!(delta.has_any());
    let mut visited = Vec::new();
    assert!(delta.apply(|id, val| visited.push((id, val.copied()))));
    assert_eq!(visited, vec![(c, None), (d, Some(Health(45)))]);
    let rem = w.removed::<Health>(t1);
    assert_eq!(rem.iter().unwrap().collect::<Vec<_>>(), vec![c]);

    // Schedule `QueryBuilder::changed::<Health>()` + `PageView::changed_indices::<Health>()`.
    let mut sched = Schedule::default();
    let seen = Arc::new(Mutex::new(Vec::<EntityId>::new()));
    let seen_cb = Arc::clone(&seen);
    let sys = sched.add_page_query(
        QueryBuilder::new().read::<Health>().changed::<Health>(),
        move |page, _, _| {
            let ids = page.ids();
            let mut lock = seen_cb.lock().unwrap();
            for row in page.changed_indices::<Health>() {
                lock.push(ids[row]);
            }
        },
    );
    sched.set_active_only(sys, false);

    // First run sees all live entities (`last_run_tick == 0`): a, b, d.
    sched.run(&mut w, SystemContext::default())?;
    assert_eq!(seen.lock().unwrap().len(), 3);
    seen.lock().unwrap().clear();

    // Second run with NO changes skips everything!
    sched.run(&mut w, SystemContext::default())?;
    assert!(seen.lock().unwrap().is_empty());

    // Mutate only `a` -> third run sees ONLY `a`!
    w.component_mut::<Health>(a).unwrap().0 = 85;
    sched.run(&mut w, SystemContext::default())?;
    assert_eq!(*seen.lock().unwrap(), vec![a]);
    Ok(())
}

#[test]
fn skin_children_spatial_indexed_and_partition_origin_resources_sync_automatically()
-> anyhow::Result<()> {
    let mut w = World::new(Default::default(), 2)?;

    // 1. `SkinComponent` relationship maintains `SkinChildren` on pose source (skipping self-links).
    let root = w.spawn(Default::default())?;
    let armor = w.spawn(Default::default())?;
    w.insert_component(root, SkinComponent { pose_source: root });
    assert!(w.component::<SkinChildren>(root).is_none());
    w.insert_component(armor, SkinComponent { pose_source: root });
    assert_eq!(
        w.component::<SkinChildren>(root)
            .map(RelationshipTarget::sources),
        Some(&[armor][..])
    );
    w.despawn(root);
    assert!(w.is_alive(armor));
    assert!(w.component::<SkinComponent>(armor).is_none());

    // 2. `SpatialIndexed` automatically upserts/moves/removes in `SpatialHashGrid` with zero archetype move.
    let agent = w.spawn(EntitySpawnDesc {
        world_position: DVec3::new(2.0, 0.0, 2.0),
        ..Default::default()
    })?;
    let arch_before = w.location(agent).unwrap().archetype_row();
    w.insert_component(agent, crate::SpatialIndexed::new(0.5, 0b101));
    assert_eq!(w.location(agent).unwrap().archetype_row(), arch_before);
    assert_eq!(w.spatial_grid().len(), 1);
    let mut hits = Vec::new();
    w.spatial_grid()
        .query_radius_3d(DVec3::new(2.0, 0.0, 2.0), 1.0, 0b001, &mut hits);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].0, agent);

    // Moving `agent` via `set_world_transform` updates `SpatialHashGrid` automatically!
    w.set_world_transform(agent, DVec3::new(40.0, 0.0, 40.0), Quat::IDENTITY, None);
    hits.clear();
    w.spatial_grid()
        .query_radius_3d(DVec3::new(2.0, 0.0, 2.0), 1.0, 0b001, &mut hits);
    assert!(hits.is_empty());
    w.spatial_grid()
        .query_radius_3d(DVec3::new(40.0, 0.0, 40.0), 1.0, 0b001, &mut hits);
    assert_eq!(hits.len(), 1);

    // Removing `SpatialIndexed` cleanly removes from `SpatialHashGrid`.
    w.remove_component::<crate::SpatialIndexed>(agent);
    assert!(w.spatial_grid().is_empty());

    // 3. Direct mutation of `SimulationOrigins` resource invalidates streaming hash without setters.
    w.register_chunk_blueprint(ChunkBlueprint {
        coord: IVec3::new(8, 0, 0), // ~1088m away from origin
        ..Default::default()
    });
    let s1 = w.stream_frame_view(
        crate::StreamSources::camera(DVec3::ZERO),
        Default::default(),
        1,
        Some(1.0 / 60.0),
    )?;
    assert_eq!(
        w.chunk_residency(IVec3::new(8, 0, 0)),
        crate::ChunkResidency::Unloaded
    );
    let _ = s1;
    let s2 = w.stream_frame_view(
        crate::StreamSources::camera(DVec3::ZERO),
        Default::default(),
        2,
        Some(1.0 / 60.0),
    )?;
    assert_eq!(s2.skipped_updates, 1);
    // Directly push an origin near chunk (8, 0, 0) via `resource_mut::<SimulationOrigins>()`.
    w.resource_mut::<crate::SimulationOrigins>()
        .unwrap()
        .0
        .push(DVec3::new(1088.0, 0.0, 64.0));
    let s3 = w.stream_frame_view(
        crate::StreamSources::camera(DVec3::ZERO),
        Default::default(),
        3,
        Some(1.0 / 60.0),
    )?;
    assert_eq!(s3.skipped_updates, 0);
    assert_eq!(
        w.chunk_residency(IVec3::new(8, 0, 0)),
        crate::ChunkResidency::Activated
    );
    Ok(())
}
