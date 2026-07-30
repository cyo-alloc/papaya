use crate::alloc::{AllocError, Allocator, Global};
use crate::raw::utils::MapGuard;
use crate::raw::{self, InsertResult};
use crate::Equivalent;
use seize::{Collector, Guard, LocalGuard, OwnedGuard};

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hash};
use std::marker::PhantomData;

/// A concurrent hash table.
///
/// Most hash table operations require a [`Guard`](crate::Guard), which can be acquired through
/// [`HashMap::guard`] or using the [`HashMap::pin`] API. See the [crate-level documentation](crate#usage)
/// for details.
pub struct HashMap<K, V, S = RandomState, A = Global>
where
    A: Allocator + Clone,
{
    raw: raw::HashMap<K, V, S, A>,
}

// Safety: `HashMap` acts as a single-threaded collection on a single thread.
// References to keys and values cannot outlive the map's lifetime on a given
// thread.
unsafe impl<K, V, S, A> Send for HashMap<K, V, S, A>
where
    K: Send,
    V: Send,
    S: Send,
    A: Allocator + Clone + Send,
{
}

// Safety: We only ever hand out `&{K, V}` through shared references to the map,
// and never `&mut {K, V}` except through synchronized memory reclamation.
//
// However, we require `{K, V}: Send` as keys and values may be removed and dropped
// on a different thread than they were created on through shared access to the
// `HashMap`.
//
// Additionally, `HashMap` owns its `seize::Collector` and never exposes it,
// so multiple threads cannot be involved in reclamation without sharing the
// `HashMap` itself. If this was not true, we would require stricter bounds
// on `HashMap` operations themselves.
//
// Note that the allocator must be `Send` for the same reason as keys and values,
// as a copy of it is stored in every entry allocation, which may be freed on a
// different thread.
unsafe impl<K, V, S, A> Sync for HashMap<K, V, S, A>
where
    K: Send + Sync,
    V: Send + Sync,
    S: Sync,
    A: Allocator + Clone + Send + Sync,
{
}

/// A builder for a [`HashMap`].
///
/// # Examples
///
/// ```rust
/// use papaya::{HashMap, ResizeMode};
/// use seize::Collector;
/// use std::collections::hash_map::RandomState;
///
/// let map: HashMap<i32, i32> = HashMap::builder()
///     // Set the initial capacity.
///     .capacity(2048)
///     // Set the hasher.
///     .hasher(RandomState::new())
///     // Set the resize mode.
///     .resize_mode(ResizeMode::Blocking)
///     // Set a custom garbage collector.
///     .collector(Collector::new().unwrap().batch_size(128))
///     // Construct the hash map.
///     .build().unwrap();
/// ```
pub struct HashMapBuilder<K, V, S = RandomState, A = Global> {
    hasher: S,
    capacity: usize,
    collector: Option<Collector>,
    resize_mode: ResizeMode,
    allocator: A,
    _kv: PhantomData<(K, V)>,
}

impl<K, V, S, A> HashMapBuilder<K, V, S, A> {
    /// Set the hash builder used to hash keys.
    ///
    /// Warning: `hash_builder` is normally randomly generated, and is designed
    /// to allow HashMaps to be resistant to attacks that cause many collisions
    /// and very poor performance. Setting it manually using this function can
    /// expose a DoS attack vector.
    ///
    /// The `hash_builder` passed should implement the [`BuildHasher`] trait for
    /// the HashMap to be useful, see its documentation for details.
    pub fn hasher<S2>(self, hasher: S2) -> HashMapBuilder<K, V, S2, A> {
        HashMapBuilder {
            hasher,
            capacity: self.capacity,
            collector: self.collector,
            resize_mode: self.resize_mode,
            allocator: self.allocator,
            _kv: PhantomData,
        }
    }

    /// Set the [`Allocator`] used for all allocations made by the map.
    ///
    /// Note that a copy of the allocator is stored inline in every entry and table
    /// allocation, as they are freed by the garbage collector without access to the
    /// map. This is free for zero-sized allocators such as [`Global`].
    pub fn allocator<A2>(self, allocator: A2) -> HashMapBuilder<K, V, S, A2> {
        HashMapBuilder {
            allocator,
            hasher: self.hasher,
            capacity: self.capacity,
            collector: self.collector,
            resize_mode: self.resize_mode,
            _kv: PhantomData,
        }
    }
}

impl<K, V, S, A> HashMapBuilder<K, V, S, A> {
    /// Set the initial capacity of the map.
    ///
    /// The table should be able to hold at least `capacity` elements before resizing.
    /// However, the capacity is an estimate, and the table may prematurely resize due
    /// to poor hash distribution. If `capacity` is 0, the hash map will not allocate.
    pub fn capacity(self, capacity: usize) -> HashMapBuilder<K, V, S, A> {
        HashMapBuilder {
            capacity,
            hasher: self.hasher,
            collector: self.collector,
            resize_mode: self.resize_mode,
            allocator: self.allocator,
            _kv: PhantomData,
        }
    }

    /// Set the resizing mode of the map. See [`ResizeMode`] for details.
    pub fn resize_mode(self, resize_mode: ResizeMode) -> Self {
        HashMapBuilder {
            resize_mode,
            hasher: self.hasher,
            capacity: self.capacity,
            collector: self.collector,
            allocator: self.allocator,
            _kv: PhantomData,
        }
    }

    /// Set the [`seize::Collector`] used for garbage collection.
    ///
    /// This method may be useful when you want more control over garbage collection.
    ///
    /// Note that all `Guard` references used to access the map must be produced by
    /// the provided `collector`.
    pub fn collector(self, collector: Collector) -> Self {
        HashMapBuilder {
            collector: Some(collector),
            hasher: self.hasher,
            capacity: self.capacity,
            resize_mode: self.resize_mode,
            allocator: self.allocator,
            _kv: PhantomData,
        }
    }

    /// Construct a [`HashMap`] from the builder, using the configured options.
    ///
    /// # Errors
    ///
    /// Returns an error if the map, or the garbage collector backing it, could
    /// not be allocated.
    pub fn build(self) -> Result<HashMap<K, V, S, A>, AllocError>
    where
        A: Allocator + Clone + Send + Sync + 'static,
    {
        // Create the collector in the map's allocator, unless one was provided.
        let collector = match self.collector {
            Some(collector) => collector,
            None => Collector::new_in(self.allocator.clone())?,
        };

        Ok(HashMap {
            raw: raw::HashMap::new(
                self.capacity,
                self.hasher,
                collector,
                self.resize_mode,
                self.allocator,
            )?,
        })
    }
}

impl<K, V, S, A> fmt::Debug for HashMapBuilder<K, V, S, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HashMapBuilder")
            .field("capacity", &self.capacity)
            .field("collector", &self.collector)
            .field("resize_mode", &self.resize_mode)
            .finish()
    }
}

