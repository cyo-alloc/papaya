use std::alloc::Layout;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use papaya::alloc::AllocError;
use papaya::{Allocator, Global, HashMap, HashSet, ResizeMode};

#[derive(Default, Debug)]
struct Stats {
    // The number of bytes currently allocated.
    allocated: AtomicUsize,

    // The total number of allocations.
    allocations: AtomicUsize,
}

// An allocator that tracks all allocations made through it.
//
// Note that this allocator is not zero-sized, so a copy of it is stored inline
// in every entry and table allocation.
#[derive(Clone, Debug)]
struct Counting(Arc<Stats>);

unsafe impl Allocator for Counting {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = Global.allocate(layout)?;
        self.0.allocated.fetch_add(layout.size(), Ordering::Relaxed);
        self.0.allocations.fetch_add(1, Ordering::Relaxed);
        Ok(ptr)
    }

    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = Global.allocate_zeroed(layout)?;
        self.0.allocated.fetch_add(layout.size(), Ordering::Relaxed);
        self.0.allocations.fetch_add(1, Ordering::Relaxed);
        Ok(ptr)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        self.0.allocated.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { Global.deallocate(ptr, layout) }
    }
}

#[test]
fn map_uses_allocator() {
    for resize_mode in [ResizeMode::Blocking, ResizeMode::Incremental(64)] {
        let stats = Arc::new(Stats::default());

        {
            let map: HashMap<usize, String, _, _> = HashMap::builder()
                .allocator(Counting(stats.clone()))
                .resize_mode(resize_mode)
                .build()
                .unwrap();

            let map = map.pin().unwrap();

            // Force a number of resizes.
            for i in 0..2048 {
                map.insert(i, i.to_string()).unwrap();
            }

            assert_eq!(map.len(), 2048);
            assert_eq!(map.get(&1023), Some(&"1023".to_owned()));

            // Replace, remove, and re-insert entries.
            for i in 0..2048 {
                map.insert(i, (i + 1).to_string()).unwrap();
            }

            for i in (0..2048).step_by(2) {
                map.remove(&i).unwrap();
            }

            for i in (0..2048).step_by(2) {
                map.insert(i, i.to_string()).unwrap();
            }

            assert!(stats.allocated.load(Ordering::Relaxed) > 0);
            assert!(stats.allocations.load(Ordering::Relaxed) > 2048);
        }

        // Every allocation made by the map was freed through the allocator.
        assert_eq!(stats.allocated.load(Ordering::Relaxed), 0);
    }
}

#[test]
fn set_uses_allocator() {
    let stats = Arc::new(Stats::default());

    {
        let set: HashSet<usize, _, _> = HashSet::new_in(Counting(stats.clone())).unwrap();
        let mut set = set.pin().unwrap();

        for i in 0..1024 {
            set.insert(i).unwrap();
        }

        set.retain(|i| i % 2 == 0).unwrap();
        assert_eq!(set.len(), 512);

        assert!(stats.allocations.load(Ordering::Relaxed) > 1024);
    }

    assert_eq!(stats.allocated.load(Ordering::Relaxed), 0);
}

#[test]
fn concurrent_allocator() {
    for resize_mode in [ResizeMode::Blocking, ResizeMode::Incremental(1)] {
        concurrent(resize_mode);
    }
}

// Hammer the map from multiple threads, forcing concurrent resizes.
fn concurrent(resize_mode: ResizeMode) {
    let stats = Arc::new(Stats::default());

    {
        let map: HashMap<usize, usize, _, _> = HashMap::builder()
            .allocator(Counting(stats.clone()))
            .resize_mode(resize_mode)
            .build()
            .unwrap();

        std::thread::scope(|s| {
            for t in 0..4 {
                let map = &map;
                s.spawn(move || {
                    let map = map.pin().unwrap();
                    for i in 0..4096 {
                        map.insert(t * 4096 + i, i).unwrap();
                    }
                    for i in 0..4096 {
                        assert_eq!(map.get(&(t * 4096 + i)), Some(&i));
                    }
                    for i in (0..4096).step_by(3) {
                        map.remove(&(t * 4096 + i)).unwrap();
                    }
                });
            }
        });
    }

    assert_eq!(stats.allocated.load(Ordering::Relaxed), 0);
}

