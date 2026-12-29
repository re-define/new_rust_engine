use std::cell::UnsafeCell;
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

const DIRTY_BIT: u8 = 0x80;
const SLOT_MASK: u8 = 0x03;

struct Inner<T> {
    slots: [UnsafeCell<T>; 3],
    /// Bits 0..2: index of latest published slot (`0..=2`)
    /// Bit 7: dirty flag (1 when writer published new data since last read)
    state: AtomicU8,
}

unsafe impl<T: Send> Send for Inner<T> {}
unsafe impl<T: Send> Sync for Inner<T> {}

/// Wait-free single-producer / single-consumer triple buffer used for zero-blocking
/// `TelemetrySnapshot` (GT -> gpui UI) and similar latest-value channels.
pub struct TripleBuffer;

impl TripleBuffer {
    pub fn split<T: Clone + Send>(initial: T) -> (TripleWriter<T>, TripleReader<T>) {
        let inner = Arc::new(Inner {
            slots: [
                UnsafeCell::new(initial.clone()),
                UnsafeCell::new(initial.clone()),
                UnsafeCell::new(initial),
            ],
            state: AtomicU8::new(1), // slot 1 is middle, slot 0 writer, slot 2 reader
        });
        (
            TripleWriter {
                inner: Arc::clone(&inner),
                write_idx: 0,
            },
            TripleReader {
                inner,
                read_idx: 2,
                slot: std::marker::PhantomData,
            },
        )
    }
}

pub struct TripleWriter<T> {
    inner: Arc<Inner<T>>,
    write_idx: u8,
}

impl<T> TripleWriter<T> {
    #[inline]
    pub fn write_slot_mut(&mut self) -> &mut T {
        // SAFETY: `write_idx` is exclusively owned by this writer until `publish`.
        unsafe { &mut *self.inner.slots[self.write_idx as usize].get() }
    }

    pub fn publish(&mut self) {
        let prev = self
            .inner
            .state
            .swap(self.write_idx | DIRTY_BIT, Ordering::AcqRel);
        self.write_idx = prev & SLOT_MASK;
    }
}

pub struct TripleReader<T> {
    inner: Arc<Inner<T>>,
    read_idx: u8,
    // Unlike the cross-thread exchange, current() borrows the reader's T
    // through &self. Only allow the reader to be Sync for a Sync payload.
    slot: std::marker::PhantomData<T>,
}

impl<T> TripleReader<T> {
    /// Atomically swap in the latest published slot if newer data arrived, then borrow it.
    pub fn latest(&mut self) -> &T {
        let s = self.inner.state.load(Ordering::Acquire);
        if (s & DIRTY_BIT) != 0 {
            let prev = self.inner.state.swap(self.read_idx, Ordering::AcqRel);
            self.read_idx = prev & SLOT_MASK;
        }
        self.current()
    }

    /// Reuse the reader-owned snapshot until the next explicit latest() call.
    pub fn current(&self) -> &T {
        // SAFETY: `read_idx` is exclusively owned by this reader until the next swap.
        unsafe { &*self.inner.slots[self.read_idx as usize].get() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triple_buffer_handoff() {
        let (mut w, mut r) = TripleBuffer::split(0u64);
        assert_eq!(*r.latest(), 0);
        *w.write_slot_mut() = 10;
        w.publish();
        *w.write_slot_mut() = 20;
        w.publish();
        assert_eq!(*r.current(), 0);
        assert_eq!(*r.latest(), 20);
        for i in 21..=80 {
            *w.write_slot_mut() = i;
            w.publish();
            assert_eq!(*r.current(), 20);
        }
        assert_eq!(*r.latest(), 80);
        assert_eq!(*r.current(), 80);
    }
}