/// Resize behavior for a [`HashMap`].
///
/// Hash maps must resize when the underlying table becomes full, migrating all key and value pairs
/// to a new table. This type allows you to configure the resizing behavior when passed to
/// [`HashMapBuilder::resize_mode`].
#[derive(Debug)]
pub enum ResizeMode {
    /// Writers copy a constant number of key/value pairs to the new table before making
    /// progress.
    ///
    /// Incremental resizes avoids latency spikes that can occur when insert operations have
    /// to resize a large table. However, they reduce parallelism during the resize and so can reduce
    /// overall throughput. Incremental resizing also means reads or write operations during an
    /// in-progress resize may have to search both the current and new table before succeeding, trading
    /// off median latency during a resize for tail latency.
    ///
    /// This is the default resize mode, with a chunk size of `64`.
    Incremental(usize),
    /// All writes to the map must wait till the resize completes before making progress.
    ///
    /// Blocking resizes tend to be better in terms of throughput, especially in setups with
    /// multiple writers that can perform the resize in parallel. However, they can lead to latency
    /// spikes for insert operations that have to resize large tables.
    ///
    /// If insert latency is not a concern, such as if the keys in your map are stable, enabling blocking
    /// resizes may yield better performance.
    ///
    /// Blocking resizing may also be a better option if you rely heavily on iteration or similar
    /// operations, as they require completing any in-progress resizes for consistency.
    Blocking,
}

impl Default for ResizeMode {
    fn default() -> Self {
        // Incremental resizing is a good default for most workloads as it avoids
        // unexpected latency spikes.
        ResizeMode::Incremental(64)
    }
}

impl<K, V> HashMap<K, V> {
    /// Creates an empty `HashMap`.
    ///
    /// The hash map is initially created with a capacity of 0, so it will not allocate
    /// until it is first inserted into.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    /// let map: HashMap<&str, i32> = HashMap::new().unwrap();
    /// ```
    pub fn new() -> Result<HashMap<K, V>, AllocError> {
        HashMap::with_capacity_and_hasher(0, RandomState::new())
    }

    /// Creates an empty `HashMap` with the specified capacity.
    ///
    /// The table should be able to hold at least `capacity` elements before resizing.
    /// However, the capacity is an estimate, and the table may prematurely resize due
    /// to poor hash distribution. If `capacity` is 0, the hash map will not allocate.
    ///
    /// Note that the `HashMap` may grow and shrink as elements are inserted or removed,
    /// but it is guaranteed to never shrink below the initial capacity.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    /// let map: HashMap<&str, i32> = HashMap::with_capacity(10).unwrap();
    /// ```
    pub fn with_capacity(capacity: usize) -> Result<HashMap<K, V>, AllocError> {
        HashMap::with_capacity_and_hasher(capacity, RandomState::new())
    }

    /// Returns a builder for a `HashMap`.
    ///
    /// The builder can be used for more complex configuration, such as using
    /// a custom [`Collector`], or [`ResizeMode`].
    pub fn builder() -> HashMapBuilder<K, V> {
        HashMapBuilder {
            capacity: 0,
            hasher: RandomState::default(),
            collector: None,
            resize_mode: ResizeMode::default(),
            allocator: Global,
            _kv: PhantomData,
        }
    }
}

impl<K, V, A> HashMap<K, V, RandomState, A>
where
    A: Allocator + Clone + Send + Sync + 'static,
{
    /// Creates an empty `HashMap` that will use the given allocator.
    ///
    /// The hash map is initially created with a capacity of 0, so it will not allocate
    /// until it is first inserted into.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::{Global, HashMap};
    /// let map: HashMap<&str, i32, _, _> = HashMap::new_in(Global).unwrap();
    /// ```
    pub fn new_in(allocator: A) -> Result<HashMap<K, V, RandomState, A>, AllocError> {
        HashMap::with_capacity_and_hasher_in(0, RandomState::new(), allocator)
    }

    /// Creates an empty `HashMap` with the specified capacity, that will use the given
    /// allocator.
    ///
    /// See [`HashMap::with_capacity`] for details.
    pub fn with_capacity_in(
        capacity: usize,
        allocator: A,
    ) -> Result<HashMap<K, V, RandomState, A>, AllocError> {
        HashMap::with_capacity_and_hasher_in(capacity, RandomState::new(), allocator)
    }
}

/// Note that unlike the inherent constructors, this trait cannot report allocation
/// failure, and so panics if the map cannot be allocated.
impl<K, V, S, A> Default for HashMap<K, V, S, A>
where
    S: Default,
    A: Allocator + Clone + Default + Send + Sync + 'static,
{
    fn default() -> Self {
        HashMap::with_hasher_in(S::default(), A::default()).expect("failed to allocate `HashMap`")
    }
}

impl<K, V, S> HashMap<K, V, S> {
    /// Creates an empty `HashMap` which will use the given hash builder to hash
    /// keys.
    ///
    /// Warning: `hash_builder` is normally randomly generated, and is designed
    /// to allow HashMaps to be resistant to attacks that cause many collisions
    /// and very poor performance. Setting it manually using this function can
    /// expose a DoS attack vector.
    ///
    /// The `hash_builder` passed should implement the [`BuildHasher`] trait for
    /// the HashMap to be useful, see its documentation for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    /// use std::hash::RandomState;
    ///
    /// let s = RandomState::new();
    /// let map = HashMap::with_hasher(s).unwrap();
    /// map.pin().unwrap().insert(1, 2).unwrap();
    /// ```
    pub fn with_hasher(hash_builder: S) -> Result<HashMap<K, V, S>, AllocError> {
        HashMap::with_capacity_and_hasher(0, hash_builder)
    }

    /// Creates an empty `HashMap` with at least the specified capacity, using
    /// `hash_builder` to hash the keys.
    ///
    /// The table should be able to hold at least `capacity` elements before resizing.
    /// However, the capacity is an estimate, and the table may prematurely resize due
    /// to poor hash distribution. If `capacity` is 0, the hash map will not allocate.
    ///
    /// Warning: `hash_builder` is normally randomly generated, and is designed
    /// to allow HashMaps to be resistant to attacks that cause many collisions
    /// and very poor performance. Setting it manually using this function can
    /// expose a DoS attack vector.
    ///
    /// The `hasher` passed should implement the [`BuildHasher`] trait for
    /// the HashMap to be useful, see its documentation for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    /// use std::hash::RandomState;
    ///
    /// let s = RandomState::new();
    /// let map = HashMap::with_capacity_and_hasher(10, s).unwrap();
    /// map.pin().unwrap().insert(1, 2).unwrap();
    /// ```
    pub fn with_capacity_and_hasher(
        capacity: usize,
        hash_builder: S,
    ) -> Result<HashMap<K, V, S>, AllocError> {
        HashMap::with_capacity_and_hasher_in(capacity, hash_builder, Global)
    }
}

impl<K, V, S, A> HashMap<K, V, S, A>
where
    A: Allocator + Clone + Send + Sync + 'static,
{
    /// Creates an empty `HashMap` which will use the given hash builder to hash keys,
    /// allocating in the given allocator.
    ///
    /// See [`HashMap::with_hasher`] for details.
    pub fn with_hasher_in(
        hash_builder: S,
        allocator: A,
    ) -> Result<HashMap<K, V, S, A>, AllocError> {
        HashMap::with_capacity_and_hasher_in(0, hash_builder, allocator)
    }

    /// Creates an empty `HashMap` with at least the specified capacity, using
    /// `hash_builder` to hash the keys and `allocator` for all allocations.
    ///
    /// See [`HashMap::with_capacity_and_hasher`] for details.
    pub fn with_capacity_and_hasher_in(
        capacity: usize,
        hash_builder: S,
        allocator: A,
    ) -> Result<HashMap<K, V, S, A>, AllocError> {
        let collector = Collector::new_in(allocator.clone())?;

        Ok(HashMap {
            raw: raw::HashMap::new(
                capacity,
                hash_builder,
                collector,
                ResizeMode::default(),
                allocator,
            )?,
        })
    }
}

