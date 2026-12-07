//! Device-local slab suballocator dedicated to HD replacement `vk::Image` allocations.
//!
//! NVIDIA drivers enforce `maxMemoryAllocationCount = 4096` globally per device.
//! Suballocating HD texture pack images from 64 MiB slabs (keyed by Vulkan
//! `memory_type_index`) reduces thousands of per-texture `vkAllocateMemory` calls
//! down to a few dozen slabs while avoiding `bufferImageGranularity` hazards by
//! never mixing linear buffers and optimal images in the same slab.
//!
//! Single oversized images (> `slab_size`) cleanly fall back to dedicated
//! allocations, freed immediately upon image retirement. Completely empty slabs
//! are automatically returned to Vulkan so VRAM is released on eviction or
//! texture-pack unload/hot-reload.

use std::collections::HashMap;

/// Default device-local slab size (64 MiB).
pub(crate) const SLAB_SIZE: u64 = 64 << 20;

/// One contiguous free byte interval `[offset, offset + size)` inside a slab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FreeRange {
    offset: u64,
    size: u64,
}

/// Handle representing either a suballocated range inside a slab or a dedicated
/// backing allocation for a single oversized image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlabAllocation<H: Copy> {
    pub(crate) memory: H,
    pub(crate) offset: u64,
    pub(crate) size: u64,
    pub(crate) memory_type_index: u32,
    /// `Some(slab_id)` when suballocated from a slab, `None` for a dedicated allocation.
    pub(crate) slab_id: Option<u64>,
}

struct Slab<H> {
    id: u64,
    handle: H,
    size: u64,
    live_allocs: usize,
    /// Sorted, non-overlapping, maximally coalesced free byte ranges.
    free: Vec<FreeRange>,
}

/// Aligns `offset` up to the next multiple of `alignment` (`alignment >= 1`).
#[inline]
fn align_up(offset: u64, alignment: u64) -> Option<u64> {
    let rem = offset % alignment;
    if rem == 0 {
        Some(offset)
    } else {
        offset.checked_add(alignment - rem)
    }
}

impl<H: Copy> Slab<H> {
    fn new(id: u64, handle: H, size: u64) -> Self {
        Self {
            id,
            handle,
            size,
            live_allocs: 0,
            free: vec![FreeRange { offset: 0, size }],
        }
    }

    /// Finds the best-fit free range in this slab for `(size, alignment)`.
    /// Returns `(range_idx, aligned_offset, range_size)` on success.
    fn find_best_fit(&self, size: u64, alignment: u64) -> Option<(usize, u64, u64)> {
        let mut best: Option<(usize, u64, u64)> = None;
        for (idx, range) in self.free.iter().enumerate() {
            let Some(aligned) = align_up(range.offset, alignment) else {
                continue;
            };
            let Some(end) = aligned.checked_add(size) else {
                continue;
            };
            let range_end = range.offset + range.size;
            if end <= range_end {
                let is_better = match best {
                    None => true,
                    Some((_, _, best_range_size)) => range.size < best_range_size,
                };
                if is_better {
                    best = Some((idx, aligned, range.size));
                    // Exact fit cannot be beaten.
                    if range.size == size && aligned == range.offset {
                        break;
                    }
                }
            }
        }
        best
    }

    /// Carves `[aligned_offset, aligned_offset + size)` out of `self.free[range_idx]`.
    fn carve(&mut self, range_idx: usize, aligned_offset: u64, size: u64) {
        let range = self.free[range_idx];
        let range_end = range.offset + range.size;
        let alloc_end = aligned_offset + size;
        debug_assert!(aligned_offset >= range.offset && alloc_end <= range_end);

        let front_pad = aligned_offset - range.offset;
        let back_rem = range_end - alloc_end;

        match (front_pad > 0, back_rem > 0) {
            (false, false) => {
                self.free.remove(range_idx);
            }
            (true, false) => {
                self.free[range_idx].size = front_pad;
            }
            (false, true) => {
                self.free[range_idx] = FreeRange {
                    offset: alloc_end,
                    size: back_rem,
                };
            }
            (true, true) => {
                self.free[range_idx].size = front_pad;
                self.free.insert(
                    range_idx + 1,
                    FreeRange {
                        offset: alloc_end,
                        size: back_rem,
                    },
                );
            }
        }
        self.live_allocs += 1;
    }

