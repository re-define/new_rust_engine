//! Dirty membership by slot. Retire clears the bit before releasing an entity
//! index. A second level skips groups of 4096 clean slots without hashing or sorting.
use engine_core::EntityId;

#[derive(Default)]
pub(in crate::world) struct DirtyRows {
    rows: Vec<u64>,
    groups: Vec<u64>,
}

fn bits(mut mask: u64) -> impl Iterator<Item = usize> {
    std::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let bit = mask.trailing_zeros();
        mask &= mask - 1;
        Some(bit as usize)
    })
}

impl DirtyRows {
    pub(in crate::world) fn insert(&mut self, id: EntityId) {
        let i = id.index as usize;
        let word = i / 64;
        if word >= self.rows.len() {
            self.rows.resize(word + 1, 0);
            self.groups.resize(word / 64 + 1, 0);
        }
        self.rows[word] |= 1 << (i % 64);
        self.groups[word / 64] |= 1 << (word % 64);
    }

    pub(in crate::world) fn remove(&mut self, id: EntityId) {
        let i = id.index as usize;
        let word = i / 64;
        if let Some(rows) = self.rows.get_mut(word) {
            *rows &= !(1 << (i % 64));
            if *rows == 0 {
                self.groups[word / 64] &= !(1 << (word % 64));
            }
        }
    }

    pub(super) fn indices(&self) -> impl Iterator<Item = usize> {
        self.groups.iter().enumerate().flat_map(move |(g, &mask)| {
            bits(mask).flat_map(move |w| {
                let word = g * 64 + w;
                bits(self.rows[word]).map(move |r| word * 64 + r)
            })
        })
    }

    pub(super) fn clear(&mut self) {
        for (g, mask) in self.groups.iter_mut().enumerate() {
            for w in bits(std::mem::take(mask)) {
                self.rows[g * 64 + w] = 0;
            }
        }
    }
}
