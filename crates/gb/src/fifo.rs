use crate::state::{Layout, Reader, Snapshot, StateError};

/// A queue of at most eight, held in place. A state holds it under `VecDeque`'s layout.
#[derive(Clone, Copy, Default)]
pub struct Fifo<T> {
    items: [T; 8],
    head: u8,
    len: u8,
}

impl<T: Copy + Default> Fifo<T> {
    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn pop_front(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        let item = self.items[self.head as usize];
        self.head = (self.head + 1) & 7;
        self.len -= 1;
        Some(item)
    }

    /// Adds `item` at the back; a queue of eight is full.
    pub fn push_back(&mut self, item: T) {
        assert!(self.len < 8);
        self.items[(self.head + self.len) as usize & 7] = item;
        self.len += 1;
    }

    /// A queue of the eight.
    pub fn full(items: [T; 8]) -> Self {
        Self {
            items,
            head: 0,
            len: 8,
        }
    }

    /// Eight items front first: those queued, then whatever stands behind them.
    pub fn front_first(&self) -> [T; 8] {
        if self.head == 0 {
            return self.items;
        }
        std::array::from_fn(|index| self.items[(self.head as usize + index) & 7])
    }

    /// The item `index` places from the front, which must be there.
    pub fn at(&self, index: usize) -> T {
        self.items[(self.head as usize + index) & 7]
    }

    /// Drops `count` items from the front, which must be there.
    pub fn drop_front(&mut self, count: usize) {
        debug_assert!(count <= self.len());
        self.head = (self.head + count as u8) & 7;
        self.len -= count as u8;
    }

    #[cfg(test)]
    pub fn get_mut(&mut self, index: usize) -> &mut T {
        assert!(index < self.len());
        &mut self.items[(self.head as usize + index) & 7]
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        (0..self.len()).map(|index| &self.items[(self.head as usize + index) & 7])
    }
}

/// A list of at most `N`, held in place. A state holds it under `Vec`'s layout.
#[derive(Clone, Copy)]
pub struct Few<T, const N: usize> {
    items: [T; N],
    len: u8,
}

impl<T: Copy + Default, const N: usize> Default for Few<T, N> {
    fn default() -> Self {
        Self {
            items: [T::default(); N],
            len: 0,
        }
    }
}

impl<T: Copy + Default, const N: usize> Few<T, N> {
    /// Adds `item` at the end; a list of `N` is full.
    pub fn push(&mut self, item: T) {
        self.items[self.len as usize] = item;
        self.len += 1;
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    #[cfg(any(debug_assertions, test))]
    pub fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len as u8);
    }
}

impl<T, const N: usize> std::ops::Deref for Few<T, N> {
    type Target = [T];
    fn deref(&self) -> &[T] {
        &self.items[..self.len as usize]
    }
}

impl<T, const N: usize> std::ops::DerefMut for Few<T, N> {
    fn deref_mut(&mut self) -> &mut [T] {
        &mut self.items[..self.len as usize]
    }
}

impl<T: PartialEq, const N: usize> PartialEq for Few<T, N> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl<T: Copy + Default, const N: usize> FromIterator<T> for Few<T, N> {
    fn from_iter<I: IntoIterator<Item = T>>(items: I) -> Self {
        let mut few = Self::default();
        items.into_iter().for_each(|item| few.push(item));
        few
    }
}

impl<T: Snapshot + Copy + Default, const N: usize> Snapshot for Few<T, N> {
    fn layout(out: &mut String) {
        out.push_str("Vec<");
        T::layout(out);
        out.push('>');
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (self.len as u32).save_to(out);
        self.iter().for_each(|item| item.save_to(out));
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let Layout::List(item) = from else {
            return Err(StateError::Incompatible);
        };
        let len = r.read_len(self.len())?;
        if len > N {
            return Err(StateError::Corrupt);
        }
        // A field the state lacks keeps what the item in its place had.
        self.items[self.len as usize..len].fill(T::default());
        self.len = len as u8;
        self.iter_mut().try_for_each(|own| own.load_from(r, item))
    }
}

impl<T: Copy + Default + PartialEq> PartialEq for Fifo<T> {
    fn eq(&self, other: &Self) -> bool {
        self.iter().eq(other.iter())
    }
}