impl<K, V, S, A> HashMap<K, V, S, A>
where
    A: Allocator + Clone,
{
    /// Returns a reference to the allocator used by this map.
    #[inline]
    pub fn allocator(&self) -> &A {
        &self.raw.allocator
    }

    /// Returns the number of entries that were removed from the map but could not
    /// be reclaimed because the garbage collector ran out of memory.
    ///
    /// Removing an entry never fails, but reclaiming it requires the collector to
    /// track the retirement, which may allocate. If that allocation fails the entry
    /// is removed from the map as usual, but its memory, and the memory of anything
    /// it owns, is leaked and its destructor never runs.
    ///
    /// This counter is monotonic and only ever increases.
    #[inline]
    pub fn leaked(&self) -> usize {
        self.raw.leaked()
    }

    /// Returns a pinned reference to the map.
    ///
    /// The returned reference manages a guard internally, preventing garbage collection
    /// for as long as it is held. See the [crate-level documentation](crate#usage) for details.
    #[inline]
    pub fn pin(&self) -> Result<HashMapRef<'_, K, V, S, A, LocalGuard<'_>>, AllocError> {
        Ok(HashMapRef {
            guard: self.raw.guard()?,
            map: self,
        })
    }

    /// Returns a pinned reference to the map.
    ///
    /// Unlike [`HashMap::pin`], the returned reference implements `Send` and `Sync`,
    /// allowing it to be held across `.await` points in work-stealing schedulers.
    /// This is especially useful for iterators.
    ///
    /// The returned reference manages a guard internally, preventing garbage collection
    /// for as long as it is held. See the [crate-level documentation](crate#usage) for details.
    #[inline]
    pub fn pin_owned(&self) -> Result<HashMapRef<'_, K, V, S, A, OwnedGuard<'_>>, AllocError> {
        Ok(HashMapRef {
            guard: self.raw.owned_guard()?,
            map: self,
        })
    }

    /// Returns a guard for use with this map.
    ///
    /// Note that holding on to a guard prevents garbage collection.
    /// See the [crate-level documentation](crate#usage) for details.
    #[inline]
    pub fn guard(&self) -> Result<LocalGuard<'_>, AllocError> {
        self.raw.collector().enter()
    }

    /// Returns an owned guard for use with this map.
    ///
    /// Owned guards implement `Send` and `Sync`, allowing them to be held across
    /// `.await` points in work-stealing schedulers. This is especially useful
    /// for iterators.
    ///
    /// Note that holding on to a guard prevents garbage collection.
    /// See the [crate-level documentation](crate#usage) for details.
    #[inline]
    pub fn owned_guard(&self) -> Result<OwnedGuard<'_>, AllocError> {
        self.raw.collector().enter_owned()
    }
}

