//! Frame-local skin bindings. The sparse page selects a dense row. The full
//! handle at that row rejects stale generations and entries from prior frames.
use engine_core::EntityId;
use std::collections::HashMap;

pub trait SkinLookup {
    fn get(&self, id: &EntityId) -> Option<&(u32, u32)>;
    fn keys(&self) -> impl ExactSizeIterator<Item = &EntityId>;
}
impl SkinLookup for HashMap<EntityId, (u32, u32)> {
    fn get(&self, id: &EntityId) -> Option<&(u32, u32)> {
        HashMap::get(self, id)
    }
    fn keys(&self) -> impl ExactSizeIterator<Item = &EntityId> {
        HashMap::keys(self)
    }
}

const PAGE: usize = 256;
#[derive(Default, Clone, Copy)]
struct Binding {
    dense: u32,
    slice: (u32, u32),
}

#[derive(Default)]
pub struct SkinSlices {
    pages: Vec<Option<Box<[Binding; PAGE]>>>,
    ids: Vec<EntityId>,
}
impl SkinSlices {
    pub fn clear(&mut self) {
        self.ids.clear();
    }
    pub fn insert(&mut self, id: EntityId, slice: (u32, u32)) {
        let index = id.index as usize;
        let page = index / PAGE;
        if self.pages.len() <= page {
            self.pages.resize_with(page + 1, || None);
        }
        let entries = self.pages[page].get_or_insert_with(|| Box::new([Binding::default(); PAGE]));
        let binding = &mut entries[index % PAGE];
        if let Some(old) = self.ids.get_mut(binding.dense as usize)
            && old.index == id.index
        {
            *old = id;
        } else {
            binding.dense = self.ids.len() as u32;
            self.ids.push(id);
        }
        binding.slice = slice;
    }
}
impl SkinLookup for SkinSlices {
    #[inline]
    fn get(&self, id: &EntityId) -> Option<&(u32, u32)> {
        let index = id.index as usize;
        let b = &self.pages.get(index / PAGE)?.as_ref()?[index % PAGE];
        (self.ids.get(b.dense as usize) == Some(id)).then_some(&b.slice)
    }
    fn keys(&self) -> impl ExactSizeIterator<Item = &EntityId> {
        self.ids.iter()
    }
}
#[test]
fn skin_index_rejects_old_frames_and_generations() {
    let mut table = SkinSlices::default();
    let a = EntityId::new(23, 1);
    let b = EntityId::new(1_000_000, 9);
    let c = EntityId::new(23, 2);
    table.insert(a, (0, 21));
    table.insert(b, (21, 21));
    table.insert(c, (42, 21));
    assert_eq!(table.keys().copied().collect::<Vec<_>>(), [c, b]);
    assert_eq!(table.get(&a), None);
    assert_eq!(table.get(&c), Some(&(42, 21)));
    table.clear();
    table.insert(b, (0, 6));
    assert_eq!(table.get(&c), None);
    assert_eq!(table.get(&b), Some(&(0, 6)));
}