    /// Returns `[offset, offset + size)` to the free list, coalescing with
    /// adjacent free ranges on the left, right, or both sides.
    fn release(&mut self, offset: u64, size: u64) {
        let end = offset + size;
        let idx = self.free.partition_point(|r| r.offset < offset);

        let merge_left = idx > 0 && {
            let prev = self.free[idx - 1];
            debug_assert!(
                prev.offset + prev.size <= offset,
                "double free or overlapping range in slab {}: prev={prev:?}, freeing={offset}..{end}",
                self.id
            );
            prev.offset + prev.size == offset
        };
        let merge_right = idx < self.free.len() && {
            let next = self.free[idx];
            debug_assert!(
                end <= next.offset,
                "double free or overlapping range in slab {}: next={next:?}, freeing={offset}..{end}",
                self.id
            );
            end == next.offset
        };

        match (merge_left, merge_right) {
            (true, true) => {
                let right_size = self.free.remove(idx).size;
                self.free[idx - 1].size += size + right_size;
            }
            (true, false) => {
                self.free[idx - 1].size += size;
            }
            (false, true) => {
                self.free[idx].offset = offset;
                self.free[idx].size += size;
            }
            (false, false) => {
                self.free.insert(idx, FreeRange { offset, size });
            }
        }

        debug_assert!(self.live_allocs > 0);
        self.live_allocs -= 1;
        if self.live_allocs == 0 {
            debug_assert_eq!(
                self.free.as_slice(),
                &[FreeRange {
                    offset: 0,
                    size: self.size
                }],
                "empty slab {} did not coalesce back to full span",
                self.id
            );
        }
    }

    #[cfg(test)]
    fn free_range_count(&self) -> usize {
        self.free.len()
    }
}

/// Device-local slab suballocator keyed by Vulkan `memory_type_index`.
///
/// Generic over backing memory handle `H` (`vk::DeviceMemory` in Vulkan,
/// integer IDs in pure-Rust unit tests).
pub(crate) struct SlabPool<H: Copy> {
    slab_size: u64,
    next_slab_id: u64,
    slabs_by_type: HashMap<u32, Vec<Slab<H>>>,
    dedicated_count: usize,
    backed_bytes: u64,
    allocated_bytes: u64,
}

impl<H: Copy> SlabPool<H> {
    pub(crate) fn new(slab_size: u64) -> Self {
        assert!(slab_size > 0, "slab_size must be positive");
        Self {
            slab_size,
            next_slab_id: 1,
            slabs_by_type: HashMap::new(),
            dedicated_count: 0,
            backed_bytes: 0,
            allocated_bytes: 0,
        }
    }

