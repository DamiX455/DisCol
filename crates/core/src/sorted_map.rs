//! Mapa de snowflakes en un vector ordenado. Un `HashMap` reserva de más
//! entre un 15 y un 130 %; con miles de canales, roles y lecturas son
//! cientos de KB. Aquí solo ocupa sus entradas; buscar sigue siendo
//! logarítmico e insertar en medio, raro tras el READY.

use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct SortedMap<V>(Vec<(u64, V)>);

impl<V> Default for SortedMap<V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<V> SortedMap<V> {
    fn find(&self, id: u64) -> Result<usize, usize> {
        // READY y los eventos llegan casi siempre en orden.
        match self.0.last() {
            Some((last, _)) if *last < id => Err(self.0.len()),
            None => Err(0),
            _ => self.0.binary_search_by_key(&id, |e| e.0),
        }
    }

    pub fn get(&self, id: &u64) -> Option<&V> {
        self.find(*id).ok().map(|i| &self.0[i].1)
    }

    pub fn get_mut(&mut self, id: &u64) -> Option<&mut V> {
        self.find(*id).ok().map(|i| &mut self.0[i].1)
    }

    pub fn contains_key(&self, id: &u64) -> bool {
        self.find(*id).is_ok()
    }

    pub fn insert(&mut self, id: u64, value: V) {
        match self.find(id) {
            Ok(i) => self.0[i].1 = value,
            Err(i) => self.insert_at(i, id, value),
        }
    }

    /// Crece de poco en poco: un vector normal se duplica.
    fn insert_at(&mut self, i: usize, id: u64, value: V) {
        if self.0.len() == self.0.capacity() {
            self.0.reserve_exact(4 + self.0.len() / 16);
        }
        self.0.insert(i, (id, value));
    }

    pub fn get_or_insert_with(&mut self, id: u64, make: impl FnOnce() -> V) -> &mut V {
        let i = match self.find(id) {
            Ok(i) => i,
            Err(i) => {
                self.insert_at(i, id, make());
                i
            }
        };
        &mut self.0[i].1
    }

    pub fn remove(&mut self, id: &u64) -> Option<V> {
        self.find(*id).ok().map(|i| self.0.remove(i).1)
    }

    pub fn clear(&mut self) {
        self.0 = Vec::new();
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn keys(&self) -> impl Iterator<Item = &u64> {
        self.0.iter().map(|e| &e.0)
    }

    /// En orden de id.
    pub fn iter(&self) -> impl Iterator<Item = (&u64, &V)> {
        self.0.iter().map(|(id, v)| (id, v))
    }
}

/// Con un id repetido vale la última entrada, como en un `HashMap`.
impl<V> FromIterator<(u64, V)> for SortedMap<V> {
    fn from_iter<I: IntoIterator<Item = (u64, V)>>(entries: I) -> Self {
        let mut list: Vec<(u64, V)> = entries.into_iter().collect();
        if !list.is_sorted_by(|a, b| a.0 < b.0) {
            list = list
                .into_iter()
                .collect::<HashMap<_, _>>()
                .into_iter()
                .collect();
            list.sort_unstable_by_key(|e| e.0);
        }
        list.shrink_to_fit();
        Self(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn behaves_like_a_map_in_any_order() {
        let mut m = SortedMap::default();
        for id in [5, 1, 9, 3, 5] {
            m.insert(id, id * 10);
        }
        assert_eq!(m.len(), 4);
        assert_eq!(m.iter().map(|e| *e.0).collect::<Vec<_>>(), [1, 3, 5, 9]);
        assert_eq!((m.get(&9), m.get(&4)), (Some(&90), None));
        *m.get_or_insert_with(4, || 0) += 1;
        *m.get_or_insert_with(4, || 7) += 1;
        assert_eq!(m.get(&4), Some(&2));
        assert_eq!((m.remove(&1), m.remove(&1)), (Some(10), None));
        assert!(!m.contains_key(&1));
    }

    #[test]
    fn collecting_keeps_the_last_duplicate() {
        let m: SortedMap<_> = [(2, 'a'), (1, 'b'), (2, 'c')].into_iter().collect();
        assert_eq!(m.iter().collect::<Vec<_>>(), [(&1, &'b'), (&2, &'c')]);
    }

    #[test]
    fn grows_without_doubling() {
        let mut m = SortedMap::default();
        for id in 0..1000u64 {
            m.insert(id, id);
        }
        assert!(m.0.capacity() < 1100, "{}", m.0.capacity());
    }
}
