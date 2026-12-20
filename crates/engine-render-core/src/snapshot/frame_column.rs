//! Sparse generation-checked lookup into dense per-frame values. Clearing a
//! column forgets the live prefix, leaving index pages for the next frame.
use engine_core::EntityId;
const PAGE: usize = 256;

#[derive(Default)]
pub struct FrameColumn<T> {
    pages: Vec<Option<Box<[u32; PAGE]>>>,
    ids: Vec<EntityId>,
    values: Vec<T>,
}

pub type SkinSlices = FrameColumn<(u32, u32)>;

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
        let index = id.index as usize;
        let page = index / PAGE;
        if self.pages.len() <= page {
            self.pages.resize_with(page + 1, || None);
        }
        let entries = self.pages[page].get_or_insert_with(|| Box::new([0; PAGE]));
        let row = &mut entries[index % PAGE];
        if let Some(old) = self.ids.get_mut(*row as usize)
            && old.index == id.index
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
        let index = id.index as usize;
        let row = self.pages.get(index / PAGE)?.as_ref()?[index % PAGE] as usize;
        (self.ids.get(row) == Some(id)).then_some(row)
    }
    #[inline]
    pub fn get(&self, id: &EntityId) -> Option<&T> {
        self.values.get(self.row(id)?)
    }
    pub fn remove(&mut self, id: &EntityId) -> Option<T> {
        let row = self.row(id)?;
        self.ids.swap_remove(row);
        if let Some(moved) = self.ids.get(row) {
            let index = moved.index as usize;
            self.pages[index / PAGE].as_mut().unwrap()[index % PAGE] = row as u32;
        }
        Some(self.values.swap_remove(row))
    }
}

#[cfg(test)]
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
    table.insert(a, (0, 21));
    table.insert(b, (21, 21));
    table.insert(c, (42, 21));
    assert_eq!(table.keys().copied().collect::<Vec<_>>(), [c, b]);
    assert_eq!(table.get(&a), None);
    assert_eq!(table.get(&c), Some(&(42, 21)));
    assert!(table.remove(&a).is_none());
    assert_eq!(table.remove(&c), Some((42, 21)));
    assert_eq!(table.get(&b), Some(&(21, 21)));
    assert_eq!(table.len(), 1);
    table.clear();
    table.insert(b, (0, 6));
    assert_eq!(table.get(&c), None);
    assert_eq!(table.get(&b), Some(&(0, 6)));
}
