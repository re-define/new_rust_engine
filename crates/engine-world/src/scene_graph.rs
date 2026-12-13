//! Compositional `SceneGraph` (parent-child hierarchy keyed purely by `EntityId`).

use engine_core::EntityId;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, Default)]
struct GraphLinks {
    parent: Option<EntityId>,
    first_child: Option<EntityId>,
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
        let old_first = self.links.entry(parent).or_default().first_child;
        self.links.entry(parent).or_default().first_child = Some(child);
        let child_links = self.links.entry(child).or_default();
        child_links.parent = Some(parent);
        child_links.next_sibling = old_first;
    }

    pub fn detach(&mut self, child: EntityId) {
        let Some(old_parent) = self.links.get(&child).and_then(|l| l.parent) else {
            return;
        };
        let next_sib = self.links.get(&child).and_then(|l| l.next_sibling);
        if let Some(p) = self.links.get_mut(&old_parent) {
            if p.first_child == Some(child) {
                p.first_child = next_sib;
            } else {
                let mut cur = p.first_child;
                while let Some(id) = cur {
                    let next = self.links.get(&id).and_then(|l| l.next_sibling);
                    if next == Some(child) {
                        if let Some(node) = self.links.get_mut(&id) {
                            node.next_sibling = next_sib;
                        }
                        break;
                    }
                    cur = next;
                }
            }
        }
        if let Some(c) = self.links.get_mut(&child) {
            c.parent = None;
            c.next_sibling = None;
        }
    }

    pub fn remove_entity(&mut self, entity: EntityId) -> Vec<EntityId> {
        let children: Vec<EntityId> = self.children(entity).collect();
        for &c in &children {
            self.detach(c);
        }
        self.detach(entity);
        self.links.remove(&entity);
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
