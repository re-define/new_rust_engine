//! Unbounded hierarchical dot-separated Gameplay Tags (inspired by UE `FGameplayTag`).
//!
//! Complements the compact `u128` [`EntityTags`] hot-path bitmask by providing an
//! open, zero-ceiling semantic tag space (`u32` interned handles, up to 4B tags) with
//! O(1) hierarchical prefix matching (e.g., `"Status.Combat.Stunned"` matches
//! `"Status.Combat"` and `"Status"`).

use std::collections::HashMap;
use std::sync::Arc;

/// Compact 32-bit interned handle to a registered hierarchical gameplay tag.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct GameplayTag(pub u32);

impl GameplayTag {
    pub const INVALID: Self = Self(u32::MAX);

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.0 != u32::MAX
    }
}

struct TagEntry {
    name: Arc<str>,
    parent: Option<GameplayTag>,
    /// Precomputed inclusive ancestor chain (`[self, parent, grandparent, ...]`) for O(depth) matching.
    ancestors: Vec<GameplayTag>,
}

/// Open interning registry for hierarchical dot-separated gameplay tags.
///
/// Registering `"Faction.Guard.Captain"` automatically registers `"Faction"` and
/// `"Faction.Guard"` as ancestors so queries against any prefix succeed without
/// string splitting at runtime.
#[derive(Default)]
pub struct GameplayTagRegistry {
    by_name: HashMap<Arc<str>, GameplayTag>,
    entries: Vec<TagEntry>,
}

impl GameplayTagRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern `name` (dot-separated segments like `"Character.State.Stunned"`),
    /// returning its stable [`GameplayTag`] handle. Automatically registers parent prefixes.
    pub fn register(&mut self, name: &str) -> GameplayTag {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return GameplayTag::INVALID;
        }
        if let Some(&existing) = self.by_name.get(trimmed) {
            return existing;
        }
        let parent = trimmed
            .rfind('.')
            .map(|dot| self.register(&trimmed[..dot]))
            .filter(|t| t.is_valid());
        let id = GameplayTag(self.entries.len() as u32);
        let ancestor_len = 1 + parent.map_or(0, |p| self.entries[p.0 as usize].ancestors.len());
        let mut ancestors = Vec::with_capacity(ancestor_len);
        ancestors.push(id);
        if let Some(p) = parent {
            ancestors.extend_from_slice(&self.entries[p.0 as usize].ancestors);
        }
        let arc: Arc<str> = Arc::from(trimmed);
        self.by_name.insert(Arc::clone(&arc), id);
        self.entries.push(TagEntry {
            name: arc,
            parent,
            ancestors,
        });
        id
    }

    #[inline]
    pub fn get(&self, name: &str) -> Option<GameplayTag> {
        self.by_name.get(name.trim()).copied()
    }

    #[inline]
    pub fn name(&self, tag: GameplayTag) -> Option<&str> {
        self.entries.get(tag.0 as usize).map(|e| e.name.as_ref())
    }

    #[inline]
    pub fn parent(&self, tag: GameplayTag) -> Option<GameplayTag> {
        self.entries.get(tag.0 as usize)?.parent
    }

    /// Returns true if `tag` equals `ancestor` or descends from `ancestor` in the hierarchy.
    #[inline]
    pub fn matches(&self, tag: GameplayTag, ancestor: GameplayTag) -> bool {
        if tag == ancestor {
            return tag.is_valid();
        }
        self.entries
            .get(tag.0 as usize)
            .is_some_and(|e| e.ancestors.contains(&ancestor))
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Per-entity sorted container of [`GameplayTag`]s (stored via `StoragePolicy::Sparse` in ECS
/// so attaching/detaching arbitrary gameplay tags never triggers archetype migration).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GameplayTagContainer {
    tags: Vec<GameplayTag>,
}

impl GameplayTagContainer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add `tag` if valid and not already present. Returns `true` if newly inserted.
    pub fn add(&mut self, tag: GameplayTag) -> bool {
        if !tag.is_valid() {
            return false;
        }
        match self.tags.binary_search(&tag) {
            Ok(_) => false,
            Err(pos) => {
                self.tags.insert(pos, tag);
                true
            }
        }
    }

    /// Remove `tag` if present. Returns `true` if removed.
    pub fn remove(&mut self, tag: GameplayTag) -> bool {
        match self.tags.binary_search(&tag) {
            Ok(pos) => {
                self.tags.remove(pos);
                true
            }
            Err(_) => false,
        }
    }

    #[inline]
    pub fn has_exact(&self, tag: GameplayTag) -> bool {
        self.tags.binary_search(&tag).is_ok()
    }

    /// True if any tag in this container equals or descends from `query`.
    #[inline]
    pub fn has_matching(&self, query: GameplayTag, registry: &GameplayTagRegistry) -> bool {
        self.tags.iter().any(|&t| registry.matches(t, query))
    }

    /// True if this container matches at least one tag in `other`.
    #[inline]
    pub fn has_any(&self, other: &Self, registry: &GameplayTagRegistry) -> bool {
        other.tags.iter().any(|&q| self.has_matching(q, registry))
    }

    /// True if this container matches every tag in `required`.
    #[inline]
    pub fn has_all(&self, required: &Self, registry: &GameplayTagRegistry) -> bool {
        required
            .tags
            .iter()
            .all(|&q| self.has_matching(q, registry))
    }

    #[inline]
    pub fn as_slice(&self) -> &[GameplayTag] {
        &self.tags
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.tags.len()
    }

    #[inline]
    pub fn clear(&mut self) {
        self.tags.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hierarchical_tags_match_ancestors_without_bitmask_ceiling() {
        let mut reg = GameplayTagRegistry::new();
        let elite = reg.register("Character.Faction.Guard.Elite");
        let guard = reg.get("Character.Faction.Guard").unwrap();
        let faction = reg.get("Character.Faction").unwrap();
        let root = reg.get("Character").unwrap();
        let bandit = reg.register("Character.Faction.Bandit");

        assert!(reg.matches(elite, elite));
        assert!(reg.matches(elite, guard));
        assert!(reg.matches(elite, faction));
        assert!(reg.matches(elite, root));
        assert!(!reg.matches(elite, bandit));
        assert!(!reg.matches(guard, elite));
        assert_eq!(reg.parent(elite), Some(guard));
        assert_eq!(reg.name(elite), Some("Character.Faction.Guard.Elite"));

        let mut container = GameplayTagContainer::new();
        assert!(container.add(elite));
        assert!(!container.add(elite));
        assert!(container.has_exact(elite));
        assert!(!container.has_exact(guard));
        assert!(container.has_matching(guard, &reg));
        assert!(!container.has_matching(bandit, &reg));

        // Registering > 1000 distinct custom tags works with zero 64/128-bit ceiling.
        for i in 0..1024 {
            let t = reg.register(&format!("Plugin.Custom.Tag_{i}"));
            assert!(t.is_valid());
            container.add(t);
        }
        assert!(container.len() > 1024);
    }
}
