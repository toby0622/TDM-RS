use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use tdm_core::BucketState;

/// Fixed 64 KiB logical block unit (`u32` block indices address up to 256 TiB).
pub const BLOCK_SIZE: u64 = 64 * 1024;

/// Minimum remaining blocks in a slot before another worker can bisect and steal half.
pub const MIN_STEAL_BLOCKS: u32 = 8; // 512 KiB

#[inline]
const fn pack(cursor: u32, end: u32) -> u64 {
    ((end as u64) << 32) | (cursor as u64)
}

#[inline]
const fn unpack(val: u64) -> (u32, u32) {
    (val as u32, (val >> 32) as u32)
}

/// One lock-free worker slot storing `(end_block << 32) | cursor_block`.
pub struct WorkSlot {
    packed: AtomicU64,
    retrying: AtomicU32,
}

impl WorkSlot {
    fn new() -> Self {
        Self {
            packed: AtomicU64::new(0),
            retrying: AtomicU32::new(0),
        }
    }

    pub fn assign(&self, start_block: u32, end_block: u32) {
        self.packed.store(pack(start_block, end_block), Ordering::Release);
    }

    pub fn current_range(&self) -> (u32, u32) {
        unpack(self.packed.load(Ordering::Acquire))
    }

    pub fn remaining_blocks(&self) -> u32 {
        let (cursor, end) = self.current_range();
        end.saturating_sub(cursor)
    }

    pub fn set_retrying(&self, active: bool) {
        self.retrying
            .store(u32::from(active), Ordering::Relaxed);
    }

    /// Atomically claims the current `cursor` block after its bytes are fully buffered.
    ///
    /// Returns `None` if a thief stole the tail past `cursor`, ensuring zero overlap.
    pub fn commit_current_block(&self) -> Option<u32> {
        loop {
            let cur = self.packed.load(Ordering::Acquire);
            let (cursor, end) = unpack(cur);
            if cursor >= end {
                return None;
            }
            let next = pack(cursor + 1, end);
            if self
                .packed
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(cursor);
            }
        }
    }

    /// Atomically steals the upper half `[mid, end)` of this slot's remaining range.
    ///
    /// Enforces `min_blocks >= 2` so `cursor < mid < end` always holds and the victim's
    /// active `cursor` block can never be stolen (formally proven in `TdmFormal.Scheduler`).
    pub fn try_steal_half(&self, min_blocks: u32) -> Option<(u32, u32)> {
        let min_blocks = min_blocks.max(2);
        loop {
            let cur = self.packed.load(Ordering::Acquire);
            let (cursor, end) = unpack(cur);
            let rem = end.saturating_sub(cursor);
            if rem < min_blocks {
                return None;
            }
            let mid = cursor + rem / 2;
            let next = pack(cursor, mid);
            if self
                .packed
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some((mid, end));
            }
        }
    }
}

/// Lock-free bitset tracking every completed 64 KiB block for resume & 64-bucket heatmaps.
pub struct BlockBitmap {
    total_blocks: u32,
    words: Vec<AtomicU64>,
}

impl BlockBitmap {
    #[inline]
    fn tail_word_mask(total_blocks: u32) -> u64 {
        let rem = total_blocks % 64;
        if rem == 0 {
            u64::MAX
        } else {
            (1u64 << rem) - 1
        }
    }

    pub fn new(total_blocks: u32, initial_words: Option<&[u64]>) -> Self {
        let word_len = (total_blocks as usize).div_ceil(64);
        let tail_mask = Self::tail_word_mask(total_blocks);
        let mut words = Vec::with_capacity(word_len);
        for i in 0..word_len {
            let mut v = initial_words.and_then(|w| w.get(i).copied()).unwrap_or(0);
            if i + 1 == word_len {
                v &= tail_mask;
            }
            words.push(AtomicU64::new(v));
        }
        Self { total_blocks, words }
    }

