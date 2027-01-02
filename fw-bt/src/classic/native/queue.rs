pub(super) struct Queue<T, const N: usize> {
    slots: [Option<T>; N],
    head: usize,
    len: usize,
}

impl<T, const N: usize> Queue<T, N> {
    pub(super) const fn new() -> Self {
        Self { slots: [const { None }; N], head: 0, len: 0 }
    }

    pub(super) const fn free(&self) -> usize {
        N - self.len
    }

    fn tail(&self) -> Option<usize> {
        (self.len < N).then(|| (self.head + self.len) % N)
    }

    pub(super) fn push(&mut self, value: T) -> bool {
        let Some(index) = self.tail() else { return false };
        self.push_at_tail(index, value);
        true
    }

    fn push_at_tail(&mut self, index: usize, value: T) {
        self.slots[index] = Some(value);
        self.len += 1;
    }

    pub(super) fn front(&self) -> Option<&T> {
        self.slots[self.head].as_ref()
    }

    pub(super) fn iter_slots_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.slots.iter_mut().flatten()
    }

    pub(super) fn pop(&mut self) -> Option<T> {
        let value = self.slots[self.head].take()?;
        self.head = (self.head + 1) % N;
        self.len -= 1;
        Some(value)
    }

    pub(super) fn clear(&mut self) {
        for slot in &mut self.slots {
            *slot = None;
        }
        self.head = 0;
        self.len = 0;
    }
}

/// A FIFO with packet bytes kept in their destination slots. Only the
/// packet metadata and length move when a packet is released.
pub(super) struct PacketQueue<M, const N: usize, const SIZE: usize> {
    bytes: [[u8; SIZE]; N],
    entries: Queue<(M, usize), N>,
}

impl<M: Copy, const N: usize, const SIZE: usize> PacketQueue<M, N, SIZE> {
    pub(super) const fn new() -> Self {
        Self { bytes: [[0; SIZE]; N], entries: Queue::new() }
    }

    pub(super) const fn has_room(&self) -> bool {
        self.entries.free() != 0
    }

    pub(super) fn push(&mut self, metadata: M, bytes: &[u8]) -> bool {
        let Some(index) = self.entries.tail() else { return false };
        let Some(output) = self.bytes[index].get_mut(..bytes.len()) else { return false };
        output.copy_from_slice(bytes);
        self.entries.push_at_tail(index, (metadata, bytes.len()));
        true
    }

    pub(super) fn front(&self) -> Option<(M, &[u8])> {
        let &(metadata, len) = self.entries.front()?;
        Some((metadata, &self.bytes[self.entries.head][..len]))
    }

    pub(super) fn any(&self, mut predicate: impl FnMut(M, usize) -> bool) -> bool {
        self.entries.slots.iter().flatten().any(|&(metadata, len)| predicate(metadata, len))
    }

    pub(super) fn discard_front(&mut self) {
        self.entries.pop();
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::PacketQueue;

    #[test]
    fn reuses_slots_without_exposing_old_bytes() {
        let mut queue = PacketQueue::<u8, 2, 4>::new();
        assert!(!queue.push(0, b"large"));
        assert_eq!(queue.front(), None);
        assert!(queue.push(1, b"one"));
        assert!(queue.push(2, b"two"));
        assert!(!queue.push(3, b"next"));
        assert_eq!(queue.front(), Some((1, &b"one"[..])));

        queue.discard_front();
        assert!(queue.push(3, b"!"));
        assert_eq!(queue.front(), Some((2, &b"two"[..])));
        queue.discard_front();
        assert_eq!(queue.front(), Some((3, &b"!"[..])));

        queue.clear();
        assert_eq!(queue.front(), None);
        assert!(queue.push(4, b""));
        assert_eq!(queue.front(), Some((4, &b""[..])));
    }
}
