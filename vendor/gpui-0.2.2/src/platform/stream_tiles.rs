//! Marslight streaming image policy, shared by Blade and DirectX.
//! Test independently with `rustc --edition 2024 --test stream_tiles.rs`.

type Extent = (i32, i32);
const MAX_IDLE: usize = 4;
const MAX_IDLE_BYTES: u64 = 128 * 1024 * 1024;

struct Slot<T> {
    size: Extent,
    bytes: u64,
    tile: T,
}

// Only RGBA frames are registered here. Live entries correspond to the
// current scene and the small number of frames awaiting GPU retirement.
// Each slot owns one existing texture reference while live or idle.
pub(crate) struct StreamTiles<K, T> {
    live: Vec<(K, Slot<T>)>,
    idle: Vec<Slot<T>>,
}

impl<K, T> Default for StreamTiles<K, T> {
    fn default() -> Self {
        Self {
            live: Vec::new(),
            idle: Vec::new(),
        }
    }
}

impl<K: Eq, T> StreamTiles<K, T> {
    pub(crate) fn get(&self, key: &K) -> Option<&T> {
        self.live
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, s)| &s.tile)
    }

    pub(crate) fn take(&mut self, size: Extent) -> Option<T> {
        let i = self.idle.iter().rposition(|slot| slot.size == size)?;
        Some(self.idle.swap_remove(i).tile)
    }

    pub(crate) fn insert(&mut self, key: K, size: Extent, backing: Extent, tile: T) {
        debug_assert!(self.get(&key).is_none());
        // A pin can retain the entire atlas, not just this subrectangle.
        // Counting shared textures more than once is conservative.
        let bytes = backing.0 as u64 * backing.1 as u64 * 4;
        self.live.push((key, Slot { size, bytes, tile }));
    }

    // Called at the same deferred retirement point as ordinary images.
    // Return only references the renderer should actually release.
    pub(crate) fn remove(&mut self, key: &K) -> Vec<T> {
        let Some(i) = self.live.iter().position(|(k, _)| k == key) else {
            return Vec::new();
        };
        let (_, slot) = self.live.swap_remove(i);
        let in_use = self.live.iter().any(|(_, active)| active.size == slot.size);
        if in_use {
            let pinned: u64 = self.idle.iter().map(|s| s.bytes).sum();
            if self.idle.len() < MAX_IDLE && slot.bytes <= MAX_IDLE_BYTES - pinned {
                self.idle.push(slot);
                return Vec::new();
            }
        }
        let mut release = vec![slot.tile];
        if !in_use {
            // Disconnect, hide or resize. Do not retain obsolete dimensions.
            for i in (0..self.idle.len()).rev() {
                if self.idle[i].size == slot.size {
                    release.push(self.idle.swap_remove(i).tile);
                }
            }
        }
        release
    }

    // Device reset discards the entire backing texture list in one step.
    pub(crate) fn clear(&mut self) {
        self.live.clear();
        self.idle.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UHD: Extent = (3840, 2160);
    const HD: Extent = (1920, 1080);

    #[test]
    fn four_streams_can_retire_and_reuse_a_whole_batch() {
        let mut pool = StreamTiles::default();
        for id in 0..8 {
            pool.insert(id, UHD, UHD, id);
        }
        for id in 0..4 {
            assert!(pool.remove(&id).is_empty());
            assert!(pool.get(&id).is_none());
            assert!(pool.remove(&id).is_empty());
        }
        assert!(pool.take(HD).is_none());
        let mut recycled = Vec::new();
        for id in 8..12 {
            let tile = pool.take(UHD).unwrap();
            recycled.push(tile);
            pool.insert(id, UHD, UHD, tile);
        }
        recycled.sort_unstable();
        assert_eq!(recycled, [0, 1, 2, 3]);
        assert!(pool.take(UHD).is_none());
        let mut released: Vec<_> = (4..12).flat_map(|id| pool.remove(&id)).collect();
        released.sort_unstable();
        assert_eq!(released, (0..8).collect::<Vec<_>>());
        assert!(pool.take(UHD).is_none());
    }

    #[test]
    fn count_and_backing_memory_limits_apply_across_sizes() {
        let mut pool = StreamTiles::default();
        for id in 0..6 {
            pool.insert(id, HD, HD, id);
        }
        for id in 0..4 {
            assert!(pool.remove(&id).is_empty());
        }
        assert_eq!(pool.remove(&4), [4]);
        assert_eq!(pool.remove(&5).len(), 5);

        // Charge the whole backing texture even if the tile is small.
        for id in 0..2 {
            pool.insert(id, HD, (8192, 4096), id);
            pool.insert(id + 2, UHD, UHD, id + 2);
        }
        assert!(pool.remove(&0).is_empty());
        assert_eq!(pool.remove(&2), [2]);
        assert_eq!(pool.remove(&1).len(), 2);
        assert!(pool.take(HD).is_none());
        assert_eq!(pool.get(&3), Some(&3));
    }

    #[test]
    fn reset_discards_old_device_handles_and_late_removals() {
        let mut pool = StreamTiles::default();
        pool.insert(1, HD, HD, 42);
        pool.insert(2, HD, HD, 43);
        assert!(pool.remove(&1).is_empty());
        pool.clear();
        assert!(pool.take(HD).is_none());
        assert!(pool.remove(&2).is_empty());
        pool.insert(3, HD, HD, 42);
        assert_eq!(pool.remove(&3), [42]);
    }
}