    pub fn total_blocks(&self) -> u32 {
        self.total_blocks
    }

    pub fn mark_done(&self, block: u32) {
        if block >= self.total_blocks {
            return;
        }
        let word_idx = (block / 64) as usize;
        let bit = 1u64 << (block % 64);
        self.words[word_idx].fetch_or(bit, Ordering::Release);
    }

    pub fn is_done(&self, block: u32) -> bool {
        if block >= self.total_blocks {
            return false;
        }
        let word_idx = (block / 64) as usize;
        let bit = 1u64 << (block % 64);
        (self.words[word_idx].load(Ordering::Acquire) & bit) != 0
    }

    pub fn snapshot_words(&self) -> Vec<u64> {
        self.words
            .iter()
            .map(|w| w.load(Ordering::Acquire))
            .collect()
    }

    pub fn incomplete_runs(&self) -> Vec<(u32, u32)> {
        let mut runs = Vec::new();
        let mut run_start: Option<u32> = None;
        for b in 0..self.total_blocks {
            let done = self.is_done(b);
            match (done, run_start) {
                (false, None) => run_start = Some(b),
                (true, Some(s)) => {
                    runs.push((s, b));
                    run_start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = run_start {
            runs.push((s, self.total_blocks));
        }
        runs
    }

    pub fn completed_bytes(&self, total_size: u64) -> u64 {
        if self.total_blocks == 0 || total_size == 0 || self.words.is_empty() {
            return 0;
        }
        let last_block = self.total_blocks - 1;
        let last_word_idx = (last_block / 64) as usize;
        let last_bit = 1u64 << (last_block % 64);
        let tail_mask = Self::tail_word_mask(self.total_blocks);

        // Single consistent snapshot pass prevents TOCTOU underflow if `last_block` completes
        // between summing popcounts and checking `is_done(last_block)` (proven in TdmFormal.Scheduler).
        let mut done_blocks = 0u64;
        let mut last_done = false;
        for (idx, w) in self.words.iter().enumerate() {
            let mut val = w.load(Ordering::Acquire);
            if idx == last_word_idx {
                val &= tail_mask;
                last_done = (val & last_bit) != 0;
            }
            done_blocks += val.count_ones() as u64;
        }
        if last_done {
            let rem = total_size % BLOCK_SIZE;
            if rem != 0 {
                return done_blocks.saturating_sub(1) * BLOCK_SIZE + rem;
            }
        }
        (done_blocks * BLOCK_SIZE).min(total_size)
    }

    /// Checks if every block in `[start, end)` is marked done using word-level fast paths (up to 64x faster).
    pub fn is_range_done(&self, start: u32, end: u32) -> bool {
        let end = end.min(self.total_blocks);
        if start >= end {
            return true;
        }
        let mut b = start;
        while b < end {
            let word_idx = (b / 64) as usize;
            let bit_off = b % 64;
            let rem = end - b;
            let word = self.words[word_idx].load(Ordering::Acquire);
            if bit_off == 0 && rem >= 64 {
                if word != u64::MAX {
                    return false;
                }
                b += 64;
            } else {
                let take = rem.min(64 - bit_off);
                let mask = if take == 64 {
                    u64::MAX
                } else {
                    ((1u64 << take) - 1) << bit_off
                };
                if (word & mask) != mask {
                    return false;
                }
                b += take;
            }
        }
        true
    }

    pub fn all_done(&self) -> bool {
        self.is_range_done(0, self.total_blocks)
    }
}

/// Coordinates up to 64 concurrent workers over a range-capable file.
pub struct WorkStealingScheduler {
    pub total_size: u64,
    pub total_blocks: u32,
    pub bitmap: BlockBitmap,
    slots: Vec<WorkSlot>,
    backlog: Mutex<VecDeque<(u32, u32)>>,
}

impl WorkStealingScheduler {
    pub fn new(total_size: u64, num_workers: usize, saved_words: Option<&[u64]>) -> Self {
        let total_blocks = total_size.div_ceil(BLOCK_SIZE) as u32;
        let bitmap = BlockBitmap::new(total_blocks, saved_words);
        let mut runs = VecDeque::from(bitmap.incomplete_runs());

        let worker_count = num_workers.clamp(1, 64);
        let mut slots = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            slots.push(WorkSlot::new());
        }

        // Pre-shard initial incomplete runs across available workers (respecting MIN_STEAL_BLOCKS)
        // so workers avoid a startup steal storm and Worker 0 doesn't request & abort an entire-file Range.
        while runs.len() < worker_count {
            let Some((best_i, _)) = runs
                .iter()
                .enumerate()
                .filter(|(_, (s, e))| e.saturating_sub(*s) >= MIN_STEAL_BLOCKS * 2)
                .max_by_key(|(_, (s, e))| e.saturating_sub(*s))
            else {
                break;
            };
            let (s, e) = runs[best_i];
            let mid = s + (e - s) / 2;
            runs[best_i] = (s, mid);
            runs.push_back((mid, e));
        }

        // Seed worker slots with initial runs; workers without an initial run will steal dynamically.
        for slot in &slots {
            if let Some((s, e)) = runs.pop_front() {
                slot.assign(s, e);
            } else {
                break;
            }
        }

        Self {
            total_size,
            total_blocks,
            bitmap,
            slots,
            backlog: Mutex::new(runs),
        }
    }

    pub fn slot(&self, idx: usize) -> &WorkSlot {
        &self.slots[idx]
    }

    pub fn block_byte_range(&self, block: u32) -> (u64, u64) {
        let start = (block as u64) * BLOCK_SIZE;
        let end_exclusive = ((block as u64 + 1) * BLOCK_SIZE).min(self.total_size);
        (start, end_exclusive)
    }

    pub fn range_bytes(&self, start_block: u32, end_block: u32) -> (u64, u64) {
        let start = (start_block as u64) * BLOCK_SIZE;
        let end_inclusive = ((end_block as u64) * BLOCK_SIZE)
            .min(self.total_size)
            .saturating_sub(1);
        (start, end_inclusive)
    }

    /// Acquires work for an idle slot `dst_idx`: first drains resume backlog, then steals from busiest slot.
    pub fn acquire_work(&self, dst_idx: usize) -> Option<(u32, u32)> {
        if let Some((s, e)) = self.backlog.lock().unwrap().pop_front() {
            self.slots[dst_idx].assign(s, e);
            return Some((s, e));
        }

        loop {
            let mut best_idx = None;
            let mut best_rem = 0u32;
            for (i, slot) in self.slots.iter().enumerate() {
                if i == dst_idx {
                    continue;
                }
                let rem = slot.remaining_blocks();
                if rem >= MIN_STEAL_BLOCKS && rem > best_rem {
                    best_rem = rem;
                    best_idx = Some(i);
                }
            }

            let target_idx = best_idx?;
            if let Some((s, e)) = self.slots[target_idx].try_steal_half(MIN_STEAL_BLOCKS) {
                self.slots[dst_idx].assign(s, e);
                return Some((s, e));
            }
        }
    }

    /// Computes the 64-bucket heatmap snapshot without locks.
    pub fn heatmap_buckets(&self) -> Vec<u8> {
        let mut buckets = vec![BucketState::Pending as u8; 64];
        if self.total_blocks == 0 {
            buckets.fill(BucketState::Done as u8);
            return buckets;
        }

        for (bucket_idx, cell) in buckets.iter_mut().enumerate() {
            let b_start = ((bucket_idx as u64 * self.total_blocks as u64) / 64) as u32;
            let b_end = (((bucket_idx as u64 + 1) * self.total_blocks as u64) / 64)
                .max(b_start as u64 + 1)
                .min(self.total_blocks as u64) as u32;

            if self.bitmap.is_range_done(b_start, b_end) {
                *cell = BucketState::Done as u8;
            }
        }

        for slot in &self.slots {
            let (cursor, end) = slot.current_range();
            if cursor < end {
                let bucket_idx =
                    (((cursor as u64) * 64) / (self.total_blocks as u64)).min(63) as usize;
                if slot.retrying.load(Ordering::Relaxed) != 0 {
                    buckets[bucket_idx] = BucketState::Retrying as u8;
                } else if buckets[bucket_idx] != BucketState::Done as u8 {
                    buckets[bucket_idx] = BucketState::Active as u8;
                }
            }
        }

        buckets
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn lock_free_steal_covers_all_blocks_without_overlap() {
        let total_size = 32 * 1024 * 1024 + 123; // 32 MiB + tail
        let sched = Arc::new(WorkStealingScheduler::new(total_size, 16, None));
        let mut seen = vec![0u32; sched.total_blocks as usize];

        // Simulate worker 0 and worker 1 stealing repeatedly
        let mut handles = Vec::new();
        let counts = Arc::new((0..sched.total_blocks).map(|_| AtomicU32::new(0)).collect::<Vec<_>>());

        for w in 0..16 {
            let sched = Arc::clone(&sched);
            let counts = Arc::clone(&counts);
            handles.push(std::thread::spawn(move || {
                loop {
                    let (mut cur, end) = sched.slot(w).current_range();
                    if cur >= end {
                        if sched.acquire_work(w).is_none() {
                            break;
                        }
                        continue;
                    }
                    while let Some(block) = sched.slot(w).commit_current_block() {
                        counts[block as usize].fetch_add(1, Ordering::Relaxed);
                        sched.bitmap.mark_done(block);
                        cur = block + 1;
                        let _ = cur;
                    }
                }
            }));
        }

        for h in handles {
            h.join().unwrap();
        }

        for (i, c) in counts.iter().enumerate() {
            seen[i] = c.load(Ordering::Relaxed);
            assert_eq!(seen[i], 1, "block {i} processed {} times", seen[i]);
        }
        assert!(sched.bitmap.all_done());
        assert_eq!(sched.bitmap.completed_bytes(total_size), total_size);
    }

    #[test]
    fn resume_picks_up_only_incomplete_runs() {
        let total_size = 2 * 1024 * 1024;
        let total_blocks = (total_size / BLOCK_SIZE) as u32;
        let bm = BlockBitmap::new(total_blocks, None);
        for b in 0..10 {
            bm.mark_done(b);
        }
        for b in 20..total_blocks {
            bm.mark_done(b);
        }
        let saved = bm.snapshot_words();
        let resumed = WorkStealingScheduler::new(total_size, 4, Some(&saved));
        assert_eq!(resumed.bitmap.incomplete_runs(), vec![(10, 20)]);
    }

    #[test]
    fn try_steal_half_never_steals_victims_active_cursor_even_with_min_1() {
        let slot = WorkSlot::new();
        slot.assign(5, 6);
        assert_eq!(slot.try_steal_half(1), None);
        assert_eq!(slot.current_range(), (5, 6));

        slot.assign(5, 7);
        let stolen = slot.try_steal_half(1).expect("rem=2 should bisect safely");
        assert_eq!(slot.current_range(), (5, 6));
        assert_eq!(stolen, (6, 7));
    }

    #[test]
    fn bitmap_masks_stray_high_bits_and_never_underflows_completed_bytes() {
        // 1 block total (10 KiB file), but corrupted initial word has stray high bits set.
        let bm = BlockBitmap::new(1, Some(&[u64::MAX ^ 1]));
        assert!(!bm.is_done(0));
        assert_eq!(bm.completed_bytes(10 * 1024), 0);

        bm.mark_done(0);
        assert_eq!(bm.completed_bytes(10 * 1024), 10 * 1024);
    }
}
