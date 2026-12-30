//! Compositional `SceneGraph` (parent-child hierarchy keyed purely by `EntityId`)
//! with topological depth maintenance and dirty-flag top-down transform propagation.

use engine_core::EntityId;
use glam::{Quat, Vec3};
use std::collections::{HashMap, HashSet};

/// Local TRS relative to a `SceneGraph` parent for hierarchical transform propagation.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LocalTransform {
    pub position: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Default for LocalTransform {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct GraphLinks {
    parent: Option<EntityId>,
    first_child: Option<EntityId>,
    prev_sibling: Option<EntityId>,
    next_sibling: Option<EntityId>,
    /// Topological depth from root (`0` = root, `parent.depth + 1` = child).
    depth: u16,
}

/// Compositional parent-child Scene Graph independent of chunk storage location.
/// Maintains exact topological depth per node and tracks dirty roots for single-pass
/// ascending-depth transform propagation (`World::propagate_hierarchy_transforms`).
#[derive(Default)]
pub struct SceneGraph {
    links: HashMap<EntityId, GraphLinks>,
    dirty: HashSet<EntityId>,
}

impl SceneGraph {
    pub fn attach(&mut self, child: EntityId, parent: EntityId) {
        // Check before detaching so a rejected reparent preserves the old tree.
        let mut ancestor = Some(parent);
        while let Some(id) = ancestor {
            if id == child {
                return;
            }
            ancestor = self.parent(id);
        }
        self.detach(child);
        let parent_depth = self.links.entry(parent).or_default().depth;
        let old_first = self
            .links
            .get_mut(&parent)
            .unwrap()
            .first_child
            .replace(child);
        if let Some(first) = old_first {
            self.links.get_mut(&first).unwrap().prev_sibling = Some(child);
        }
        let child_links = self.links.entry(child).or_default();
        child_links.parent = Some(parent);
        child_links.prev_sibling = None;
        child_links.next_sibling = old_first;
        self.update_subtree_depth(child, parent_depth.saturating_add(1));
        self.dirty.insert(child);
    }

    fn update_subtree_depth(&mut self, root: EntityId, new_depth: u16) {
        let mut stack = vec![(root, new_depth)];
        while let Some((id, d)) = stack.pop() {
            if let Some(node) = self.links.get_mut(&id) {
                node.depth = d;
                let mut cur = node.first_child;
                let child_depth = d.saturating_add(1);
                while let Some(c) = cur {
                    stack.push((c, child_depth));
                    cur = self.links.get(&c).and_then(|l| l.next_sibling);
                }
            }
        }
    }

    // A streamed cell can contain thousands of siblings in any retirement
    // order. Unlink in O(1) without rescanning the parent's child list.
    fn unlink(&mut self, links: GraphLinks) {
        let Some(parent) = links.parent else { return };
        if let Some(prev) = links.prev_sibling {
            self.links.get_mut(&prev).unwrap().next_sibling = links.next_sibling;
        } else {
            self.links.get_mut(&parent).unwrap().first_child = links.next_sibling;
        }
        if let Some(next) = links.next_sibling {
            self.links.get_mut(&next).unwrap().prev_sibling = links.prev_sibling;
        }
    }

    pub fn detach(&mut self, child: EntityId) {
        let Some(node) = self.links.get_mut(&child) else {
            return;
        };
        let old = *node;
        node.parent = None;
        node.prev_sibling = None;
        node.next_sibling = None;
        self.unlink(old);
        self.update_subtree_depth(child, 0);
        self.dirty.remove(&child);
    }

    pub fn remove_entity(&mut self, entity: EntityId) -> Vec<EntityId> {
        self.dirty.remove(&entity);
        let Some(links) = self.links.remove(&entity) else {
            return Vec::new();
        };
        self.unlink(links);
        let mut next = links.first_child;
        let mut children = Vec::new();
        while let Some(child) = next {
            let node = self.links.get_mut(&child).unwrap();
            children.push(child);
            node.parent = None;
            node.prev_sibling = None;
            next = node.next_sibling.take();
        }
        for &child in &children {
            self.update_subtree_depth(child, 0);
            self.dirty.remove(&child);
        }
        children
    }

    pub fn parent(&self, entity: EntityId) -> Option<EntityId> {
        self.links.get(&entity).and_then(|l| l.parent)
    }

    /// Topological depth of `entity` (`0` = root or unattached).
    pub fn depth(&self, entity: EntityId) -> u16 {
        self.links.get(&entity).map_or(0, |l| l.depth)
    }

    #[inline]
    pub fn has_children(&self, entity: EntityId) -> bool {
        self.links
            .get(&entity)
            .is_some_and(|l| l.first_child.is_some())
    }

    #[inline]
    pub fn has_dirty(&self) -> bool {
        !self.dirty.is_empty()
    }

    /// Mark an entity (and implicitly its descendant subtree) dirty for transform propagation.
    #[inline]
    pub fn mark_dirty(&mut self, entity: EntityId) {
        if self.links.contains_key(&entity) {
            self.dirty.insert(entity);
        }
    }

    /// Drain all dirty nodes and their descendants ordered strictly by ascending topological depth
    /// (`depth >= 1`) so every parent's world transform is guaranteed up-to-date before its children.
    pub fn drain_dirty_topological(&mut self) -> Vec<(EntityId, EntityId)> {
        if self.dirty.is_empty() {
            return Vec::new();
        }
        let mut visited: HashSet<EntityId> = HashSet::new();
        let mut stack: Vec<EntityId> = self.dirty.drain().collect();
        let mut ordered: Vec<(u16, EntityId, EntityId)> = Vec::new();

        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            let Some(&links) = self.links.get(&id) else {
                continue;
            };
            if let Some(parent) = links.parent {
                ordered.push((links.depth, id, parent));
            }
            let mut cur = links.first_child;
            while let Some(c) = cur {
                if !visited.contains(&c) {
                    stack.push(c);
                }
                cur = self.links.get(&c).and_then(|l| l.next_sibling);
            }
        }
        ordered.sort_unstable_by_key(|&(depth, child, _)| (depth, child.to_u64()));
        ordered
            .into_iter()
            .map(|(_, child, parent)| (child, parent))
            .collect()
    }

    pub fn children(&self, parent: EntityId) -> impl Iterator<Item = EntityId> + '_ {
        let mut cur = self.links.get(&parent).and_then(|l| l.first_child);
        std::iter::from_fn(move || {
            let id = cur?;
            cur = self.links.get(&id).and_then(|l| l.next_sibling);
            Some(id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_cycles_without_detaching_the_old_parent() {
        let [root, a, b, c] = [0, 1, 2, 3].map(|i| EntityId::new(i, 1));
        let mut graph = SceneGraph::default();
        graph.attach(a, root);
        graph.attach(b, a);
        graph.attach(c, b);
        graph.attach(a, c);
        assert_eq!(graph.parent(a), Some(root));
        assert_eq!(graph.children(root).collect::<Vec<_>>(), [a]);
        assert_eq!(graph.children(c).next(), None);
        assert_eq!(
            (
                graph.depth(root),
                graph.depth(a),
                graph.depth(b),
                graph.depth(c)
            ),
            (0, 1, 2, 3)
        );
    }

    #[test]
    fn unlink_middle_head_tail_and_parent_preserves_descendants() {
        let [root, a, b, c, d, leaf] = [0, 1, 2, 3, 4, 5].map(|i| EntityId::new(i, 1));
        let mut g = SceneGraph::default();
        for id in [a, b, c, d] {
            g.attach(id, root);
        }
        g.attach(leaf, b);
        assert_eq!(g.depth(leaf), 2);
        g.detach(c);
        assert_eq!(g.depth(c), 0);
        g.attach(a, c);
        assert_eq!(g.depth(a), 1);
        assert_eq!(g.children(root).collect::<Vec<_>>(), [d, b]);
        g.remove_entity(d);
        assert_eq!(g.children(root).collect::<Vec<_>>(), [b]);
        g.attach(c, root);
        assert_eq!(g.depth(a), 2);
        assert_eq!(g.remove_entity(root), [c, b]);
        assert_eq!(g.parent(c), None);
        assert_eq!(g.parent(b), None);
        assert_eq!(g.depth(c), 0);
        assert_eq!(g.depth(a), 1);
        assert_eq!(g.depth(leaf), 1);
        assert_eq!(g.parent(a), Some(c));
        assert_eq!(g.parent(leaf), Some(b));
        g.attach(b, c);
        assert_eq!(g.depth(leaf), 2);
        assert_eq!(g.children(c).collect::<Vec<_>>(), [b, a]);
        assert_eq!(g.remove_entity(b), [leaf]);
        assert_eq!(g.depth(leaf), 0);
        assert_eq!(g.children(c).collect::<Vec<_>>(), [a]);
    }
}