impl<K, V, S, A> HashMap<K, V, S, A>
where
    K: Hash + Eq,
    S: BuildHasher,
    A: Allocator + Clone,
{
    /// Returns the number of entries in the map.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    ///
    /// map.pin().unwrap().insert(1, "a").unwrap();
    /// map.pin().unwrap().insert(2, "b").unwrap();
    /// assert!(map.len() == 2);
    /// ```
    #[inline]
    pub fn len(&self) -> usize {
        self.raw.len()
    }

    /// Returns `true` if the map is empty. Otherwise returns `false`.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// assert!(map.is_empty());
    /// map.pin().unwrap().insert("a", 1).unwrap();
    /// assert!(!map.is_empty());
    /// ```
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` if the map contains a value for the specified key.
    ///
    /// The key may be any borrowed form of the map's key type, but
    /// [`Hash`] and [`Eq`] on the borrowed form *must* match those for
    /// the key type.
    ///
    /// [`Eq`]: std::cmp::Eq
    /// [`Hash`]: std::hash::Hash
    ///
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// map.pin().unwrap().insert(1, "a").unwrap();
    /// assert_eq!(map.pin().unwrap().contains_key(&1), true);
    /// assert_eq!(map.pin().unwrap().contains_key(&2), false);
    /// ```
    #[inline]
    pub fn contains_key<Q>(&self, key: &Q, guard: &impl Guard) -> bool
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        self.get(key, self.raw.verify(guard)).is_some()
    }

    /// Returns a reference to the value corresponding to the key.
    ///
    /// The key may be any borrowed form of the map's key type, but
    /// [`Hash`] and [`Eq`] on the borrowed form *must* match those for
    /// the key type.
    ///
    /// [`Eq`]: std::cmp::Eq
    /// [`Hash`]: std::hash::Hash
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// map.pin().unwrap().insert(1, "a").unwrap();
    /// assert_eq!(map.pin().unwrap().get(&1), Some(&"a"));
    /// assert_eq!(map.pin().unwrap().get(&2), None);
    /// ```
    #[inline]
    pub fn get<'g, Q>(&self, key: &Q, guard: &'g impl Guard) -> Option<&'g V>
    where
        K: 'g,
        Q: Equivalent<K> + Hash + ?Sized,
    {
        match self.raw.get(key, self.raw.verify(guard)) {
            Some((_, v)) => Some(v),
            None => None,
        }
    }

    /// Returns the key-value pair corresponding to the supplied key.
    ///
    /// The supplied key may be any borrowed form of the map's key type, but
    /// [`Hash`] and [`Eq`] on the borrowed form *must* match those for
    /// the key type.
    ///
    /// [`Eq`]: std::cmp::Eq
    /// [`Hash`]: std::hash::Hash
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// map.pin().unwrap().insert(1, "a").unwrap();
    /// assert_eq!(map.pin().unwrap().get_key_value(&1), Some((&1, &"a")));
    /// assert_eq!(map.pin().unwrap().get_key_value(&2), None);
    /// ```
    #[inline]
    pub fn get_key_value<'g, Q>(&self, key: &Q, guard: &'g impl Guard) -> Option<(&'g K, &'g V)>
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        self.raw.get(key, self.raw.verify(guard))
    }

    /// Inserts a key-value pair into the map.
    ///
    /// If the map did not have this key present, [`None`] is returned.
    ///
    /// If the map did have this key present, the value is updated, and the old
    /// value is returned. The key is not updated, though; this matters for
    /// types that can be `==` without being identical. See the [standard library
    /// documentation] for details.
    ///
    /// [standard library documentation]: https://doc.rust-lang.org/std/collections/index.html#insert-and-complex-keys
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// assert_eq!(map.pin().unwrap().insert(37, "a").unwrap(), None);
    /// assert_eq!(map.pin().unwrap().is_empty(), false);
    ///
    /// map.pin().unwrap().insert(37, "b").unwrap();
    /// assert_eq!(map.pin().unwrap().insert(37, "c").unwrap(), Some(&"b"));
    /// assert_eq!(map.pin().unwrap().get(&37), Some(&"c"));
    /// ```
    #[inline]
    pub fn insert<'g>(
        &self,
        key: K,
        value: V,
        guard: &'g impl Guard,
    ) -> Result<Option<&'g V>, AllocError> {
        match self.raw.insert(key, value, true, self.raw.verify(guard))? {
            InsertResult::Inserted(_) => Ok(None),
            InsertResult::Replaced(value) => Ok(Some(value)),
            InsertResult::Error { .. } => unreachable!(),
        }
    }

    /// Tries to insert a key-value pair into the map, and returns
    /// a reference to the value that was inserted.
    ///
    /// If the map already had this key present, nothing is updated, and
    /// an error containing the existing value is returned.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// let map = map.pin().unwrap();
    ///
    /// assert_eq!(map.try_insert(37, "a").unwrap(), Ok(&"a"));
    ///
    /// let err = map.try_insert(37, "b").unwrap().unwrap_err();
    /// assert_eq!(err.current, &"a");
    /// assert_eq!(err.not_inserted, "b");
    /// ```
    #[inline]
    pub fn try_insert<'g>(
        &self,
        key: K,
        value: V,
        guard: &'g impl Guard,
    ) -> Result<Result<&'g V, OccupiedError<'g, V>>, AllocError> {
        // Safety: Checked the guard above.
        match self.raw.insert(key, value, false, self.raw.verify(guard))? {
            InsertResult::Inserted(value) => Ok(Ok(value)),
            InsertResult::Error {
                current,
                not_inserted,
            } => Ok(Err(OccupiedError {
                current,
                not_inserted,
            })),
            InsertResult::Replaced(_) => unreachable!(),
        }
    }

    /// Tries to insert a key and value computed from a closure into the map,
    /// and returns a reference to the value that was inserted.
    ///
    /// If the map already had this key present, nothing is updated, and
    /// the existing value is returned.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// let map = map.pin().unwrap();
    ///
    /// assert_eq!(map.try_insert_with(37, || "a").unwrap(), Ok(&"a"));
    ///
    /// let current = map.try_insert_with(37, || "b").unwrap().unwrap_err();
    /// assert_eq!(current, &"a");
    /// ```
    #[inline]
    pub fn try_insert_with<'g, F>(
        &self,
        key: K,
        f: F,
        guard: &'g impl Guard,
    ) -> Result<Result<&'g V, &'g V>, AllocError>
    where
        F: FnOnce() -> V,
        K: 'g,
    {
        self.raw.try_insert_with(key, f, self.raw.verify(guard))
    }

    /// Returns a reference to the value corresponding to the key, or inserts a default value.
    ///
    /// If the given key is present, the corresponding value is returned. If it is not present,
    /// the provided `value` is inserted, and a reference to the newly inserted value is returned.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// assert_eq!(map.pin().unwrap().get_or_insert("a", 3).unwrap(), &3);
    /// assert_eq!(map.pin().unwrap().get_or_insert("a", 6).unwrap(), &3);
    /// ```
    #[inline]
    pub fn get_or_insert<'g>(
        &self,
        key: K,
        value: V,
        guard: &'g impl Guard,
    ) -> Result<&'g V, AllocError> {
        // Note that we use `try_insert` instead of `compute` or `get_or_insert_with` here, as it
        // allows us to avoid the closure indirection.
        match self.try_insert(key, value, guard)? {
            Ok(inserted) => Ok(inserted),
            Err(OccupiedError { current, .. }) => Ok(current),
        }
    }

    /// Returns a reference to the value corresponding to the key, or inserts a default value
    /// computed from a closure.
    ///
    /// If the given key is present, the corresponding value is returned. If it is not present,
    /// the value computed from `f` is inserted, and a reference to the newly inserted value is
    /// returned.
    ///
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// assert_eq!(map.pin().unwrap().get_or_insert_with("a", || 3).unwrap(), &3);
    /// assert_eq!(map.pin().unwrap().get_or_insert_with("a", || 6).unwrap(), &3);
    /// ```
    #[inline]
    pub fn get_or_insert_with<'g, F>(
        &self,
        key: K,
        f: F,
        guard: &'g impl Guard,
    ) -> Result<&'g V, AllocError>
    where
        F: FnOnce() -> V,
        K: 'g,
    {
        self.raw.get_or_insert_with(key, f, self.raw.verify(guard))
    }

    /// Updates an existing entry atomically.
    ///
    /// If the value for the specified `key` is present, the new value is computed and stored the
    /// using the provided update function, and the new value is returned. Otherwise, `None`
    /// is returned.
    ///
    ///
    /// The update function is given the current value associated with the given key and returns the
    /// new value to be stored. The operation is applied atomically only if the state of the entry remains
    /// the same, meaning that it is not concurrently modified in any way. If the entry is
    /// modified, the operation is retried with the new entry, similar to a traditional [compare-and-swap](https://en.wikipedia.org/wiki/Compare-and-swap)
    /// operation.
    ///
    /// Note that the `update` function should be pure as it may be called multiple times, and the output
    /// for a given entry may be memoized across retries.
    ///
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// map.pin().unwrap().insert("a", 1).unwrap();
    /// assert_eq!(map.pin().unwrap().get(&"a"), Some(&1));
    ///
    /// map.pin().unwrap().update("a", |v| v + 1).unwrap();
    /// assert_eq!(map.pin().unwrap().get(&"a"), Some(&2));
    /// ```
    #[inline]
    pub fn update<'g, F>(
        &self,
        key: K,
        update: F,
        guard: &'g impl Guard,
    ) -> Result<Option<&'g V>, AllocError>
    where
        F: Fn(&V) -> V,
        K: 'g,
    {
        self.raw.update(key, update, self.raw.verify(guard))
    }

    /// Updates an existing entry or inserts a default value.
    ///
    /// If the value for the specified `key` is present, the new value is computed and stored the
    /// using the provided update function, and the new value is returned. Otherwise, the provided
    /// `value` is inserted into the map, and a reference to the newly inserted value is returned.
    ///
    /// See [`HashMap::update`] for details about how atomic updates are performed.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// assert_eq!(*map.pin().unwrap().update_or_insert("a", |i| i + 1, 0).unwrap(), 0);
    /// assert_eq!(*map.pin().unwrap().update_or_insert("a", |i| i + 1, 0).unwrap(), 1);
    /// ```
    #[inline]
    pub fn update_or_insert<'g, F>(
        &self,
        key: K,
        update: F,
        value: V,
        guard: &'g impl Guard,
    ) -> Result<&'g V, AllocError>
    where
        F: Fn(&V) -> V,
        K: 'g,
    {
        self.update_or_insert_with(key, update, || value, guard)
    }

    /// Updates an existing entry or inserts a default value computed from a closure.
    ///
    /// If the value for the specified `key` is present, the new value is computed and stored the
    /// using the provided update function, and the new value is returned. Otherwise, the value
    /// computed by `f` is inserted into the map, and a reference to the newly inserted value is
    /// returned.
    ///
    /// See [`HashMap::update`] for details about how atomic updates are performed.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// assert_eq!(*map.pin().unwrap().update_or_insert_with("a", |i| i + 1, || 0).unwrap(), 0);
    /// assert_eq!(*map.pin().unwrap().update_or_insert_with("a", |i| i + 1, || 0).unwrap(), 1);
    /// ```
    #[inline]
    pub fn update_or_insert_with<'g, U, F>(
        &self,
        key: K,
        update: U,
        f: F,
        guard: &'g impl Guard,
    ) -> Result<&'g V, AllocError>
    where
        F: FnOnce() -> V,
        U: Fn(&V) -> V,
        K: 'g,
    {
        self.raw
            .update_or_insert_with(key, update, f, self.raw.verify(guard))
    }

    /// Updates an entry with a compare-and-swap (CAS) function.
    ///
    /// This method allows you to perform complex operations on the map atomically. The `compute`
    /// closure is given the current state of the entry and returns the operation that should be
    /// performed. The operation is applied atomically only if the state of the entry remains the same,
    /// meaning it is not concurrently modified in any way.
    ///
    /// Note that the `compute` function should be pure as it may be called multiple times, and
    /// the output for a given entry may be memoized across retries.
    ///
    /// In most cases you can avoid this method and instead use a higher-level atomic operation.
    /// See the [crate-level documentation](crate#atomic-operations) for details.
    ///
    /// # Examples
    ///
    /// ```rust
    /// use papaya::{HashMap, Operation, Compute};
    ///
    /// let map = HashMap::new().unwrap();
    /// let map = map.pin().unwrap();
    ///
    /// let compute = |entry| match entry {
    ///     // Remove the value if it is even.
    ///     Some((_key, value)) if value % 2 == 0 => {
    ///         Operation::Remove
    ///     }
    ///
    ///     // Increment the value if it is odd.
    ///     Some((_key, value)) => {
    ///         Operation::Insert(value + 1)
    ///     }
    ///
    ///     // Do nothing if the key does not exist
    ///     None => Operation::Abort(()),
    /// };
    ///
    /// assert_eq!(map.compute('A', compute).unwrap(), Compute::Aborted(()));
    ///
    /// map.insert('A', 1).unwrap();
    /// assert_eq!(map.compute('A', compute).unwrap(), Compute::Updated {
    ///     old: (&'A', &1),
    ///     new: (&'A', &2),
    /// });
    /// assert_eq!(map.compute('A', compute).unwrap(), Compute::Removed(&'A', &2));
    /// ```
    #[inline]
    pub fn compute<'g, F, T>(
        &self,
        key: K,
        compute: F,
        guard: &'g impl Guard,
    ) -> Result<Compute<'g, K, V, T>, AllocError>
    where
        F: FnMut(Option<(&'g K, &'g V)>) -> Operation<V, T>,
    {
        self.raw.compute(key, compute, self.raw.verify(guard))
    }

    /// Removes a key from the map, returning the value at the key if the key
    /// was previously in the map.
    ///
    /// The key may be any borrowed form of the map's key type, but
    /// [`Hash`] and [`Eq`] on the borrowed form *must* match those for
    /// the key type.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// map.pin().unwrap().insert(1, "a").unwrap();
    /// assert_eq!(map.pin().unwrap().remove(&1).unwrap(), Some(&"a"));
    /// assert_eq!(map.pin().unwrap().remove(&1).unwrap(), None);
    /// ```
    #[inline]
    pub fn remove<'g, Q>(&self, key: &Q, guard: &'g impl Guard) -> Result<Option<&'g V>, AllocError>
    where
        K: 'g,
        Q: Equivalent<K> + Hash + ?Sized,
    {
        match self.raw.remove(key, self.raw.verify(guard))? {
            Some((_, value)) => Ok(Some(value)),
            None => Ok(None),
        }
    }

    /// Removes a key from the map, returning the stored key and value if the
    /// key was previously in the map.
    ///
    /// The key may be any borrowed form of the map's key type, but
    /// [`Hash`] and [`Eq`] on the borrowed form *must* match those for
    /// the key type.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// map.pin().unwrap().insert(1, "a").unwrap();
    /// assert_eq!(map.pin().unwrap().get(&1), Some(&"a"));
    /// assert_eq!(map.pin().unwrap().remove_entry(&1).unwrap(), Some((&1, &"a")));
    /// assert_eq!(map.pin().unwrap().remove(&1).unwrap(), None);
    /// ```
    #[inline]
    pub fn remove_entry<'g, Q>(
        &self,
        key: &Q,
        guard: &'g impl Guard,
    ) -> Result<Option<(&'g K, &'g V)>, AllocError>
    where
        K: 'g,
        Q: Equivalent<K> + Hash + ?Sized,
    {
        self.raw.remove(key, self.raw.verify(guard))
    }

    /// Conditionally removes a key from the map based on the provided closure.
    ///
    /// If the key is found in the map and the closure returns `true` given the key and its value,
    /// the key and value are returned successfully. Note that the returned entry is guaranteed to
    /// be the same entry that the closure returned `true` for. However, the closure returning `true`
    /// does not guarantee that the entry is removed in the presence of concurrent modifications.
    ///
    /// If the key is not found in the map, `Ok(None)` is returned.
    ///
    /// If the closure returns `false`, an error is returned containing the entry provided to the closure.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    /// map.pin().unwrap().insert(1, "a").unwrap();
    ///
    /// assert_eq!(map.pin().unwrap().remove_if(&1, |k, v| *v == "b").unwrap(), Err((&1, &"a")));
    /// assert_eq!(map.pin().unwrap().get(&1), Some(&"a"));
    /// assert_eq!(map.pin().unwrap().remove_if(&1, |k, v| *v == "a").unwrap(), Ok(Some((&1, &"a"))));
    /// assert_eq!(map.pin().unwrap().remove_if(&1, |_, _| true).unwrap(), Ok(None));
    /// ```
    #[inline]
    // The nested `Result` is deliberate: the outer one reports allocation
    // failure, the inner one reports that the entry was not removed.
    #[allow(clippy::type_complexity)]
    pub fn remove_if<'g, Q, F>(
        &self,
        key: &Q,
        should_remove: F,
        guard: &'g impl Guard,
    ) -> Result<Result<Option<(&'g K, &'g V)>, (&'g K, &'g V)>, AllocError>
    where
        Q: Equivalent<K> + Hash + ?Sized,
        F: FnMut(&K, &V) -> bool,
    {
        self.raw
            .remove_if(key, should_remove, self.raw.verify(guard))
    }

    /// Tries to reserve capacity for `additional` more elements to be inserted
    /// in the `HashMap`.
    ///
    /// After calling this method, the table should be able to hold at least `capacity` elements
    /// before resizing. However, the capacity is an estimate, and the table may prematurely resize
    /// due to poor hash distribution. The collection may also reserve more space to avoid frequent
    /// reallocations.
    ///
    /// # Panics
    ///
    /// Panics if the new allocation size overflows `usize`.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map: HashMap<&str, i32> = HashMap::new().unwrap();
    /// map.pin().unwrap().reserve(10).unwrap();
    /// ```
    #[inline]
    pub fn reserve(&self, additional: usize, guard: &impl Guard) -> Result<(), AllocError> {
        self.raw.reserve(additional, self.raw.verify(guard))
    }

    /// Clears the map, removing all key-value pairs.
    ///
    /// Note that this method will block until any in-progress resizes are
    /// completed before proceeding. See the [consistency](crate#consistency)
    /// section for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::new().unwrap();
    ///
    /// map.pin().unwrap().insert(1, "a").unwrap();
    /// map.pin().unwrap().clear().unwrap();
    /// assert!(map.pin().unwrap().is_empty());
    /// ```
    #[inline]
    pub fn clear(&self, guard: &impl Guard) -> Result<(), AllocError> {
        self.raw.clear(self.raw.verify(guard))
    }

    /// Retains only the elements specified by the predicate.
    ///
    /// In other words, remove all pairs `(k, v)` for which `f(&k, &v)` returns `false`.
    /// The elements are visited in unsorted (and unspecified) order.
    ///
    /// Note the function may be called more than once for a given key if its value is
    /// concurrently modified during removal.
    ///
    /// Additionally, this method will block until any in-progress resizes are
    /// completed before proceeding. See the [consistency](crate#consistency)
    /// section for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let mut map: HashMap<i32, i32> = (0..8).map(|x| (x, x * 10)).collect();
    /// map.pin().unwrap().retain(|&k, _| k % 2 == 0).unwrap();
    /// assert_eq!(map.len(), 4);
    /// ```
    #[inline]
    pub fn retain<F>(&self, f: F, guard: &impl Guard) -> Result<(), AllocError>
    where
        F: FnMut(&K, &V) -> bool,
    {
        self.raw.retain(f, self.raw.verify(guard))
    }

    /// An iterator visiting all key-value pairs in arbitrary order.
    /// The iterator element type is `(&K, &V)`.
    ///
    /// Note that this method will block until any in-progress resizes are
    /// completed before proceeding. See the [consistency](crate#consistency)
    /// section for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::from([
    ///     ("a", 1),
    ///     ("b", 2),
    ///     ("c", 3),
    /// ]);
    ///
    /// for (key, val) in map.pin().unwrap().iter().unwrap() {
    ///     println!("key: {key} val: {val}");
    /// }
    #[inline]
    pub fn iter<'g, G>(&self, guard: &'g G) -> Result<Iter<'g, K, V, G>, AllocError>
    where
        G: Guard,
    {
        Ok(Iter {
            raw: self.raw.iter(self.raw.verify(guard))?,
        })
    }

    /// An iterator visiting all keys in arbitrary order.
    /// The iterator element type is `&K`.
    ///
    /// Note that this method will block until any in-progress resizes are
    /// completed before proceeding. See the [consistency](crate#consistency)
    /// section for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::from([
    ///     ("a", 1),
    ///     ("b", 2),
    ///     ("c", 3),
    /// ]);
    ///
    /// for key in map.pin().unwrap().keys().unwrap() {
    ///     println!("{key}");
    /// }
    /// ```
    #[inline]
    pub fn keys<'g, G>(&self, guard: &'g G) -> Result<Keys<'g, K, V, G>, AllocError>
    where
        G: Guard,
    {
        Ok(Keys {
            iter: self.iter(guard)?,
        })
    }

    /// An iterator visiting all values in arbitrary order.
    /// The iterator element type is `&V`.
    ///
    /// Note that this method will block until any in-progress resizes are
    /// completed before proceeding. See the [consistency](crate#consistency)
    /// section for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashMap;
    ///
    /// let map = HashMap::from([
    ///     ("a", 1),
    ///     ("b", 2),
    ///     ("c", 3),
    /// ]);
    ///
    /// for value in map.pin().unwrap().values().unwrap() {
    ///     println!("{value}");
    /// }
    /// ```
    #[inline]
    pub fn values<'g, G>(&self, guard: &'g G) -> Result<Values<'g, K, V, G>, AllocError>
    where
        G: Guard,
    {
        Ok(Values {
            iter: self.iter(guard)?,
        })
    }
}

