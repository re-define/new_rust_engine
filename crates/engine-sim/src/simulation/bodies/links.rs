//! Incremental O(changed) physics `JointLink` synchronization driven by ECS deltas,
//! `JointChildren` inverse links, and body lifecycle transitions.

use super::*;

impl BodyBindings {
    fn remove_live_link(&mut self, child: EntityId, parent: EntityId) {
        if let Some(kids) = self.live_links_by_parent.get_mut(&parent) {
            if let Some(pos) = kids.iter().position(|&id| id == child) {
                kids.swap_remove(pos);
            }
            if kids.is_empty() {
                self.live_links_by_parent.remove(&parent);
            }
        }
    }

    fn record_pending_parent(&mut self, parent: EntityId, child: EntityId) {
        let list = self.pending_links_by_parent.entry(parent).or_default();
        if !list.contains(&child) {
            list.push(child);
        }
    }

    /// Incremental O(changed) joint synchronization driven by `world.delta::<JointLink>`,
    /// `JointChildren` inverse relationships, and body lifecycle transitions (`self.body_events`).
    pub(super) fn sync_links(&mut self, world: &World, input: &mut PhysicsInputBuffer) {
        let link_delta = world.delta::<engine_physics::JointLink>(self.link_tick);
        let rebuild = self.link_world_id != world.world_id() || link_delta.is_overflowed();
        if !rebuild && self.body_events.is_empty() && !link_delta.has_any() {
            self.link_tick = world.change_tick();
            return;
        }

        let mut candidates = Vec::new();
        if rebuild {
            self.link_world_id = world.world_id();
            self.pending_links_by_parent.clear();
            candidates.extend(self.links.keys().copied());
            candidates.extend(world.query::<engine_physics::JointLink>().map(|(id, _)| id));
        } else {
            link_delta.apply(|id, _| candidates.push(id));
            for &entity in &self.body_events {
                candidates.push(entity);
                if let Some(kids) = self.live_links_by_parent.get(&entity) {
                    candidates.extend_from_slice(kids);
                }
                if let Some(kids) = self.pending_links_by_parent.remove(&entity) {
                    candidates.extend(kids);
                }
                if let Some(kids) = world.component::<crate::simulation::JointChildren>(entity) {
                    candidates.extend_from_slice(&kids.0);
                }
            }
        }
        self.link_tick = world.change_tick();
        if candidates.is_empty() {
            return;
        }
        candidates.sort_unstable_by_key(|id| id.to_u64());
        candidates.dedup();

        for child in candidates {
            let desired = world
                .component::<engine_physics::JointLink>(child)
                .copied()
                .filter(|link| link.parent != child);
            if let Some(&existing) = self.links.get(&child) {
                let keep = !self.replaced.contains(&child)
                    && !self.replaced.contains(&existing.parent)
                    && self.live.contains_key(&child)
                    && self.live.contains_key(&existing.parent)
                    && desired == Some(existing);
                if keep {
                    continue;
                }
                self.links.remove(&child);
                self.remove_live_link(child, existing.parent);
                input.remove_joints.push(child);
            }
            if let Some(link) = desired {
                if self.live.contains_key(&child) && self.live.contains_key(&link.parent) {
                    self.links.insert(child, link);
                    self.live_links_by_parent
                        .entry(link.parent)
                        .or_default()
                        .push(child);
                    input.joints.push((child, link));
                } else if !self.live.contains_key(&link.parent) {
                    self.record_pending_parent(link.parent, child);
                }
            }
        }
    }
}
