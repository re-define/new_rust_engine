//! Sparse generation-checked lookup into dense per-frame values. Clearing a
//! column forgets the live prefix, leaving index pages for the next frame.
//!
//! Entities with `generation & FAST_GEO_GEN_BIT != 0` use a dedicated dense
//! page directory so zero-entity `FastGeo` surrogate IDs never collide with
//! ECS entity indices or bloat the primary directory.
use engine_core::EntityId;
const PAGE: usize = 256;
pub const FAST_GEO_GEN_BIT: u32 = EntityId::SYNTHETIC_BIT;

type Directory = Vec<Option<Box<[u32; PAGE]>>>;

#[derive(Default)]
pub struct FrameColumn<T> {
    directories: [Directory; 2],
    ids: Vec<EntityId>,
    values: Vec<T>,
}

pub type SkinSlices = FrameColumn<(u32, u32)>;

#[inline]
fn namespace(id: EntityId) -> usize {
    usize::from((id.generation & FAST_GEO_GEN_BIT) != 0)
}

impl<T> FrameColumn<T> {
    pub fn clear(&mut self) {
        self.ids.clear();
        self.values.clear();
    }
    pub fn len(&self) -> usize {
        self.ids.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &EntityId> {
        self.ids.iter()
    }

    pub fn insert(&mut self, id: EntityId, value: T) {
        if id.index == u32::MAX {
            return;
        }
        let space = namespace(id);
        let dir = &mut self.directories[space];
        let index = id.index as usize;
        let page = index / PAGE;
        if dir.len() <= page {
            dir.resize_with(page + 1, || None);
        }
        let entries = dir[page].get_or_insert_with(|| Box::new([0; PAGE]));
        let row = &mut entries[index % PAGE];
        if let Some(old) = self.ids.get_mut(*row as usize)
            && old.index == id.index
            && namespace(*old) == space
        {
            *old = id;
            self.values[*row as usize] = value;
        } else {
            *row = self.ids.len() as u32;
            self.ids.push(id);
            self.values.push(value);
        }
    }
    #[inline]
    fn row(&self, id: &EntityId) -> Option<usize> {
        let dir = &self.directories[namespace(*id)];
        let index = id.index as usize;
        let row = dir.get(index / PAGE)?.as_ref()?[index % PAGE] as usize;
        (self.ids.get(row) == Some(id)).then_some(row)
    }
    #[inline]
    pub fn get(&self, id: &EntityId) -> Option<&T> {
        self.values.get(self.row(id)?)
    }
    pub fn remove(&mut self, id: &EntityId) -> Option<T> {
        let row = self.row(id)?;
        self.ids.swap_remove(row);
        if let Some(&moved) = self.ids.get(row) {
            let dir = &mut self.directories[namespace(moved)];
            let index = moved.index as usize;
            dir[index / PAGE].as_mut().unwrap()[index % PAGE] = row as u32;
        }
        Some(self.values.swap_remove(row))
    }
}

impl<T: Default, const N: usize> From<[(EntityId, T); N]> for FrameColumn<T> {
    fn from(values: [(EntityId, T); N]) -> Self {
        let mut column = Self::default();
        for (id, value) in values {
            column.insert(id, value);
        }
        column
    }
}

#[test]
fn skin_index_rejects_old_frames_and_generations() {
    let mut table = SkinSlices::default();
    let a = EntityId::new(23, 1);
    let b = EntityId::new(1_000_000, 9);
    let c = EntityId::new(23, 2);
    let fg = EntityId::new(23, FAST_GEO_GEN_BIT | 1);
    table.insert(a, (0, 21));
    table.insert(b, (21, 21));
    table.insert(c, (42, 21));
    table.insert(fg, (63, 21));
    assert_eq!(table.keys().copied().collect::<Vec<_>>(), [c, b, fg]);
    assert_eq!(table.get(&a), None);
    assert_eq!(table.get(&c), Some(&(42, 21)));
    assert_eq!(table.get(&fg), Some(&(63, 21)));
    assert!(table.remove(&a).is_none());
    assert_eq!(table.remove(&c), Some((42, 21)));
    assert_eq!(table.get(&b), Some(&(21, 21)));
    assert_eq!(table.get(&fg), Some(&(63, 21)));
    assert_eq!(table.len(), 2);
    table.clear();
    table.insert(b, (0, 6));
    assert_eq!(table.get(&c), None);
    assert_eq!(table.get(&fg), None);
    assert_eq!(table.get(&b), Some(&(0, 6)));
}