/// An operation to perform on given entry in a [`HashMap`].
///
/// See [`HashMap::compute`] for details.
#[derive(Debug, PartialEq, Eq)]
pub enum Operation<V, T> {
    /// Insert the given value.
    Insert(V),

    /// Remove the entry from the map.
    Remove,

    /// Abort the operation with the given value.
    Abort(T),
}

/// The result of a [`compute`](HashMap::compute) operation.
///
/// Contains information about the [`Operation`] that was performed.
#[derive(Debug, PartialEq, Eq)]
pub enum Compute<'g, K, V, T> {
    /// The given entry was inserted.
    Inserted(&'g K, &'g V),

    /// The entry was updated.
    Updated {
        /// The entry that was replaced.
        old: (&'g K, &'g V),

        /// The entry that was inserted.
        new: (&'g K, &'g V),
    },

    /// The given entry was removed.
    Removed(&'g K, &'g V),

    /// The operation was aborted with the given value.
    Aborted(T),
}

/// An error returned by [`try_insert`](HashMap::try_insert) when the key already exists.
///
/// Contains the existing value, and the value that was not inserted.
#[derive(Debug, PartialEq, Eq)]
pub struct OccupiedError<'a, V: 'a> {
    /// The value in the map that was already present.
    pub current: &'a V,
    /// The value which was not inserted, because the entry was already occupied.
    pub not_inserted: V,
}

