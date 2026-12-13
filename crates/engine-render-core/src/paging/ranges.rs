//! Bounded slices of GPU tables. Allocation happens on asset changes only.
use std::collections::BTreeMap;

pub(crate) struct TableRanges {
    free: BTreeMap<u32, u32>,
    used: u32,
}
impl TableRanges {
    pub fn new(capacity: u32) -> Self {
        Self {
            free: BTreeMap::from([(0, capacity)]),
            used: 0,
        }
    }
    pub fn used(&self) -> u32 {
        self.used
    }
    pub fn reserve(&mut self, count: u32) -> Option<u32> {
        if count == 0 {
            return None;
        }
        let (&start, &len) = self.free.iter().find(|(_, len)| **len >= count)?;
        self.free.remove(&start);
        if count < len {
            self.free.insert(start + count, len - count);
        }
        self.used += count;
        Some(start)
    }
    pub fn release(&mut self, mut start: u32, mut count: u32) {
        self.used -= count;
        if let Some(right) = self.free.remove(&(start + count)) {
            count += right;
        }
        if let Some((&left, &len)) = self.free.range(..start).next_back()
            && left + len == start
        {
            self.free.remove(&left);
            start = left;
            count += len;
        }
        debug_assert!(self.free.range(start..start + count).next().is_none());
        self.free.insert(start, count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn holes_reuse_as_slices_and_coalesce_with_both_neighbors() {
        let mut table = TableRanges::new(32);
        assert_eq!(table.reserve(0), None);
        assert_eq!(table.reserve(9), Some(0));
        assert_eq!(table.reserve(7), Some(9));
        assert_eq!(table.reserve(16), Some(16));
        table.release(9, 7);
        assert_eq!(table.reserve(8), None);
        assert_eq!(table.reserve(6), Some(9));
        table.release(16, 16);
        table.release(0, 9);
        table.release(9, 6);
        assert_eq!(table.used(), 0);
        assert_eq!(table.reserve(32), Some(0));
    }
}
