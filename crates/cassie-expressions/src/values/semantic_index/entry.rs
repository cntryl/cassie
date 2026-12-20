use super::Slot;

pub enum Entry<'a, K, V> {
    Occupied(OccupiedEntry<'a, K, V>),
    Vacant(VacantEntry<'a, K, V>),
}
impl<'a, K, V> Entry<'a, K, V> {
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        match self {
            Self::Occupied(entry) => entry.into_mut(),
            Self::Vacant(entry) => entry.insert(V::default()),
        }
    }
}
pub struct OccupiedEntry<'a, K, V> {
    pub(super) value: &'a mut (K, V),
}
impl<'a, K, V> OccupiedEntry<'a, K, V> {
    pub fn into_mut(self) -> &'a mut V {
        &mut self.value.1
    }
    pub fn get_mut(&mut self) -> &mut V {
        &mut self.value.1
    }
}
pub struct VacantEntry<'a, K, V> {
    pub(super) slots: &'a mut Vec<Slot<K, V>>,
    /// The fingerprint's chain head; `END` for a new fingerprint.
    pub(super) head: &'a mut usize,
    pub(super) key: K,
}
impl<'a, K, V> VacantEntry<'a, K, V> {
    pub fn key(&self) -> &K {
        &self.key
    }
    pub fn insert(self, value: V) -> &'a mut V {
        let position = self.slots.len();
        self.slots.push(Slot {
            record: (self.key, value),
            next: *self.head,
        });
        *self.head = position;
        &mut self.slots[position].record.1
    }
}