impl<K, V, S, A> PartialEq for HashMap<K, V, S, A>
where
    K: Hash + Eq,
    V: PartialEq,
    S: BuildHasher,
    A: Allocator + Clone,
{
    fn eq(&self, other: &Self) -> bool {
        if self.len() != other.len() {
            return false;
        }

        let (guard1, guard2) = (
            &self.guard().expect("failed to allocate"),
            &other.guard().expect("failed to allocate"),
        );

        let mut iter = self.iter(guard1).expect("failed to allocate");
        iter.all(|(key, value)| other.get(key, guard2).is_some_and(|v| *value == *v))
    }
}

impl<K, V, S, A> Eq for HashMap<K, V, S, A>
where
    K: Hash + Eq,
    V: Eq,
    S: BuildHasher,
    A: Allocator + Clone,
{
}

impl<K, V, S, A> fmt::Debug for HashMap<K, V, S, A>
where
    K: Hash + Eq + fmt::Debug,
    V: fmt::Debug,
    S: BuildHasher,
    A: Allocator + Clone,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.guard().expect("failed to allocate");
        f.debug_map()
            .entries(self.iter(&guard).expect("failed to allocate"))
            .finish()
    }
}

impl<K, V, S, A> Extend<(K, V)> for &HashMap<K, V, S, A>
where
    K: Hash + Eq,
    S: BuildHasher,
    A: Allocator + Clone,
{
    fn extend<T: IntoIterator<Item = (K, V)>>(&mut self, iter: T) {
        // from `hashbrown::HashMap::extend`:
        // Keys may be already present or show multiple times in the iterator.
        // Reserve the entire hint lower bound if the map is empty.
        // Otherwise reserve half the hint (rounded up), so the map
        // will only resize twice in the worst case.
        let iter = iter.into_iter();
        let reserve = if self.is_empty() {
            iter.size_hint().0
        } else {
            (iter.size_hint().0 + 1) / 2
        };

        let guard = self.guard().expect("failed to allocate");
        self.reserve(reserve, &guard).expect("failed to allocate");

        for (key, value) in iter {
            self.insert(key, value, &guard).expect("failed to allocate");
        }
    }
}

impl<'a, K, V, S, A> Extend<(&'a K, &'a V)> for &HashMap<K, V, S, A>
where
    K: Copy + Hash + Eq,
    V: Copy,
    S: BuildHasher,
    A: Allocator + Clone,
{
    fn extend<T: IntoIterator<Item = (&'a K, &'a V)>>(&mut self, iter: T) {
        self.extend(iter.into_iter().map(|(&key, &value)| (key, value)));
    }
}

