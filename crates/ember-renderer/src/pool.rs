//! Generational slot storage backing mesh and texture handles.

/// Slot map with generation counters so stale handles never alias new resources.
#[derive(Debug)]
pub(crate) struct Pool<T> {
    slots: Vec<Slot<T>>,
    free: Vec<u32>,
}

#[derive(Debug)]
struct Slot<T> {
    generation: u32,
    value: Option<T>,
}

impl<T> Default for Pool<T> {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
        }
    }
}

impl<T> Pool<T> {
    /// Inserts a value and returns `(index, generation)`.
    pub(crate) fn insert(&mut self, value: T) -> (u32, u32) {
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.value = Some(value);
            (index, slot.generation)
        } else {
            let index = u32::try_from(self.slots.len()).expect("more than u32::MAX resources");
            self.slots.push(Slot {
                generation: 0,
                value: Some(value),
            });
            (index, 0)
        }
    }

    pub(crate) fn get(&self, index: u32, generation: u32) -> Option<&T> {
        self.slots
            .get(index as usize)
            .filter(|s| s.generation == generation)
            .and_then(|s| s.value.as_ref())
    }

    /// The generation of an occupied slot (to rebuild a handle from an index).
    pub(crate) fn generation(&self, index: u32) -> Option<u32> {
        self.slots
            .get(index as usize)
            .filter(|s| s.value.is_some())
            .map(|s| s.generation)
    }

    /// Looks up a slot ignoring the generation. Only for indices taken from handles that were
    /// validated earlier in the same frame.
    pub(crate) fn get_index(&self, index: u32) -> Option<&T> {
        self.slots
            .get(index as usize)
            .and_then(|s| s.value.as_ref())
    }

    /// Mutable [`Self::get_index`].
    pub(crate) fn get_index_mut(&mut self, index: u32) -> Option<&mut T> {
        self.slots
            .get_mut(index as usize)
            .and_then(|s| s.value.as_mut())
    }

    /// Removes and returns the value; the slot's generation is bumped so old handles go stale.
    pub(crate) fn remove(&mut self, index: u32, generation: u32) -> Option<T> {
        let slot = self.slots.get_mut(index as usize)?;
        if slot.generation != generation || slot.value.is_none() {
            return None;
        }
        let value = slot.value.take();
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(index);
        value
    }

    pub(crate) fn len(&self) -> usize {
        self.slots.len() - self.free.len()
    }

    /// Whether no value is stored.
    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The stored values in slot order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        self.slots.iter().filter_map(|s| s.value.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generations_invalidate_stale_handles() {
        let mut pool = Pool::default();
        let (a, ga) = pool.insert("a");
        let (b, gb) = pool.insert("b");
        assert_eq!(pool.len(), 2);
        assert_eq!(pool.get(a, ga), Some(&"a"));
        assert_eq!(pool.remove(a, ga), Some("a"));
        assert_eq!(pool.remove(a, ga), None, "double remove");
        assert_eq!(pool.get(a, ga), None);
        let (c, gc) = pool.insert("c");
        assert_eq!(c, a, "slot reused");
        assert_ne!(gc, ga);
        assert_eq!(
            pool.get(a, ga),
            None,
            "stale handle must not see the new value"
        );
        assert_eq!(pool.get(c, gc), Some(&"c"));
        assert_eq!(pool.get(b, gb), Some(&"b"));
        assert_eq!(pool.get(99, 0), None);
        assert_eq!(pool.len(), 2);
        assert!(!pool.is_empty());
        assert_eq!(pool.iter().copied().collect::<Vec<_>>(), vec!["c", "b"]);
        pool.remove(b, gb);
        pool.remove(c, gc);
        assert!(pool.is_empty() && pool.iter().next().is_none());
    }
}
