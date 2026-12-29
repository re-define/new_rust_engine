use super::{BodyRecord, RapierBackend};
use crate::backend::{BodyKind, ContactEvent, TriggerEvent};
use crate::geometry::{local_to_world, na_to_vec3};
use engine_core::EntityId;
use glam::DVec3;
use rapier3d::prelude::*;
use std::collections::HashMap;
use std::sync::Mutex;

#[inline]
fn collider_entity(colliders: &ColliderSet, handle: ColliderHandle) -> EntityId {
    EntityId::from_u64(colliders[handle].user_data as u64)
}

/// Excludes contacts and intersections between a bone proxy and its own owning actor,
/// preserving full cross-actor bone-vs-capsule interaction symmetrically with `QueryWorld`.
pub(super) struct OwnerFilterHooks<'a> {
    pub(super) records: &'a HashMap<EntityId, BodyRecord>,
}

impl OwnerFilterHooks<'_> {
    fn allows_pair(&self, colliders: &ColliderSet, c1: ColliderHandle, c2: ColliderHandle) -> bool {
        let ea = collider_entity(colliders, c1);
        let eb = collider_entity(colliders, c2);
        let oa = self.records.get(&ea).and_then(|r| r.owner);
        let ob = self.records.get(&eb).and_then(|r| r.owner);
        oa != Some(eb) && ob != Some(ea) && (oa.is_none() || oa != ob)
    }
}

impl PhysicsHooks for OwnerFilterHooks<'_> {
    fn filter_contact_pair(&self, context: &PairFilterContext) -> Option<SolverFlags> {
        self.allows_pair(context.colliders, context.collider1, context.collider2)
            .then_some(SolverFlags::COMPUTE_IMPULSES)
    }

    fn filter_intersection_pair(&self, context: &PairFilterContext) -> bool {
        self.allows_pair(context.colliders, context.collider1, context.collider2)
    }
}

/// Read impulses while the solved manifolds still exist. A bounce can separate
/// the colliders before the end-of-step narrow phase runs.
pub(super) struct Contacts<'a> {
    ctx: ContactContext<'a>,
    events: Mutex<&'a mut Vec<ContactEvent>>,
}

impl<'a> Contacts<'a> {
    pub(super) fn new(
        records: &'a HashMap<EntityId, BodyRecord>,
        origin: DVec3,
        substep: u32,
        events: &'a mut Vec<ContactEvent>,
    ) -> Self {
        Self {
            ctx: ContactContext {
                records,
                origin,
                substep,
            },
            events: Mutex::new(events),
        }
    }
}

struct ContactContext<'a> {
    records: &'a HashMap<EntityId, BodyRecord>,
    origin: DVec3,
    substep: u32,
}

impl ContactContext<'_> {
    fn record(
        &self,
        bodies: &RigidBodySet,
        colliders: &ColliderSet,
        pair: &ContactPair,
        impulse: f32,
        events: &mut Vec<ContactEvent>,
    ) {
        let [a, b] = [pair.collider1, pair.collider2].map(|h| collider_entity(colliders, h));
        // Select the normal and point together, including compound subshapes.
        let Some((m, p)) = pair
            .manifolds
            .iter()
            .flat_map(|m| m.points.iter().map(move |p| (m, p)))
            .max_by(|(_, a), (_, b)| a.data.impulse.total_cmp(&b.data.impulse))
        else {
            return;
        };
        let normal = m.data.normal;
        let shape = colliders[pair.collider1].position() * m.subshape_pos1.unwrap_or_default();
        let point = shape * p.local_p1 + normal * (0.5 * p.dist);
        let va = self.records[&a].incoming_velocity(bodies, &point);
        let vb = self.records[&b].incoming_velocity(bodies, &point);
        events.push(ContactEvent {
            substep: self.substep,
            entity_a: a,
            entity_b: b,
            normal: na_to_vec3(&normal),
            point: local_to_world(self.origin, point.coords),
            normal_speeds: [va.dot(&normal), -vb.dot(&normal)],
            impulse,
        });
    }
}

impl EventHandler for Contacts<'_> {
    fn handle_collision_event(
        &self,
        _: &RigidBodySet,
        _: &ColliderSet,
        _: CollisionEvent,
        _: Option<&ContactPair>,
    ) {
    }

    fn handle_contact_force_event(
        &self,
        dt: f32,
        bodies: &RigidBodySet,
        colliders: &ColliderSet,
        pair: &ContactPair,
        force: f32,
    ) {
        let mut events = self.events.lock().unwrap();
        self.ctx
            .record(bodies, colliders, pair, force * dt, &mut events);
    }
}

impl RapierBackend {
    /// Newly overlapping pairs may be separated by a trigger before any
    /// impulse is solved. Report the contact with zero physical impulse and
    /// apply matching trigger-zone velocity kicks.
    pub(super) fn process_post_step_contacts_and_triggers(&mut self) {
        let ctx = ContactContext {
            records: &self.entity_map,
            origin: self.physics_origin,
            substep: self.substep,
        };
        let mut trigger_kicks = Vec::new();
        for pair in self.narrow_phase.contact_pairs() {
            if !pair.has_any_active_contact {
                continue;
            }
            if pair.total_impulse_magnitude() == 0. {
                ctx.record(
                    &self.bodies,
                    &self.colliders,
                    pair,
                    0.,
                    &mut self.last_contacts,
                );
            }
            if self.trigger_zones.is_empty() {
                continue;
            }
            let [ea, eb] =
                [pair.collider1, pair.collider2].map(|h| collider_entity(&self.colliders, h));
            let (ra, rb) = (&self.entity_map[&ea], &self.entity_map[&eb]);
            if let Some(&imp) = self.trigger_zones.get(&ea)
                && rb.kind == BodyKind::Dynamic
            {
                trigger_kicks.push((ea, eb, rb.rb, imp));
            } else if let Some(&imp) = self.trigger_zones.get(&eb)
                && ra.kind == BodyKind::Dynamic
            {
                trigger_kicks.push((eb, ea, ra.rb, imp));
            }
        }
        for (trig_e, other_e, rb_handle, impulse) in trigger_kicks {
            let body = &mut self.bodies[rb_handle];
            let v = *body.linvel();
            let mut next_v = v;
            let mut applied = false;
            if (impulse.y > 1e-4 && v.y < impulse.y * 0.6)
                || (impulse.y < -1e-4 && v.y > impulse.y * 0.6)
            {
                next_v.y = impulse.y;
                applied = true;
            }
            if impulse.x.abs() > 1e-4 || impulse.z.abs() > 1e-4 {
                next_v.x += impulse.x;
                next_v.z += impulse.z;
                applied = true;
            }
            if applied {
                body.set_linvel(next_v, true);
                self.last_triggers.push(TriggerEvent {
                    trigger_entity: trig_e,
                    other_entity: other_e,
                    impulse_applied: impulse,
                });
            }
        }
    }
}
