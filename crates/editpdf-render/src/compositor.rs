use std::collections::{HashMap, VecDeque};

use editpdf_model::{NodeId, PageId};

/// Unique cache lookup key identifying a rasterized page tile at a quantized zoom bucket.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub struct TileKey {
    /// Identifier of the page being rendered.
    pub page_id: PageId,
    /// Quantized zoom level bucket (e.g. percentage or fixed-point scale).
    pub zoom_bucket: u32,
    /// Horizontal tile grid coordinate.
    pub tile_x: u32,
    /// Vertical tile grid coordinate.
    pub tile_y: u32,
}

/// Premultiplied or straight RGBA8 pixel buffer for a single cached tile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderedTile {
    /// Tile width in device pixels.
    pub width: u32,
    /// Tile height in device pixels.
    pub height: u32,
    /// Raw RGBA8 pixel data (`width * height * 4` bytes).
    pub pixels_rgba: Vec<u8>,
}

/// Bounded least-recently-used (LRU) cache of rasterized background [`RenderedTile`]s.
#[derive(Debug)]
pub struct TileCache {
    max_entries: usize,
    entries: HashMap<TileKey, RenderedTile>,
    order: VecDeque<TileKey>,
}

impl TileCache {
    /// Creates an empty [`TileCache`] bounded to at most `max_entries` tiles.
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            entries: HashMap::with_capacity(max_entries),
            order: VecDeque::with_capacity(max_entries),
        }
    }

    /// Looks up a cached tile and promotes it to most-recently-used position.
    pub fn get(&mut self, key: &TileKey) -> Option<&RenderedTile> {
        if !self.entries.contains_key(key) {
            return None;
        }
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(*key);
        self.entries.get(key)
    }

    /// Inserts or updates a tile, evicting the least-recently-used entry if at capacity.
    pub fn insert(&mut self, key: TileKey, tile: RenderedTile) {
        if self.max_entries == 0 {
            return;
        }

        if let std::collections::hash_map::Entry::Occupied(mut entry) = self.entries.entry(key) {
            entry.insert(tile);
            if let Some(pos) = self.order.iter().position(|k| *k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key);
            return;
        }

        while self.entries.len() >= self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }

        self.entries.insert(key, tile);
        self.order.push_back(key);
    }

    /// Removes all cached tiles belonging to `page_id`.
    pub fn invalidate_page(&mut self, page_id: PageId) {
        tracing::trace!(?page_id, "invalidating cached tiles for page");
        self.entries.retain(|key, _| key.page_id != page_id);
        self.order.retain(|key| key.page_id != page_id);
    }

    /// Returns the current number of cached tiles.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the cache holds no tiles.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Two-layer 60 FPS hybrid compositor combining cached `hayro` background tiles (Layer 1)
/// with live `tiny-skia` / canvas rendering of active nodes (Layer 2).
#[derive(Debug)]
pub struct HybridCompositor {
    cache: TileCache,
    active_nodes: Vec<NodeId>,
}

impl HybridCompositor {
    /// Creates a new [`HybridCompositor`] with a [`TileCache`] bounded to `max_cache_entries`.
    pub fn new(max_cache_entries: usize) -> Self {
        Self {
            cache: TileCache::new(max_cache_entries),
            active_nodes: Vec::new(),
        }
    }

    /// Updates the set of scene nodes currently being interactively edited on the live layer.
    pub fn set_active_nodes(&mut self, nodes: Vec<NodeId>) {
        self.active_nodes = nodes;
    }

    /// Invalidates all background tiles cached for `page_id`.
    pub fn invalidate_page(&mut self, page_id: PageId) {
        self.cache.invalidate_page(page_id);
    }

    /// Returns the slice of node IDs currently rendered on the live overlay layer.
    pub fn active_nodes(&self) -> &[NodeId] {
        &self.active_nodes
    }

    /// Returns an immutable reference to the underlying [`TileCache`].
    pub fn cache(&self) -> &TileCache {
        &self.cache
    }

    /// Returns a mutable reference to the underlying [`TileCache`].
    pub fn cache_mut(&mut self) -> &mut TileCache {
        &mut self.cache
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tile(fill: u8) -> RenderedTile {
        RenderedTile {
            width: 2,
            height: 2,
            pixels_rgba: vec![fill; 16],
        }
    }

    #[test]
    fn tile_cache_evicts_least_recently_used_entry() {
        let mut cache = TileCache::new(2);
        let k1 = TileKey {
            page_id: PageId(1),
            zoom_bucket: 100,
            tile_x: 0,
            tile_y: 0,
        };
        let k2 = TileKey {
            page_id: PageId(1),
            zoom_bucket: 100,
            tile_x: 1,
            tile_y: 0,
        };
        let k3 = TileKey {
            page_id: PageId(1),
            zoom_bucket: 100,
            tile_x: 0,
            tile_y: 1,
        };

        cache.insert(k1, sample_tile(1));
        cache.insert(k2, sample_tile(2));
        assert_eq!(cache.len(), 2);

        // Touch k1 so k2 becomes least-recently-used.
        assert!(cache.get(&k1).is_some());

        // Inserting k3 must evict k2 while preserving k1.
        cache.insert(k3, sample_tile(3));
        assert_eq!(cache.len(), 2);
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k3).is_some());
    }

    #[test]
    fn invalidate_page_removes_only_matching_page_tiles() {
        let mut compositor = HybridCompositor::new(8);
        let p1_tile_a = TileKey {
            page_id: PageId(1),
            zoom_bucket: 100,
            tile_x: 0,
            tile_y: 0,
        };
        let p1_tile_b = TileKey {
            page_id: PageId(1),
            zoom_bucket: 150,
            tile_x: 1,
            tile_y: 1,
        };
        let p2_tile = TileKey {
            page_id: PageId(2),
            zoom_bucket: 100,
            tile_x: 0,
            tile_y: 0,
        };

        compositor.cache_mut().insert(p1_tile_a, sample_tile(10));
        compositor.cache_mut().insert(p1_tile_b, sample_tile(11));
        compositor.cache_mut().insert(p2_tile, sample_tile(20));
        assert_eq!(compositor.cache().len(), 3);

        compositor.invalidate_page(PageId(1));
        assert_eq!(compositor.cache().len(), 1);
        assert!(compositor.cache_mut().get(&p1_tile_a).is_none());
        assert!(compositor.cache_mut().get(&p1_tile_b).is_none());
        assert!(compositor.cache_mut().get(&p2_tile).is_some());
    }
}
