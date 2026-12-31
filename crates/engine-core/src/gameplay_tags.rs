//! Hierarchical gameplay tags complement the compact [`crate::EntityTags`] bitmask.
//! Each registry interns dot-separated names and matches ancestors in O(depth).

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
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

/// Newly interned prefixes share the leaf's allocation. Hash and compare only
/// the visible prefix so lookups by &str also work across sibling branches.
#[derive(Clone)]
struct TagName {
    full: Arc<str>,
    end: usize,
}

impl TagName {
    fn as_str(&self) -> &str {
        &self.full[..self.end]
    }
}

impl Borrow<str> for TagName {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl Hash for TagName {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl PartialEq for TagName {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for TagName {}

struct TagEntry {
    name: TagName,
    parent: Option<GameplayTag>,
}

/// Open interning registry for hierarchical dot-separated gameplay tags.
///
/// Registering `"Faction.Guard.Captain"` automatically registers `"Faction"` and
/// `"Faction.Guard"` as ancestors so queries against any prefix succeed without
/// string splitting at runtime.
#[derive(Default)]
pub struct GameplayTagRegistry {
    by_name: HashMap<TagName, GameplayTag>,
    entries: Vec<TagEntry>,
}

impl GameplayTagRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern `name` (dot-separated segments like `"Character.State.Stunned"`),
    /// returning its stable [`GameplayTag`] handle. Automatically registers parent prefixes.
    pub fn register(&mut self, name: &str) -> GameplayTag {
        let name = name.trim();
        let mut prefix = name;
        let mut missing = Vec::new();
        let mut parent = loop {
            if prefix.is_empty() {
                break None;
            }
            if let Some(&id) = self.by_name.get(prefix) {
                break Some(id);
            }
            missing.push(prefix.len());
            let Some((head, _)) = prefix.rsplit_once('.') else {
                break None;
            };
            prefix = head.trim_end();
        };
        if missing.is_empty() {
            return parent.unwrap_or(GameplayTag::INVALID);
        }
        // Reserve the sentinel and never publish a partial chain on ID exhaustion.
        if missing.len() > u32::MAX as usize - self.entries.len() {
            return GameplayTag::INVALID;
        }
        let full: Arc<str> = Arc::from(name);
        for end in missing.into_iter().rev() {
            let name = TagName {
                full: Arc::clone(&full),
                end,
            };
            let id = GameplayTag(self.entries.len() as u32);
            self.by_name.insert(name.clone(), id);
            self.entries.push(TagEntry { name, parent });
            parent = Some(id);
        }
        parent.expect("at least one new tag")
    }

    #[inline]
    pub fn get(&self, name: &str) -> Option<GameplayTag> {
        self.by_name.get(name.trim()).copied()
    }

    #[inline]
    pub fn name(&self, tag: GameplayTag) -> Option<&str> {
        self.entries.get(tag.0 as usize).map(|e| e.name.as_str())
    }

    #[inline]
    pub fn parent(&self, tag: GameplayTag) -> Option<GameplayTag> {
        self.entries.get(tag.0 as usize)?.parent
    }

    /// Returns true if `tag` equals `ancestor` or descends from `ancestor` in the hierarchy.
    #[inline]
    pub fn matches(&self, mut tag: GameplayTag, ancestor: GameplayTag) -> bool {
        if tag.0 as usize >= self.entries.len() {
            return false;
        }
        // Parents are always registered before their children.
        while tag > ancestor {
            let Some(parent) = self.entries[tag.0 as usize].parent else {
                return false;
            };
            tag = parent;
        }
        tag == ancestor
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
    #[serde(deserialize_with = "deserialize_tags")]
    tags: Vec<GameplayTag>,
}

fn deserialize_tags<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Vec<GameplayTag>, D::Error> {
    let mut tags: Vec<GameplayTag> = serde::Deserialize::deserialize(de)?;
    tags.sort_unstable();
    tags.dedup();
    if tags.last() == Some(&GameplayTag::INVALID) {
        return Err(serde::de::Error::custom("invalid gameplay tag sentinel"));
    }
    Ok(tags)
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
    fn deep_tags_reuse_prefixes_and_only_registered_handles_match() {
        let mut registry = GameplayTagRegistry::new();
        let stem = "界.".repeat(1024);
        let leaf = registry.register(&format!(" {stem}甲 "));
        let sibling = registry.register(&format!("{stem}乙"));
        let root = registry.get("界").unwrap();
        let parent = registry.get(stem.trim_end_matches('.')).unwrap();
        assert_eq!(registry.len(), 1026);
        assert_eq!(registry.name(root), Some("界"));
        assert_eq!(registry.name(parent), Some(stem.trim_end_matches('.')));
        assert_eq!(registry.parent(leaf), Some(parent));
        assert_eq!(registry.parent(sibling), Some(parent));
        assert!(registry.matches(sibling, root));
        assert!(!registry.matches(sibling, leaf));
        assert!(!registry.matches(root, sibling));
        let unknown = GameplayTag(registry.len() as u32);
        assert!(!registry.matches(unknown, unknown));
        assert!(!registry.matches(unknown, root));
        assert!(!registry.matches(leaf, GameplayTag::INVALID));
    }

    #[test]
    fn deserialized_tags_obey_the_same_set_invariants_as_insertions() {
        let mut tags: GameplayTagContainer = serde_json::from_str(r#"{"tags":[7,2,2,3]}"#).unwrap();
        assert!(tags.has_exact(GameplayTag(7)));
        assert!(!tags.add(GameplayTag(2)));
        assert!(tags.remove(GameplayTag(2)));
        assert!(!tags.has_exact(GameplayTag(2)));
        assert_eq!(serde_json::to_string(&tags).unwrap(), r#"{"tags":[3,7]}"#);
        assert!(
            serde_json::from_str::<GameplayTagContainer>(r#"{"tags":[4294967295,1]}"#).is_err()
        );
    }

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
