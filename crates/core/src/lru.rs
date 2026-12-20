//! Caché LRU acotada por el coste en bytes que declara el llamador.

use std::collections::HashMap;
use std::hash::Hash;

#[derive(Debug)]
struct Node<K, V> {
    key: K,
    value: V,
    bytes: usize,
    older: Option<usize>,
    newer: Option<usize>,
}

/// El mapa y los dos enlaces de cada nodo apuntan a índices del mismo vector.
/// Cada desalojo cuesta O(1) en promedio y se carga a una inserción previa.
#[derive(Debug)]
pub struct ByteLru<K, V> {
    indices: HashMap<K, usize>,
    nodes: Vec<Node<K, V>>,
    oldest: Option<usize>,
    newest: Option<usize>,
    cap_bytes: usize,
    used_bytes: usize,
}

impl<K: Eq + Hash + Clone, V> ByteLru<K, V> {
    pub fn new(cap_bytes: usize) -> Self {
        Self {
            indices: HashMap::new(),
            nodes: Vec::new(),
            oldest: None,
            newest: None,
            cap_bytes,
            used_bytes: 0,
        }
    }

    pub fn get(&mut self, key: &K) -> Option<&V> {
        let &index = self.indices.get(key)?;
        if self.newest != Some(index) {
            self.unlink(index);
            self.push_newest(index);
        }
        Some(&self.nodes[index].value)
    }

    /// Si el elemento no cabe ni solo, conserva intacta la caché, incluida la clave anterior.
    pub fn insert(&mut self, key: K, value: V, bytes: usize) -> bool {
        if bytes > self.cap_bytes {
            return false;
        }
        self.remove(&key);
        // Restar antes de sumar evita desbordar incluso con un tope de usize::MAX.
        while self.used_bytes > self.cap_bytes - bytes {
            let oldest = self.oldest.expect("hay bytes ocupados");
            self.remove_at(oldest);
        }

        let index = self.nodes.len();
        self.indices.insert(key.clone(), index);
        self.nodes.push(Node {
            key,
            value,
            bytes,
            older: None,
            newer: None,
        });
        self.push_newest(index);
        self.used_bytes += bytes;
        true
    }

    pub fn remove(&mut self, key: &K) -> Option<V> {
        let &index = self.indices.get(key)?;
        Some(self.remove_at(index))
    }

    pub fn clear(&mut self) {
        *self = Self::new(self.cap_bytes);
    }

    /// Conserva el orden de uso de las claves que quedan.
    pub fn retain(&mut self, keep: impl Fn(&K) -> bool) {
        for index in (0..self.nodes.len()).rev() {
            if !keep(&self.nodes[index].key) {
                self.remove_at(index);
            }
        }
    }

