use std::alloc::Layout;
use std::ptr::NonNull;
use std::sync::{
    atomic::{AtomicIsize, Ordering},
    OnceLock,
};

use super::CachePadded;
use crate::alloc::{self, AllocError, Allocator};

// A sharded atomic counter.
//
// Sharding the length counter of `HashMap` is extremely important,
// as a single point of contention for insertions/deletions significantly
// degrades concurrent performance.
//
// We can take advantage of the fact that `seize::Guard`
pub struct Counter {
    // A pointer to `shards` cache-padded counters.
    //
    // Invariant: This pointer is initialized and valid for reads and writes
    // until `Counter::dealloc` is called.
    ptr: NonNull<CachePadded<AtomicIsize>>,

    // The number of shards, always a power-of-two.
    shards: usize,
}

// Safety: A `Counter` owns an array of atomic counters, which are `Send` and `Sync`.
unsafe impl Send for Counter {}
unsafe impl Sync for Counter {}

impl Counter {
    // Create a new `Counter` in the given allocator.
    pub fn new_in<A>(allocator: &A) -> Result<Counter, AllocError>
    where
        A: Allocator,
    {
        // available_parallelism is quite slow (microseconds).
        static CPUS: OnceLock<usize> = OnceLock::new();
        let num_cpus = *CPUS.get_or_init(|| {
            std::thread::available_parallelism()
                .map(Into::into)
                .unwrap_or(1)
        });

        // Round up to the next power-of-two for fast modulo.
        let shards = num_cpus.next_power_of_two();

        // Note that a zeroed counter is a valid initial state.
        let ptr = alloc::alloc_zeroed(allocator, Counter::layout(shards)?)?;

        Ok(Counter {
            ptr: ptr.cast(),
            shards,
        })
    }

    // Deallocate the counter.
    //
    // # Safety
    //
    // The allocator must be the one this counter was allocated in, and the counter
    // may not be accessed after this call.
    pub unsafe fn dealloc<A>(&mut self, allocator: &A)
    where
        A: Allocator,
    {
        // Safety: Guaranteed by the caller. Note that the layout was already computed
        // successfully when the counter was allocated.
        match Counter::layout(self.shards) {
            Ok(layout) => unsafe { allocator.deallocate(self.ptr.cast(), layout) },
            Err(_) => unreachable!("counter was allocated with an invalid layout"),
        }
    }

    // Return the shard for the given thread ID.
    #[inline]
    pub fn get(&self, guard: &impl seize::Guard) -> &AtomicIsize {
        // Guard thread IDs are essentially perfectly sharded due to
        // the internal thread ID allocator, which makes contention
        // very unlikely even with the exact number of shards as CPUs.
        let shard = guard.thread_id() & (self.shards - 1);

        // Safety: The shard index is in-bounds due to the mask above, and the
        // allocation is valid for the lifetime of the counter.
        unsafe { &(*self.ptr.as_ptr().add(shard)).value }
    }

    // Returns the sum of all counter shards.
    #[inline]
    pub fn sum(&self) -> usize {
        // Safety: The allocation contains `self.shards` initialized counters.
        let shards = unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.shards) };

        shards
            .iter()
            .map(|shard| shard.value.load(Ordering::Relaxed))
            .sum::<isize>()
            .try_into()
            // Depending on the order of deletion/insertions this might be negative,
            // in which case we assume the map is empty.
            .unwrap_or(0)
    }

    // The layout of the counter allocation.
    fn layout(shards: usize) -> Result<Layout, AllocError> {
        Layout::array::<CachePadded<AtomicIsize>>(shards).map_err(|_| AllocError)
    }
}