impl<K, V, const N: usize> From<[(K, V); N]> for HashMap<K, V, RandomState>
where
    K: Hash + Eq,
{
    fn from(arr: [(K, V); N]) -> Self {
        HashMap::from_iter(arr)
    }
}

impl<K, V, S, A> FromIterator<(K, V)> for HashMap<K, V, S, A>
where
    K: Hash + Eq,
    S: BuildHasher + Default,
    A: Allocator + Clone + Default + Send + Sync + 'static,
{
    fn from_iter<T: IntoIterator<Item = (K, V)>>(iter: T) -> Self {
        let mut iter = iter.into_iter();

        if let Some((key, value)) = iter.next() {
            let (lower, _) = iter.size_hint();
            let map = HashMap::with_capacity_and_hasher_in(
                lower.saturating_add(1),
                S::default(),
                A::default(),
            )
            .expect("failed to allocate `HashMap`");

            // Ideally we could use an unprotected guard here. However, `insert`
            // returns references to values that were replaced and retired, so
            // we need a "real" guard. A `raw_insert` method that strictly returns
            // pointers would fix this.
            {
                let map = map.pin().expect("failed to allocate");
                map.insert(key, value).expect("failed to allocate");
                for (key, value) in iter {
                    map.insert(key, value).expect("failed to allocate");
                }
            }

            map
        } else {
            Self::default()
        }
    }
}

impl<K, V, S, A> Clone for HashMap<K, V, S, A>
where
    K: Clone + Hash + Eq,
    V: Clone,
    S: BuildHasher + Clone,
    A: Allocator + Clone + Send + Sync + 'static,
{
    /// Note that unlike the inherent constructors, this trait cannot report allocation
    /// failure, and so panics if the map cannot be allocated.
    fn clone(&self) -> HashMap<K, V, S, A> {
        let other = HashMap::builder()
            .capacity(self.len())
            .hasher(self.raw.hasher.clone())
            .allocator(self.raw.allocator.clone())
            .build()
            .expect("failed to allocate `HashMap`");

        {
            let (guard1, guard2) = (
                &self.guard().expect("failed to allocate"),
                &other.guard().expect("failed to allocate"),
            );

            for (key, value) in self.iter(guard1).expect("failed to allocate") {
                other
                    .insert(key.clone(), value.clone(), guard2)
                    .expect("failed to allocate");
            }
        }

        other
    }
}

/// A pinned reference to a [`HashMap`].
///
/// This type is created with [`HashMap::pin`] and can be used to easily access a [`HashMap`]
/// without explicitly managing a guard. See the [crate-level documentation](crate#usage) for details.
pub struct HashMapRef<'map, K, V, S, A, G>
where
    A: Allocator + Clone,
{
    guard: MapGuard<G>,
    map: &'map HashMap<K, V, S, A>,
}

impl<'map, K, V, S, A, G> HashMapRef<'map, K, V, S, A, G>
where
    K: Hash + Eq,
    S: BuildHasher,
    A: Allocator + Clone,
    G: Guard,
{
    /// Returns a reference to the inner [`HashMap`].
    #[inline]
    pub fn map(&self) -> &'map HashMap<K, V, S, A> {
        self.map
    }

    /// Returns the number of entries in the map.
    ///
    /// See [`HashMap::len`] for details.
    #[inline]
    pub fn len(&self) -> usize {
        self.map.raw.len()
    }

    /// Returns `true` if the map is empty. Otherwise returns `false`.
    ///
    /// See [`HashMap::is_empty`] for details.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` if the map contains a value for the specified key.
    ///
    /// See [`HashMap::contains_key`] for details.
    #[inline]
    pub fn contains_key<Q>(&self, key: &Q) -> bool
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        self.get(key).is_some()
    }

    /// Returns a reference to the value corresponding to the key.
    ///
    /// See [`HashMap::get`] for details.
    #[inline]
    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        match self.map.raw.get(key, &self.guard) {
            Some((_, v)) => Some(v),
            None => None,
        }
    }

    /// Returns the key-value pair corresponding to the supplied key.
    ///
    /// See [`HashMap::get_key_value`] for details.
    #[inline]
    pub fn get_key_value<Q>(&self, key: &Q) -> Option<(&K, &V)>
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        self.map.raw.get(key, &self.guard)
    }

    /// Inserts a key-value pair into the map.
    ///
    /// See [`HashMap::insert`] for details.
    #[inline]
    pub fn insert(&self, key: K, value: V) -> Result<Option<&V>, AllocError> {
        match self.map.raw.insert(key, value, true, &self.guard)? {
            InsertResult::Inserted(_) => Ok(None),
            InsertResult::Replaced(value) => Ok(Some(value)),
            InsertResult::Error { .. } => unreachable!(),
        }
    }

    /// Tries to insert a key-value pair into the map, and returns
    /// a reference to the value that was inserted.
    ///
    /// See [`HashMap::try_insert`] for details.
    #[inline]
    pub fn try_insert(
        &self,
        key: K,
        value: V,
    ) -> Result<Result<&V, OccupiedError<'_, V>>, AllocError> {
        match self.map.raw.insert(key, value, false, &self.guard)? {
            InsertResult::Inserted(value) => Ok(Ok(value)),
            InsertResult::Error {
                current,
                not_inserted,
            } => Ok(Err(OccupiedError {
                current,
                not_inserted,
            })),
            InsertResult::Replaced(_) => unreachable!(),
        }
    }

    /// Tries to insert a key and value computed from a closure into the map,
    /// and returns a reference to the value that was inserted.
    ///
    /// See [`HashMap::try_insert_with`] for details.
    #[inline]
    pub fn try_insert_with<F>(&self, key: K, f: F) -> Result<Result<&V, &V>, AllocError>
    where
        F: FnOnce() -> V,
    {
        self.map.raw.try_insert_with(key, f, &self.guard)
    }

    /// Returns a reference to the value corresponding to the key, or inserts a default value.
    ///
    /// See [`HashMap::get_or_insert`] for details.
    #[inline]
    pub fn get_or_insert(&self, key: K, value: V) -> Result<&V, AllocError> {
        // Note that we use `try_insert` instead of `compute` or `get_or_insert_with` here, as it
        // allows us to avoid the closure indirection.
        match self.try_insert(key, value)? {
            Ok(inserted) => Ok(inserted),
            Err(OccupiedError { current, .. }) => Ok(current),
        }
    }

    /// Returns a reference to the value corresponding to the key, or inserts a default value
    /// computed from a closure.
    ///
    /// See [`HashMap::get_or_insert_with`] for details.
    #[inline]
    pub fn get_or_insert_with<F>(&self, key: K, f: F) -> Result<&V, AllocError>
    where
        F: FnOnce() -> V,
    {
        self.map.raw.get_or_insert_with(key, f, &self.guard)
    }

    /// Updates an existing entry atomically.
    ///
    /// See [`HashMap::update`] for details.
    #[inline]
    pub fn update<F>(&self, key: K, update: F) -> Result<Option<&V>, AllocError>
    where
        F: Fn(&V) -> V,
    {
        self.map.raw.update(key, update, &self.guard)
    }

    /// Updates an existing entry or inserts a default value.
    ///
    /// See [`HashMap::update_or_insert`] for details.
    #[inline]
    pub fn update_or_insert<F>(&self, key: K, update: F, value: V) -> Result<&V, AllocError>
    where
        F: Fn(&V) -> V,
    {
        self.update_or_insert_with(key, update, || value)
    }

    /// Updates an existing entry or inserts a default value computed from a closure.
    ///
    /// See [`HashMap::update_or_insert_with`] for details.
    #[inline]
    pub fn update_or_insert_with<U, F>(&self, key: K, update: U, f: F) -> Result<&V, AllocError>
    where
        F: FnOnce() -> V,
        U: Fn(&V) -> V,
    {
        self.map
            .raw
            .update_or_insert_with(key, update, f, &self.guard)
    }

    // Updates an entry with a compare-and-swap (CAS) function.
    //
    /// See [`HashMap::compute`] for details.
    #[inline]
    pub fn compute<'g, F, T>(
        &'g self,
        key: K,
        compute: F,
    ) -> Result<Compute<'g, K, V, T>, AllocError>
    where
        F: FnMut(Option<(&'g K, &'g V)>) -> Operation<V, T>,
    {
        self.map.raw.compute(key, compute, &self.guard)
    }

    /// Removes a key from the map, returning the value at the key if the key
    /// was previously in the map.
    ///
    /// See [`HashMap::remove`] for details.
    #[inline]
    pub fn remove<Q>(&self, key: &Q) -> Result<Option<&V>, AllocError>
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        match self.map.raw.remove(key, &self.guard)? {
            Some((_, value)) => Ok(Some(value)),
            None => Ok(None),
        }
    }

    /// Removes a key from the map, returning the stored key and value if the
    /// key was previously in the map.
    ///
    /// See [`HashMap::remove_entry`] for details.
    #[inline]
    pub fn remove_entry<Q>(&self, key: &Q) -> Result<Option<(&K, &V)>, AllocError>
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        self.map.raw.remove(key, &self.guard)
    }

    /// Conditionally removes a key from the map based on the provided closure.
    ///
    /// See [`HashMap::remove_if`] for details.
    #[inline]
    #[allow(clippy::type_complexity)]
    pub fn remove_if<Q, F>(
        &self,
        key: &Q,
        should_remove: F,
    ) -> Result<Result<Option<(&K, &V)>, (&K, &V)>, AllocError>
    where
        Q: Equivalent<K> + Hash + ?Sized,
        F: FnMut(&K, &V) -> bool,
    {
        self.map.raw.remove_if(key, should_remove, &self.guard)
    }

    /// Clears the map, removing all key-value pairs.
    ///
    /// See [`HashMap::clear`] for details.
    #[inline]
    pub fn clear(&self) -> Result<(), AllocError> {
        self.map.raw.clear(&self.guard)
    }

    /// Retains only the elements specified by the predicate.
    ///
    /// See [`HashMap::retain`] for details.
    #[inline]
    pub fn retain<F>(&self, f: F) -> Result<(), AllocError>
    where
        F: FnMut(&K, &V) -> bool,
    {
        self.map.raw.retain(f, &self.guard)
    }

    /// Tries to reserve capacity for `additional` more elements to be inserted
    /// in the map.
    ///
    /// See [`HashMap::reserve`] for details.
    #[inline]
    pub fn reserve(&self, additional: usize) -> Result<(), AllocError> {
        self.map.raw.reserve(additional, &self.guard)
    }

    /// An iterator visiting all key-value pairs in arbitrary order.
    /// The iterator element type is `(&K, &V)`.
    ///
    /// See [`HashMap::iter`] for details.
    #[inline]
    pub fn iter(&self) -> Result<Iter<'_, K, V, G>, AllocError> {
        Ok(Iter {
            raw: self.map.raw.iter(&self.guard)?,
        })
    }

    /// An iterator visiting all keys in arbitrary order.
    /// The iterator element type is `&K`.
    ///
    /// See [`HashMap::keys`] for details.
    #[inline]
    pub fn keys(&self) -> Result<Keys<'_, K, V, G>, AllocError> {
        Ok(Keys { iter: self.iter()? })
    }

    /// An iterator visiting all values in arbitrary order.
    /// The iterator element type is `&V`.
    ///
    /// See [`HashMap::values`] for details.
    #[inline]
    pub fn values(&self) -> Result<Values<'_, K, V, G>, AllocError> {
        Ok(Values { iter: self.iter()? })
    }
}