    /// Suballocates `(size, alignment)` from a slab of `memory_type_index`,
    /// creating a new `slab_size` backing allocation if needed.
    ///
    /// If `size > slab_size` or `alignment > slab_size`, falls back to a
    /// dedicated backing allocation of `size` bytes.
    pub(crate) fn alloc<E, F>(
        &mut self,
        memory_type_index: u32,
        size: u64,
        alignment: u64,
        mut alloc_backing: F,
    ) -> Result<SlabAllocation<H>, E>
    where
        F: FnMut(u32, u64) -> Result<H, E>,
    {
        let size = size.max(1);
        let alignment = alignment.max(1);

        // Oversized single image fallback (e.g. 4096x4096 RGBA8 mip chain ~85 MiB).
        if size > self.slab_size || alignment > self.slab_size {
            let memory = alloc_backing(memory_type_index, size)?;
            self.dedicated_count += 1;
            self.backed_bytes += size;
            self.allocated_bytes += size;
            return Ok(SlabAllocation {
                memory,
                offset: 0,
                size,
                memory_type_index,
                slab_id: None,
            });
        }

        // Best-fit search across existing slabs for this memory type.
        if let Some(slabs) = self.slabs_by_type.get_mut(&memory_type_index) {
            let mut best: Option<(usize, usize, u64, u64)> = None;
            for (slab_idx, slab) in slabs.iter().enumerate() {
                if let Some((range_idx, aligned_offset, range_size)) = slab.find_best_fit(size, alignment) {
                    let is_better = match best {
                        None => true,
                        Some((_, _, _, best_size)) => range_size < best_size,
                    };
                    if is_better {
                        best = Some((slab_idx, range_idx, aligned_offset, range_size));
                        if range_size == size {
                            break;
                        }
                    }
                }
            }
            if let Some((slab_idx, range_idx, aligned_offset, _)) = best {
                let slab = &mut slabs[slab_idx];
                slab.carve(range_idx, aligned_offset, size);
                self.allocated_bytes += size;
                return Ok(SlabAllocation {
                    memory: slab.handle,
                    offset: aligned_offset,
                    size,
                    memory_type_index,
                    slab_id: Some(slab.id),
                });
            }
        }

        // No existing slab could fit this image; allocate a fresh slab.
        let handle = alloc_backing(memory_type_index, self.slab_size)?;
        let id = self.next_slab_id;
        self.next_slab_id += 1;
        let mut slab = Slab::new(id, handle, self.slab_size);
        slab.carve(0, 0, size);
        self.slabs_by_type.entry(memory_type_index).or_default().push(slab);
        self.backed_bytes += self.slab_size;
        self.allocated_bytes += size;
        Ok(SlabAllocation {
            memory: handle,
            offset: 0,
            size,
            memory_type_index,
            slab_id: Some(id),
        })
    }

    /// Returns an allocation to its slab (coalescing adjacent free ranges) and
    /// immediately invokes `free_backing` when a dedicated allocation is freed
    /// or a slab becomes completely empty.
    pub(crate) fn free<F>(&mut self, alloc: SlabAllocation<H>, mut free_backing: F)
    where
        F: FnMut(H),
    {
        self.allocated_bytes = self.allocated_bytes.saturating_sub(alloc.size);
        match alloc.slab_id {
            None => {
                self.dedicated_count = self.dedicated_count.saturating_sub(1);
                self.backed_bytes = self.backed_bytes.saturating_sub(alloc.size);
                free_backing(alloc.memory);
            }
            Some(slab_id) => {
                let mut remove_type_entry = false;
                let mut empty_handle = None;
                if let Some(slabs) = self.slabs_by_type.get_mut(&alloc.memory_type_index) {
                    if let Some(pos) = slabs.iter().position(|s| s.id == slab_id) {
                        slabs[pos].release(alloc.offset, alloc.size);
                        if slabs[pos].live_allocs == 0 {
                            let removed = slabs.swap_remove(pos);
                            self.backed_bytes = self.backed_bytes.saturating_sub(removed.size);
                            empty_handle = Some(removed.handle);
                            remove_type_entry = slabs.is_empty();
                        }
                    } else {
                        debug_assert!(false, "unknown slab_id {slab_id} in SlabPool::free");
                    }
                } else {
                    debug_assert!(
                        false,
                        "unknown memory_type_index {} in SlabPool::free",
                        alloc.memory_type_index
                    );
                }
                if remove_type_entry {
                    self.slabs_by_type.remove(&alloc.memory_type_index);
                }
                if let Some(handle) = empty_handle {
                    free_backing(handle);
                }
            }
        }
    }

