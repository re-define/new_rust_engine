//! Compositional `SceneGraph` (parent-child hierarchy keyed purely by `EntityId`).

use engine_core::EntityId;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default)]
struct GraphLinks {
    parent: Option<EntityId>,
    first_child: Option<EntityId>,
    prev_sibling: Option<EntityId>,
    next_sibling: Option<EntityId>,
}

/// Compositional parent-child Scene Graph independent of chunk storage location.
#[derive(Default)]
pub struct SceneGraph {
    links: HashMap<EntityId, GraphLinks>,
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
        let old_first = self
            .links
            .entry(parent)
            .or_default()
            .first_child
            .replace(child);
        if let Some(first) = old_first {
            self.links.get_mut(&first).unwrap().prev_sibling = Some(child);
        }
        let child_links = self.links.entry(child).or_default();
        child_links.parent = Some(parent);
        child_links.prev_sibling = None;
        child_links.next_sibling = old_first;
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
    }

    pub fn remove_entity(&mut self, entity: EntityId) -> Vec<EntityId> {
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
        children
    }

    pub fn parent(&self, entity: EntityId) -> Option<EntityId> {
        self.links.get(&entity).and_then(|l| l.parent)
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
}

#[test]
fn unlink_middle_head_tail_and_parent_preserves_descendants() {
    let [root, a, b, c, d, leaf] = [0, 1, 2, 3, 4, 5].map(|i| EntityId::new(i, 1));
    let mut g = SceneGraph::default();
    for id in [a, b, c, d] {
        g.attach(id, root);
    }
    g.attach(leaf, b);
    g.detach(c);
    g.attach(a, c);
    assert_eq!(g.children(root).collect::<Vec<_>>(), [d, b]);
    g.remove_entity(d);
    assert_eq!(g.children(root).collect::<Vec<_>>(), [b]);
    g.attach(c, root);
    assert_eq!(g.remove_entity(root), [c, b]);
    assert_eq!(g.parent(c), None);
    assert_eq!(g.parent(b), None);
    assert_eq!(g.parent(a), Some(c));
    assert_eq!(g.parent(leaf), Some(b));
    g.attach(b, c);
    assert_eq!(g.children(c).collect::<Vec<_>>(), [b, a]);
    assert_eq!(g.remove_entity(b), [leaf]);
    assert_eq!(g.children(c).collect::<Vec<_>>(), [a]);
}