impl<T: Snapshot + Copy + Default> Snapshot for Fifo<T> {
    fn layout(out: &mut String) {
        out.push_str("VecDeque<");
        T::layout(out);
        out.push('>');
    }
    fn save_to(&self, out: &mut Vec<u8>) {
        (self.len as u32).save_to(out);
        self.iter().for_each(|item| item.save_to(out));
    }
    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let Layout::List(item) = from else {
            return Err(StateError::Incompatible);
        };
        let len = r.read_len(self.len())?;
        if len > 8 {
            return Err(StateError::Corrupt);
        }
        // A field the state lacks keeps what the item in its place had.
        let mut loaded = Self::default();
        for own in self
            .iter()
            .copied()
            .chain(std::iter::repeat(T::default()))
            .take(len)
        {
            let mut own = own;
            own.load_from(r, item)?;
            loaded.push_back(own);
        }
        *self = loaded;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn a_queue_wraps_and_is_saved_as_a_deque_is() {
        let (mut fifo, mut deque) = (Fifo::<u8>::default(), VecDeque::new());
        for round in 0..5u8 {
            for item in 0..8 {
                fifo.push_back(round * 8 + item);
                deque.push_back(round * 8 + item);
            }
            *fifo.get_mut(2) += 100;
            deque[2] += 100;
            for _ in 0..3 + round {
                assert_eq!(fifo.pop_front(), deque.pop_front());
            }
            let (mut saved, mut as_deque) = (Vec::new(), Vec::new());
            fifo.save_to(&mut saved);
            deque.save_to(&mut as_deque);
            assert_eq!(saved, as_deque);
            assert!(fifo.iter().eq(deque.iter()));
            fifo.clear();
            deque.clear();
        }
        assert_eq!(fifo.pop_front(), None);
    }

    #[test]
    fn a_list_is_saved_as_a_vec_is_and_one_over_its_room_is_refused() {
        let (mut few, mut vec) = (Few::<u8, 4>::default(), Vec::new());
        let mut spelled = (String::new(), String::new());
        Few::<u8, 4>::layout(&mut spelled.0);
        Vec::<u8>::layout(&mut spelled.1);
        assert_eq!(spelled.0, spelled.1);
        let layout = Layout::parse(&spelled.0).unwrap();
        for item in [3, 1, 4] {
            few.push(item);
            vec.push(item);
            let (mut saved, mut as_vec) = (Vec::new(), Vec::new());
            few.save_to(&mut saved);
            vec.save_to(&mut as_vec);
            assert_eq!(saved, as_vec);
            let mut loaded = Few::<u8, 4>::default();
            loaded.load_from(&mut Reader::new(&saved), &layout).unwrap();
            assert!(loaded == few && *loaded == *vec);
        }
        few.truncate(1);
        assert_eq!(*few, [3]);
        let mut long = Vec::new();
        vec![0u8; 5].save_to(&mut long);
        let refused = Few::<u8, 4>::default().load_from(&mut Reader::new(&long), &layout);
        assert_eq!(refused, Err(StateError::Corrupt));
    }

    fn layout() -> Layout {
        let mut spelled = String::new();
        Fifo::<u8>::layout(&mut spelled);
        let mut as_deque = String::new();
        VecDeque::<u8>::layout(&mut as_deque);
        assert_eq!(spelled, as_deque);
        Layout::parse(&spelled).unwrap()
    }

    #[test]
    fn a_saved_queue_loads_and_one_over_eight_is_refused() {
        let Layout::List(_) = layout() else {
            panic!("a list");
        };
        let mut saved = Vec::new();
        VecDeque::from([7u8, 8, 9]).save_to(&mut saved);
        let mut fifo = Fifo::<u8>::default();
        fifo.load_from(&mut Reader::new(&saved), &layout()).unwrap();
        assert!(fifo.iter().eq(&[7, 8, 9]));
        // A queue of another length is another core's.
        let mut other = Fifo::<u8>::default();
        other.push_back(1);
        let refused = other.load_from(&mut Reader::new(&saved), &layout());
        assert_eq!(refused, Err(StateError::Incompatible));

        let mut long = Vec::new();
        VecDeque::from([0u8; 9]).save_to(&mut long);
        let refused = Fifo::<u8>::default().load_from(&mut Reader::new(&long), &layout());
        assert_eq!(refused, Err(StateError::Corrupt));
    }
}