impl<K, V, S, A, G> fmt::Debug for HashMapRef<'_, K, V, S, A, G>
where
    K: Hash + Eq + fmt::Debug,
    V: fmt::Debug,
    S: BuildHasher,
    A: Allocator + Clone,
    G: Guard,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.iter().expect("failed to allocate"))
            .finish()
    }
}

impl<'a, K, V, S, A, G> IntoIterator for &'a HashMapRef<'_, K, V, S, A, G>
where
    K: Hash + Eq,
    S: BuildHasher,
    A: Allocator + Clone,
    G: Guard,
{
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V, G>;

    /// Note that this trait cannot report allocation failure, and so panics if
    /// completing an in-progress resize requires an allocation that fails.
    fn into_iter(self) -> Self::IntoIter {
        self.iter().expect("failed to allocate")
    }
}

/// An iterator over a map's entries.
///
/// This struct is created by the [`iter`](HashMap::iter) method on [`HashMap`]. See its documentation for details.
pub struct Iter<'g, K, V, G> {
    raw: raw::Iter<'g, K, V, MapGuard<G>>,
}

impl<'g, K: 'g, V: 'g, G> Iterator for Iter<'g, K, V, G>
where
    G: Guard,
{
    type Item = (&'g K, &'g V);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.raw.next()
    }
}

impl<K, V, G> fmt::Debug for Iter<'_, K, V, G>
where
    K: fmt::Debug,
    V: fmt::Debug,
    G: Guard,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(Iter {
                raw: self.raw.clone(),
            })
            .finish()
    }
}

/// An iterator over a map's keys.
///
/// This struct is created by the [`keys`](HashMap::keys) method on [`HashMap`]. See its documentation for details.
pub struct Keys<'g, K, V, G> {
    iter: Iter<'g, K, V, G>,
}

impl<'g, K: 'g, V: 'g, G> Iterator for Keys<'g, K, V, G>
where
    G: Guard,
{
    type Item = &'g K;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let (key, _) = self.iter.next()?;
        Some(key)
    }
}

impl<K, V, G> fmt::Debug for Keys<'_, K, V, G>
where
    K: fmt::Debug,
    V: fmt::Debug,
    G: Guard,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Keys").field(&self.iter).finish()
    }
}

/// An iterator over a map's values.
///
/// This struct is created by the [`values`](HashMap::values) method on [`HashMap`]. See its documentation for details.
pub struct Values<'g, K, V, G> {
    iter: Iter<'g, K, V, G>,
}

impl<'g, K: 'g, V: 'g, G> Iterator for Values<'g, K, V, G>
where
    G: Guard,
{
    type Item = &'g V;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let (_, value) = self.iter.next()?;
        Some(value)
    }
}

impl<K, V, G> fmt::Debug for Values<'_, K, V, G>
where
    K: fmt::Debug,
    V: fmt::Debug,
    G: Guard,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Values").field(&self.iter).finish()
    }
}
