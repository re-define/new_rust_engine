//! Parent-child transform hierarchy and skeletal bone-socket attachment on `World`.

use super::{BoneSocketAttachment, World};
use engine_core::EntityId;

impl World {
    pub fn hierarchy_depth(&self, id: EntityId) -> u16 {
        self.hierarchy.depth(id)
    }

    /// Atomically attach `child` to `parent` with a `LocalTransform` for top-down propagation.
    pub fn attach_with_local_transform(
        &mut self,
        child: EntityId,
        parent: EntityId,
        local: crate::LocalTransform,
    ) -> bool {
        if !self.attach(child, parent) {
            return false;
        }
        self.insert_component(child, local);
        self.hierarchy.mark_dirty(child);
        true
    }

    /// Propagate dirty parent-child `LocalTransform` hierarchies in strict ascending topological
    /// depth order (`1..=max_depth`) in a single pass. Returns the number of updated children.
    /// Entities with an active `BoneSocketAttachment` are skipped (driven by skeleton sockets).
    pub fn propagate_hierarchy_transforms(&mut self) -> u32 {
        if !self.hierarchy.has_dirty() {
            return 0;
        }
        let pairs = self.hierarchy.drain_dirty_topological();
        let mut updated = 0u32;
        for (child, parent) in pairs {
            if !self.is_alive(child) || !self.is_alive(parent) {
                continue;
            }
            if self.component::<BoneSocketAttachment>(child).is_some() {
                continue;
            }
            let Some(&local) = self.component::<crate::LocalTransform>(child) else {
                continue;
            };
            let Some(parent_pos) = self.world_position(parent) else {
                continue;
            };
            let Some(parent_row) = self.get_row(parent) else {
                continue;
            };
            let parent_rot = parent_row.transform.rot();
            let parent_scl = parent_row.transform.scl();
            let world_pos = parent_pos + (parent_rot * (parent_scl * local.position)).as_dvec3();
            let world_rot = (parent_rot * local.rotation).normalize();
            let world_scl = parent_scl * local.scale;
            self.write_world_transform_inner(child, world_pos, world_rot, Some(world_scl), false);
            updated += 1;
        }
        updated
    }

    pub fn children(&self, id: EntityId) -> impl Iterator<Item = EntityId> + '_ {
        self.hierarchy.children(id)
    }

    pub fn parent(&self, id: EntityId) -> Option<EntityId> {
        self.hierarchy.parent(id)
    }

    pub fn attach(&mut self, child: EntityId, parent: EntityId) -> bool {
        if !self.is_alive(child) || !self.is_alive(parent) {
            return false;
        }
        self.hierarchy.attach(child, parent);
        let attached = self.parent(child) == Some(parent);
        if attached
            && self
                .component::<BoneSocketAttachment>(child)
                .is_some_and(|a| a.parent != parent)
        {
            self.set_bone_attachment(child, None);
        }
        attached
    }

    pub fn detach(&mut self, child: EntityId) {
        self.hierarchy.detach(child);
        self.remove_component::<BoneSocketAttachment>(child);
    }

    /// Attach a socket atomically with its hierarchy link. Clearing a socket
    /// keeps an ordinary parent link, detach removes both.
    pub fn set_bone_attachment(
        &mut self,
        child: EntityId,
        attachment: Option<BoneSocketAttachment>,
    ) -> bool {
        if let Some(a) = attachment {
            self.attach(child, a.parent) && self.insert_component(child, a)
        } else {
            self.remove_component::<BoneSocketAttachment>(child);
            self.is_alive(child)
        }
    }
}