    /// Frees any remaining slab backing allocations (defense-in-depth for `Drop`).
    /// Dedicated allocations are owned by their `SlabAllocation` handles and
    /// should be freed via `free()` before calling `destroy_all()`.
    #[cfg_attr(not(feature = "vulkan"), allow(dead_code))]
    pub(crate) fn destroy_all<F>(&mut self, mut free_backing: F)
    where
        F: FnMut(H),
    {
        for (_, slabs) in self.slabs_by_type.drain() {
            for slab in slabs {
                self.backed_bytes = self.backed_bytes.saturating_sub(slab.size);
                free_backing(slab.handle);
            }
        }
        self.allocated_bytes = 0;
        self.dedicated_count = 0;
        self.backed_bytes = 0;
    }

    /// Number of active multi-image slabs across all memory types.
    pub(crate) fn slab_count(&self) -> usize {
        self.slabs_by_type.values().map(Vec::len).sum()
    }

    /// Number of active oversized dedicated allocations.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn dedicated_count(&self) -> usize {
        self.dedicated_count
    }

    /// Total number of live underlying `vkAllocateMemory` allocations (slabs + dedicated).
    pub(crate) fn vk_allocation_count(&self) -> usize {
        self.slab_count() + self.dedicated_count
    }

    /// Total bytes backed by underlying allocations (slabs + dedicated).
    pub(crate) fn backed_bytes(&self) -> u64 {
        self.backed_bytes
    }

    /// Total bytes currently suballocated to live images (including dedicated).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn allocated_bytes(&self) -> u64 {
        self.allocated_bytes
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[derive(Default)]
    struct MockDevice {
        next_handle: u64,
        live: HashSet<u64>,
        alloc_calls: usize,
        free_calls: usize,
    }

    impl MockDevice {
        fn alloc(&mut self, _mem_type: u32, _size: u64) -> Result<u64, &'static str> {
            self.next_handle += 1;
            let h = self.next_handle;
            self.live.insert(h);
            self.alloc_calls += 1;
            Ok(h)
        }

        fn free(&mut self, handle: u64) {
            assert!(self.live.remove(&handle), "double free of backing handle {handle}");
            self.free_calls += 1;
        }
    }

    #[test]
    fn alignment_4k_64k_256k_is_strictly_honored_without_overlap() {
        let mut dev = MockDevice::default();
        let mut pool = SlabPool::new(SLAB_SIZE);

        let requests = [
            (4096u64, 4096u64),
            (12_288, 65_536),      // forces 64K alignment padding after 4K
            (100_000, 262_144),    // forces 256K alignment padding
            (4096, 4096),          // should pack neatly into a front-padding gap!
            (65_536, 65_536),
            (524_288, 262_144),
            (4096, 4096),
        ];

        let mut allocs = Vec::new();
        for &(size, align) in &requests {
            let a = pool.alloc(0, size, align, |t, s| dev.alloc(t, s)).unwrap();
            assert_eq!(a.offset % align, 0, "offset {} not aligned to {}", a.offset, align);
            assert_eq!(a.size, size);
            assert!(a.slab_id.is_some());
            // Verify non-overlap against all existing allocations in the same slab.
            for prev in &allocs {
                let prev: &SlabAllocation<u64> = prev;
                if prev.slab_id == a.slab_id {
                    let disjoint = a.offset + a.size <= prev.offset || prev.offset + prev.size <= a.offset;
                    assert!(disjoint, "overlap between {prev:?} and {a:?}");
                }
            }
            allocs.push(a);
        }

        assert_eq!(pool.slab_count(), 1);
        assert_eq!(dev.alloc_calls, 1);
        assert_eq!(pool.backed_bytes(), SLAB_SIZE);

        for a in allocs {
            pool.free(a, |h| dev.free(h));
        }
        assert_eq!(pool.slab_count(), 0);
        assert_eq!(pool.backed_bytes(), 0);
        assert_eq!(pool.allocated_bytes(), 0);
        assert!(dev.live.is_empty());
        assert_eq!(dev.free_calls, 1);
    }

    #[test]
    fn free_range_coalescing_merges_left_right_and_both_sides() {
        let mut dev = MockDevice::default();
        // 4 MiB slab divided into four 1 MiB blocks: A, B, C, D.
        let slab_size = 4 << 20;
        let block = 1 << 20;
        let mut pool = SlabPool::new(slab_size);

        let a = pool.alloc(0, block, 4096, |t, s| dev.alloc(t, s)).unwrap();
        let b = pool.alloc(0, block, 4096, |t, s| dev.alloc(t, s)).unwrap();
        let c = pool.alloc(0, block, 4096, |t, s| dev.alloc(t, s)).unwrap();
        let d = pool.alloc(0, block, 4096, |t, s| dev.alloc(t, s)).unwrap();
        assert_eq!((a.offset, b.offset, c.offset, d.offset), (0, block, 2 * block, 3 * block));
        assert_eq!(pool.slabs_by_type[&0][0].free_range_count(), 0);

        // Free A (standalone) and C (standalone) -> 2 disjoint free ranges.
        pool.free(a, |h| dev.free(h));
        pool.free(c, |h| dev.free(h));
        assert_eq!(pool.slabs_by_type[&0][0].free_range_count(), 2);

        // Free B -> must coalesce BOTH sides (A + B + C = 3 MiB contiguous range)!
        pool.free(b, |h| dev.free(h));
        assert_eq!(pool.slabs_by_type[&0][0].free_range_count(), 1);
        assert_eq!(
            pool.slabs_by_type[&0][0].free,
            vec![FreeRange { offset: 0, size: 3 * block }]
        );

        // Prove the coalesced 3 MiB hole can now satisfy a single 3 MiB allocation without a new slab.
        let big = pool.alloc(0, 3 * block, 65_536, |t, s| dev.alloc(t, s)).unwrap();
        assert_eq!(big.offset, 0);
        assert_eq!(pool.slab_count(), 1);
        assert_eq!(dev.alloc_calls, 1);

        // Now test left-only and right-only merges:
        // Free big (0..3M), split it into X (0..1M), Y (1M..2M), Z (2M..3M), keep D (3M..4M).
        pool.free(big, |h| dev.free(h));
        let x = pool.alloc(0, block, 4096, |t, s| dev.alloc(t, s)).unwrap();
        let y = pool.alloc(0, block, 4096, |t, s| dev.alloc(t, s)).unwrap();
        let z = pool.alloc(0, block, 4096, |t, s| dev.alloc(t, s)).unwrap();
        // Free Y -> [1M..2M]
        pool.free(y, |h| dev.free(h));
        // Free X -> merges RIGHT into [0..2M]
        pool.free(x, |h| dev.free(h));
        assert_eq!(pool.slabs_by_type[&0][0].free, vec![FreeRange { offset: 0, size: 2 * block }]);
        // Free Z -> merges LEFT into [0..3M]
        pool.free(z, |h| dev.free(h));
        assert_eq!(pool.slabs_by_type[&0][0].free, vec![FreeRange { offset: 0, size: 3 * block }]);
        // Free D -> slab becomes completely empty and is reclaimed back to device!
        pool.free(d, |h| dev.free(h));
        assert_eq!(pool.slab_count(), 0);
        assert!(dev.live.is_empty());
    }

    #[test]
    fn multi_slab_growth_reclaim_memory_types_and_oversized_fallback() {
        let mut dev = MockDevice::default();
        let mut pool = SlabPool::new(SLAB_SIZE);

        // Allocate 3 x 32 MiB on memory type 1 -> requires 2 slabs (64 MiB each).
        let s1 = pool.alloc(1, 32 << 20, 65_536, |t, s| dev.alloc(t, s)).unwrap();
        let s2 = pool.alloc(1, 32 << 20, 65_536, |t, s| dev.alloc(t, s)).unwrap();
        let s3 = pool.alloc(1, 32 << 20, 65_536, |t, s| dev.alloc(t, s)).unwrap();
        assert_eq!(pool.slab_count(), 2);
        assert_eq!(pool.vk_allocation_count(), 2);
        assert_eq!(pool.backed_bytes(), 128 << 20);

        // Different memory_type_index (type 2) gets its own separate slab.
        let other_type = pool.alloc(2, 1 << 20, 65_536, |t, s| dev.alloc(t, s)).unwrap();
        assert_eq!(pool.slab_count(), 3);
        assert_ne!(other_type.memory, s1.memory);
        assert_ne!(other_type.memory, s3.memory);

        // Oversized 85 MiB image (4096x4096 RGBA8 mip chain) uses dedicated fallback.
        let huge_size = 85 << 20;
        let huge = pool.alloc(1, huge_size, 65_536, |t, s| dev.alloc(t, s)).unwrap();
        assert_eq!(huge.slab_id, None);
        assert_eq!(huge.offset, 0);
        assert_eq!(pool.slab_count(), 3);
        assert_eq!(pool.dedicated_count(), 1);
        assert_eq!(pool.vk_allocation_count(), 4);
        assert_eq!(pool.backed_bytes(), (192 << 20) + huge_size);

        // Free oversized allocation -> dedicated memory freed immediately, slabs untouched.
        pool.free(huge, |h| dev.free(h));
        assert_eq!(pool.dedicated_count(), 0);
        assert_eq!(pool.slab_count(), 3);
        assert_eq!(pool.vk_allocation_count(), 3);

        // Free s3 (sole allocation in slab 2) -> slab 2 is immediately reclaimed!
        pool.free(s3, |h| dev.free(h));
        assert_eq!(pool.slab_count(), 2);
        assert_eq!(pool.backed_bytes(), 128 << 20);

        // Free remaining allocations -> all slabs reclaimed, zero leaked handles!
        pool.free(s1, |h| dev.free(h));
        pool.free(s2, |h| dev.free(h));
        pool.free(other_type, |h| dev.free(h));
        assert_eq!(pool.slab_count(), 0);
        assert_eq!(pool.vk_allocation_count(), 0);
        assert_eq!(pool.backed_bytes(), 0);
        assert_eq!(pool.allocated_bytes(), 0);
        assert!(dev.live.is_empty());
        assert_eq!(dev.alloc_calls, dev.free_calls);
    }

    #[test]
    fn thousands_of_textures_pack_into_handful_of_slabs() {
        let mut dev = MockDevice::default();
        let mut pool = SlabPool::new(SLAB_SIZE);

        // Simulate 3,000 textures of 256 KiB each (~750 MiB total).
        let mut allocs = Vec::with_capacity(3000);
        for _ in 0..3000 {
            allocs.push(pool.alloc(0, 256 << 10, 65_536, |t, s| dev.alloc(t, s)).unwrap());
        }
        // 3000 * 256 KiB = 750 MiB => ceil(750 / 64) = 12 slabs!
        assert_eq!(pool.slab_count(), 12);
        assert_eq!(pool.vk_allocation_count(), 12);
        assert_eq!(dev.alloc_calls, 12);

        // Evict every other texture, then allocate 1,500 replacements -> zero new slabs needed!
        for i in (0..allocs.len()).step_by(2).rev() {
            let a = allocs.swap_remove(i);
            pool.free(a, |h| dev.free(h));
        }
        for _ in 0..1500 {
            allocs.push(pool.alloc(0, 256 << 10, 65_536, |t, s| dev.alloc(t, s)).unwrap());
        }
        assert_eq!(pool.slab_count(), 12);
        assert_eq!(dev.alloc_calls, 12);

        for a in allocs {
            pool.free(a, |h| dev.free(h));
        }
        assert_eq!(pool.slab_count(), 0);
        assert!(dev.live.is_empty());
    }
}