#[test]
fn zero_sized_entries() {
    let stats = Arc::new(Stats::default());

    {
        let set: HashSet<(), _, _> = HashSet::new_in(Counting(stats.clone())).unwrap();
        let set = set.pin().unwrap();

        assert!(set.insert(()).unwrap());
        assert!(!set.insert(()).unwrap());
        assert!(set.contains(&()));
        assert!(set.remove(&()).unwrap());
    }

    assert_eq!(stats.allocated.load(Ordering::Relaxed), 0);
}

#[test]
fn default_allocator_is_global() {
    let map: HashMap<usize, usize> = HashMap::new().unwrap();
    let _: &Global = map.allocator();

    map.pin().unwrap().insert(1, 2).unwrap();
    assert_eq!(map.pin().unwrap().get(&1), Some(&2));
}

// An allocator that can be switched off at runtime.
#[derive(Clone, Debug)]
struct Fallible(Arc<AtomicBool>);

impl Fallible {
    fn new() -> Fallible {
        Fallible(Arc::new(AtomicBool::new(true)))
    }

    // Stop serving allocations.
    fn shut_off(&self) {
        self.0.store(false, Ordering::Release);
    }

    // Resume serving allocations.
    fn turn_on(&self) {
        self.0.store(true, Ordering::Release);
    }
}

unsafe impl Allocator for Fallible {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        match self.0.load(Ordering::Acquire) {
            true => Global.allocate(layout),
            false => Err(AllocError),
        }
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        unsafe { Global.deallocate(ptr, layout) }
    }
}

#[test]
fn allocation_failure_is_reported() {
    let alloc = Fallible::new();

    // The collector allocates eagerly, so construction fails outright.
    alloc.shut_off();
    assert!(HashMap::<usize, usize, _, _>::new_in(alloc.clone()).is_err());

    alloc.turn_on();
    let map: HashMap<usize, usize, _, _> = HashMap::new_in(alloc.clone()).unwrap();
    let guard = map.guard().unwrap();

    map.insert(0, 0, &guard).unwrap();
    assert_eq!(map.get(&0, &guard), Some(&0));

    // With the allocator off, inserting a new entry fails and the map is unchanged.
    alloc.shut_off();
    assert!(map.insert(1, 1, &guard).is_err());
    assert_eq!(map.get(&1, &guard), None);
    assert_eq!(map.len(), 1);

    // Reads are infallible even while allocation is failing.
    assert_eq!(map.get(&0, &guard), Some(&0));
    assert!(map.contains_key(&0, &guard));

    // The map recovers once memory is available again. Note that removing an
    // entry while the allocator is off leaks it, which is covered by
    // `removal_leak_is_counted`.
    alloc.turn_on();
    map.insert(2, 2, &guard).unwrap();
    assert_eq!(map.get(&2, &guard), Some(&2));

    assert_eq!(map.remove(&0, &guard).unwrap(), Some(&0));
    assert_eq!(map.get(&0, &guard), None);
    assert_eq!(map.len(), 1);
}

// This test leaks by design, as the entries it removes cannot be reclaimed once
// the allocator is off. It is compiled out under the leak sanitizer, rather than
// ignored, as the sanitizer job also runs the ignored tests.
#[cfg(not(papaya_lsan))]
#[test]
fn removal_leak_is_counted() {
    let alloc = Fallible::new();

    // A batch size of 1 forces the collector to allocate on every retirement.
    let map: HashMap<usize, usize, _, _> = HashMap::builder()
        .allocator(alloc.clone())
        .collector(
            seize::Collector::new_in(alloc.clone())
                .unwrap()
                .batch_size(1),
        )
        .build()
        .unwrap();

    let guard = map.guard().unwrap();
    for i in 0..64 {
        map.insert(i, i, &guard).unwrap();
    }

    assert_eq!(map.leaked(), 0);

    // Removals still succeed with the allocator off, but cannot be reclaimed.
    alloc.shut_off();
    for i in 0..64 {
        assert_eq!(map.remove(&i, &guard).unwrap(), Some(&i));
    }

    assert_eq!(map.len(), 0);
    assert!(map.leaked() > 0, "expected leaked entries to be counted");

    alloc.turn_on();
}