    /// Sin tocar el orden de uso.
    pub fn contains(&self, key: &K) -> bool {
        self.indices.contains_key(key)
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn used_bytes(&self) -> usize {
        self.used_bytes
    }

    // None a la izquierda o a la derecha representa el extremo de la lista.
    fn link(&mut self, older: Option<usize>, newer: Option<usize>) {
        match older {
            Some(i) => self.nodes[i].newer = newer,
            None => self.oldest = newer,
        }
        match newer {
            Some(i) => self.nodes[i].older = older,
            None => self.newest = older,
        }
    }

    fn unlink(&mut self, index: usize) {
        let node = &self.nodes[index];
        self.link(node.older, node.newer);
    }

    fn push_newest(&mut self, index: usize) {
        self.link(self.newest, Some(index));
        self.link(Some(index), None);
    }

    fn remove_at(&mut self, index: usize) -> V {
        self.unlink(index);
        let removed = self.nodes.swap_remove(index);
        self.indices.remove(&removed.key);
        self.used_bytes -= removed.bytes;

        // Si el último nodo ocupó el hueco, corregir su índice en el mapa y en sus vecinos.
        if let Some(moved) = self.nodes.get(index) {
            let (older, newer) = (moved.older, moved.newer);
            *self.indices.get_mut(&moved.key).expect("nodo indexado") = index;
            self.link(older, Some(index));
            self.link(Some(index), newer);
        }
        removed.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_respects_byte_cap() {
        let mut cache = ByteLru::new(12);
        for key in 0..1000 {
            assert!(cache.insert(key, key, 3));
            assert!(cache.used_bytes() <= 12);
        }
        assert_eq!((cache.len(), cache.used_bytes()), (4, 12));
        assert!(cache.insert(1000, 1000, 10));
        assert_eq!((cache.len(), cache.used_bytes()), (1, 10));
        assert_eq!(cache.get(&1000), Some(&1000));
    }

    #[test]
    fn lru_evicts_least_recent() {
        let mut cache = ByteLru::new(6);
        cache.insert('a', 1, 2);
        cache.insert('b', 2, 2);
        cache.insert('c', 3, 2);
        cache.insert('d', 4, 3);
        assert_eq!(cache.get(&'a'), None);
        assert_eq!(cache.get(&'b'), None);
        assert_eq!(cache.get(&'c'), Some(&3));
        assert_eq!(cache.get(&'d'), Some(&4));
        assert_eq!(cache.used_bytes(), 5);
    }

    #[test]
    fn lru_get_refreshes() {
        let mut cache = ByteLru::new(2);
        cache.insert(1, "a", 1);
        cache.insert(2, "b", 1);
        assert_eq!(cache.get(&1), Some(&"a"));
        assert_eq!(cache.get(&1), Some(&"a"));
        cache.insert(3, "c", 1);
        assert_eq!(cache.get(&2), None);
        assert_eq!(cache.get(&1), Some(&"a"));
    }

    #[test]
    fn oversized_item_rejected() {
        let mut cache = ByteLru::new(4);
        cache.insert(1, "a", 4);
        assert!(!cache.insert(2, "b", 5));
        assert!(!cache.insert(1, "c", 5));
        assert_eq!(cache.get(&1), Some(&"a"));
        assert_eq!(cache.get(&2), None);
        assert_eq!(cache.used_bytes(), 4);
    }

    #[test]
    fn reinsert_updates_bytes() {
        let mut cache = ByteLru::new(6);
        cache.insert(1, 'a', 2);
        cache.insert(2, 'b', 2);
        cache.insert(1, 'c', 4);
        assert_eq!((cache.len(), cache.used_bytes()), (2, 6));
        cache.insert(3, 'd', 1);
        assert_eq!(cache.get(&2), None);
        assert_eq!(cache.get(&1), Some(&'c'));
        cache.insert(1, 'e', 1);
        assert_eq!((cache.len(), cache.used_bytes()), (2, 2));
    }

    #[test]
    fn remove_and_clear_keep_cache_reusable() {
        let mut cache = ByteLru::new(4);
        for key in 1..=4 {
            cache.insert(key, key, 1);
        }
        cache.get(&2);
        assert_eq!(cache.remove(&3), Some(3));
        assert_eq!(cache.remove(&3), None);
        assert_eq!(cache.remove(&2), Some(2));
        cache.insert(5, 5, 3);
        assert_eq!(cache.get(&1), None);
        assert_eq!(cache.get(&4), Some(&4));
        cache.clear();
        assert_eq!((cache.len(), cache.used_bytes()), (0, 0));
        assert_eq!(cache.get(&4), None);
        assert!(cache.insert(6, 6, 4));
        assert_eq!(cache.remove(&6), Some(6));
        assert_eq!(cache.used_bytes(), 0);
    }

    #[test]
    fn retain_preserves_recency_and_cost() {
        let mut cache = ByteLru::new(8);
        for key in 1..=4 {
            cache.insert(key, (), 2);
        }
        cache.get(&2);
        cache.retain(|key| key % 2 == 0);
        assert_eq!((cache.len(), cache.used_bytes()), (2, 4));
        cache.insert(5, (), 6);
        assert!(!cache.contains(&4));
        assert!(cache.contains(&2));
        assert_eq!(cache.used_bytes(), 8);
    }

    #[test]
    fn byte_accounting_does_not_overflow() {
        let mut cache = ByteLru::new(usize::MAX);
        cache.insert(1, (), usize::MAX);
        cache.insert(2, (), 1);
        assert_eq!(cache.get(&1), None);
        assert_eq!(cache.used_bytes(), 1);
        let mut empty = ByteLru::new(0);
        assert!(!empty.insert(1, (), 1));
        assert!(empty.insert(1, (), 0));
        assert_eq!(empty.get(&1), Some(&()));
    }
}
