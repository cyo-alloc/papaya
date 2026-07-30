use crate::alloc::{AllocError, Allocator, Global};
use crate::raw::utils::MapGuard;
use crate::raw::{self, InsertResult};
use crate::Equivalent;
use seize::{Collector, Guard, LocalGuard, OwnedGuard};

use crate::map::ResizeMode;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hash};
use std::marker::PhantomData;

/// A concurrent hash set.
///
/// Most hash set operations require a [`Guard`](crate::Guard), which can be acquired through
/// [`HashSet::guard`] or using the [`HashSet::pin`] API. See the [crate-level documentation](crate#usage)
/// for details.
pub struct HashSet<K, S = RandomState, A = Global>
where
    A: Allocator + Clone,
{
    raw: raw::HashMap<K, (), S, A>,
}

// Safety: We only ever hand out &K through shared references to the map,
// so normal Send/Sync rules apply. We never expose owned or mutable references
// to keys or values.
unsafe impl<K: Send, S: Send, A: Allocator + Clone + Send> Send for HashSet<K, S, A> {}
unsafe impl<K: Sync, S: Sync, A: Allocator + Clone + Send + Sync> Sync for HashSet<K, S, A> {}

/// A builder for a [`HashSet`].
///
/// # Examples
///
/// ```rust
/// use papaya::{HashSet, ResizeMode};
/// use seize::Collector;
/// use std::collections::hash_map::RandomState;
///
/// let set: HashSet<i32> = HashSet::builder()
///     // Set the initial capacity.
///     .capacity(2048)
///     // Set the hasher.
///     .hasher(RandomState::new())
///     // Set the resize mode.
///     .resize_mode(ResizeMode::Blocking)
///     // Set a custom garbage collector.
///     .collector(Collector::new().unwrap().batch_size(128))
///     // Construct the hash set.
///     .build().unwrap();
/// ```
pub struct HashSetBuilder<K, S = RandomState, A = Global> {
    hasher: S,
    capacity: usize,
    collector: Option<Collector>,
    resize_mode: ResizeMode,
    allocator: A,
    _kv: PhantomData<K>,
}

impl<K, S, A> HashSetBuilder<K, S, A> {
    /// Set the hash builder used to hash keys.
    ///
    /// Warning: `hash_builder` is normally randomly generated, and is designed
    /// to allow HashSets to be resistant to attacks that cause many collisions
    /// and very poor performance. Setting it manually using this function can
    /// expose a DoS attack vector.
    ///
    /// The `hash_builder` passed should implement the [`BuildHasher`] trait for
    /// the HashSet to be useful, see its documentation for details.
    pub fn hasher<S2>(self, hasher: S2) -> HashSetBuilder<K, S2, A> {
        HashSetBuilder {
            hasher,
            capacity: self.capacity,
            collector: self.collector,
            resize_mode: self.resize_mode,
            allocator: self.allocator,
            _kv: PhantomData,
        }
    }

    /// Set the [`Allocator`] used for all allocations made by the set.
    ///
    /// See [`HashMapBuilder::allocator`](crate::HashMapBuilder::allocator) for details.
    pub fn allocator<A2>(self, allocator: A2) -> HashSetBuilder<K, S, A2> {
        HashSetBuilder {
            allocator,
            hasher: self.hasher,
            capacity: self.capacity,
            collector: self.collector,
            resize_mode: self.resize_mode,
            _kv: PhantomData,
        }
    }
}

impl<K, S, A> HashSetBuilder<K, S, A> {
    /// Set the initial capacity of the set.
    ///
    /// The set should be able to hold at least `capacity` elements before resizing.
    /// However, the capacity is an estimate, and the set may prematurely resize due
    /// to poor hash distribution. If `capacity` is 0, the hash set will not allocate.
    pub fn capacity(self, capacity: usize) -> HashSetBuilder<K, S, A> {
        HashSetBuilder {
            capacity,
            hasher: self.hasher,
            collector: self.collector,
            resize_mode: self.resize_mode,
            allocator: self.allocator,
            _kv: PhantomData,
        }
    }

    /// Set the resizing mode of the set. See [`ResizeMode`] for details.
    pub fn resize_mode(self, resize_mode: ResizeMode) -> Self {
        HashSetBuilder {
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
    /// Note that all `Guard` references used to access the set must be produced by
    /// the provided `collector`.
    pub fn collector(self, collector: Collector) -> Self {
        HashSetBuilder {
            collector: Some(collector),
            hasher: self.hasher,
            capacity: self.capacity,
            resize_mode: self.resize_mode,
            allocator: self.allocator,
            _kv: PhantomData,
        }
    }

    /// Construct a [`HashSet`] from the builder, using the configured options.
    ///
    /// # Errors
    ///
    /// Returns an error if the set, or the garbage collector backing it, could
    /// not be allocated.
    pub fn build(self) -> Result<HashSet<K, S, A>, AllocError>
    where
        A: Allocator + Clone + Send + Sync + 'static,
    {
        // Create the collector in the set's allocator, unless one was provided.
        let collector = match self.collector {
            Some(collector) => collector,
            None => Collector::new_in(self.allocator.clone())?,
        };

        Ok(HashSet {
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

impl<K, S, A> fmt::Debug for HashSetBuilder<K, S, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HashSetBuilder")
            .field("capacity", &self.capacity)
            .field("collector", &self.collector)
            .field("resize_mode", &self.resize_mode)
            .finish()
    }
}

impl<K> HashSet<K> {
    /// Creates an empty `HashSet`.
    ///
    /// The hash map is initially created with a capacity of 0, so it will not allocate
    /// until it is first inserted into.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    /// let map: HashSet<&str> = HashSet::new().unwrap();
    /// ```
    pub fn new() -> Result<HashSet<K>, AllocError> {
        HashSet::with_capacity_and_hasher(0, RandomState::new())
    }

    /// Creates an empty `HashSet` with the specified capacity.
    ///
    /// The set should be able to hold at least `capacity` elements before resizing.
    /// However, the capacity is an estimate, and the set may prematurely resize due
    /// to poor hash distribution. If `capacity` is 0, the hash set will not allocate.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    /// let set: HashSet<&str> = HashSet::with_capacity(10).unwrap();
    /// ```
    pub fn with_capacity(capacity: usize) -> Result<HashSet<K>, AllocError> {
        HashSet::with_capacity_and_hasher(capacity, RandomState::new())
    }

    /// Returns a builder for a `HashSet`.
    ///
    /// The builder can be used for more complex configuration, such as using
    /// a custom [`Collector`], or [`ResizeMode`].
    pub fn builder() -> HashSetBuilder<K> {
        HashSetBuilder {
            capacity: 0,
            hasher: RandomState::default(),
            collector: None,
            resize_mode: ResizeMode::default(),
            allocator: Global,
            _kv: PhantomData,
        }
    }
}

impl<K, A> HashSet<K, RandomState, A>
where
    A: Allocator + Clone + Send + Sync + 'static,
{
    /// Creates an empty `HashSet` that will use the given allocator.
    ///
    /// The hash set is initially created with a capacity of 0, so it will not allocate
    /// until it is first inserted into.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::{Global, HashSet};
    /// let set: HashSet<&str, _, _> = HashSet::new_in(Global).unwrap();
    /// ```
    pub fn new_in(allocator: A) -> Result<HashSet<K, RandomState, A>, AllocError> {
        HashSet::with_capacity_and_hasher_in(0, RandomState::new(), allocator)
    }

    /// Creates an empty `HashSet` with the specified capacity, that will use the given
    /// allocator.
    ///
    /// See [`HashSet::with_capacity`] for details.
    pub fn with_capacity_in(
        capacity: usize,
        allocator: A,
    ) -> Result<HashSet<K, RandomState, A>, AllocError> {
        HashSet::with_capacity_and_hasher_in(capacity, RandomState::new(), allocator)
    }
}

/// Note that unlike the inherent constructors, this trait cannot report allocation
/// failure, and so panics if the set cannot be allocated.
impl<K, S, A> Default for HashSet<K, S, A>
where
    S: Default,
    A: Allocator + Clone + Default + Send + Sync + 'static,
{
    fn default() -> Self {
        HashSet::with_hasher_in(S::default(), A::default()).expect("failed to allocate `HashSet`")
    }
}

impl<K, S> HashSet<K, S> {
    /// Creates an empty `HashSet` which will use the given hash builder to hash
    /// keys.
    ///
    /// Warning: `hash_builder` is normally randomly generated, and is designed
    /// to allow HashSets to be resistant to attacks that cause many collisions
    /// and very poor performance. Setting it manually using this function can
    /// expose a DoS attack vector.
    ///
    /// The `hash_builder` passed should implement the [`BuildHasher`] trait for
    /// the HashSet to be useful, see its documentation for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    /// use std::hash::RandomState;
    ///
    /// let s = RandomState::new();
    /// let set = HashSet::with_hasher(s).unwrap();
    /// set.pin().unwrap().insert(1).unwrap();
    /// ```
    pub fn with_hasher(hash_builder: S) -> Result<HashSet<K, S>, AllocError> {
        HashSet::with_capacity_and_hasher(0, hash_builder)
    }

    /// Creates an empty `HashSet` with at least the specified capacity, using
    /// `hash_builder` to hash the keys.
    ///
    /// The set should be able to hold at least `capacity` elements before resizing.
    /// However, the capacity is an estimate, and the set may prematurely resize due
    /// to poor hash distribution. If `capacity` is 0, the hash set will not allocate.
    ///
    /// Warning: `hash_builder` is normally randomly generated, and is designed
    /// to allow HashSets to be resistant to attacks that cause many collisions
    /// and very poor performance. Setting it manually using this function can
    /// expose a DoS attack vector.
    ///
    /// The `hasher` passed should implement the [`BuildHasher`] trait for
    /// the HashSet to be useful, see its documentation for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    /// use std::hash::RandomState;
    ///
    /// let s = RandomState::new();
    /// let set = HashSet::with_capacity_and_hasher(10, s).unwrap();
    /// set.pin().unwrap().insert(1).unwrap();
    /// ```
    pub fn with_capacity_and_hasher(
        capacity: usize,
        hash_builder: S,
    ) -> Result<HashSet<K, S>, AllocError> {
        HashSet::with_capacity_and_hasher_in(capacity, hash_builder, Global)
    }

}

impl<K, S, A> HashSet<K, S, A>
where
    A: Allocator + Clone + Send + Sync + 'static,
{
    /// Creates an empty `HashSet` which will use the given hash builder to hash keys,
    /// allocating in the given allocator.
    ///
    /// See [`HashSet::with_hasher`] for details.
    pub fn with_hasher_in(hash_builder: S, allocator: A) -> Result<HashSet<K, S, A>, AllocError> {
        HashSet::with_capacity_and_hasher_in(0, hash_builder, allocator)
    }

    /// Creates an empty `HashSet` with at least the specified capacity, using
    /// `hash_builder` to hash the keys and `allocator` for all allocations.
    ///
    /// See [`HashSet::with_capacity_and_hasher`] for details.
    pub fn with_capacity_and_hasher_in(
        capacity: usize,
        hash_builder: S,
        allocator: A,
    ) -> Result<HashSet<K, S, A>, AllocError> {
        let collector = Collector::new_in(allocator.clone())?;

        Ok(HashSet {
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

impl<K, S, A> HashSet<K, S, A>
where
    A: Allocator + Clone,
{
    /// Returns the number of entries that were removed from the set but could not
    /// be reclaimed because the garbage collector ran out of memory.
    ///
    /// See [`HashMap::leaked`](crate::HashMap::leaked) for details.
    #[inline]
    pub fn leaked(&self) -> usize {
        self.raw.leaked()
    }

    /// Returns a reference to the allocator used by this set.
    #[inline]
    pub fn allocator(&self) -> &A {
        &self.raw.allocator
    }

    /// Returns a pinned reference to the set.
    ///
    /// The returned reference manages a guard internally, preventing garbage collection
    /// for as long as it is held. See the [crate-level documentation](crate#usage) for details.
    #[inline]
    pub fn pin(&self) -> Result<HashSetRef<'_, K, S, A, LocalGuard<'_>>, AllocError> {
        Ok(HashSetRef {
            guard: self.raw.guard()?,
            set: self,
        })
    }

    /// Returns a pinned reference to the set.
    ///
    /// Unlike [`HashSet::pin`], the returned reference implements `Send` and `Sync`,
    /// allowing it to be held across `.await` points in work-stealing schedulers.
    /// This is especially useful for iterators.
    ///
    /// The returned reference manages a guard internally, preventing garbage collection
    /// for as long as it is held. See the [crate-level documentation](crate#usage) for details.
    #[inline]
    pub fn pin_owned(&self) -> Result<HashSetRef<'_, K, S, A, OwnedGuard<'_>>, AllocError> {
        Ok(HashSetRef {
            guard: self.raw.owned_guard()?,
            set: self,
        })
    }

    /// Returns a guard for use with this set.
    ///
    /// Note that holding on to a guard prevents garbage collection.
    /// See the [crate-level documentation](crate#usage) for details.
    #[inline]
    pub fn guard(&self) -> Result<LocalGuard<'_>, AllocError> {
        self.raw.collector().enter()
    }

    /// Returns an owned guard for use with this set.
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

impl<K, S, A> HashSet<K, S, A>
where
    K: Hash + Eq,
    S: BuildHasher,
    A: Allocator + Clone,
{
    /// Returns the number of entries in the set.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    ///
    /// let set = HashSet::new().unwrap();
    ///
    /// set.pin().unwrap().insert(1).unwrap();
    /// set.pin().unwrap().insert(2).unwrap();
    /// assert!(set.len() == 2);
    /// ```
    #[inline]
    pub fn len(&self) -> usize {
        self.raw.len()
    }

    /// Returns `true` if the set is empty. Otherwise returns `false`.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    ///
    /// let set = HashSet::new().unwrap();
    /// assert!(set.is_empty());
    /// set.pin().unwrap().insert("a").unwrap();
    /// assert!(!set.is_empty());
    /// ```
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` if the set contains a value for the specified key.
    ///
    /// The key may be any borrowed form of the set's key type, but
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
    /// use papaya::HashSet;
    ///
    /// let set = HashSet::new().unwrap();
    /// set.pin().unwrap().insert(1).unwrap();
    /// assert_eq!(set.pin().unwrap().contains(&1), true);
    /// assert_eq!(set.pin().unwrap().contains(&2), false);
    /// ```
    #[inline]
    pub fn contains<Q>(&self, key: &Q, guard: &impl Guard) -> bool
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        self.get(key, self.raw.verify(guard)).is_some()
    }

    /// Returns a reference to the value corresponding to the key.
    ///
    /// The key may be any borrowed form of the set's key type, but
    /// [`Hash`] and [`Eq`] on the borrowed form *must* match those for
    /// the key type.
    ///
    /// [`Eq`]: std::cmp::Eq
    /// [`Hash`]: std::hash::Hash
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    ///
    /// let set = HashSet::new().unwrap();
    /// set.pin().unwrap().insert(1).unwrap();
    /// assert_eq!(set.pin().unwrap().get(&1), Some(&1));
    /// assert_eq!(set.pin().unwrap().get(&2), None);
    /// ```
    #[inline]
    pub fn get<'g, Q>(&self, key: &Q, guard: &'g impl Guard) -> Option<&'g K>
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        match self.raw.get(key, self.raw.verify(guard)) {
            Some((key, _)) => Some(key),
            None => None,
        }
    }

    /// Inserts a value into the set.
    ///
    /// If the set did not have this key present, `true` is returned.
    ///
    /// If the set did have this key present, `false` is returned and the old
    /// value is not updated. This matters for types that can be `==` without
    /// being identical. See the [standard library documentation] for details.
    ///
    /// [standard library documentation]: https://doc.rust-lang.org/std/collections/index.html#insert-and-complex-keys
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    ///
    /// let set = HashSet::new().unwrap();
    /// assert_eq!(set.pin().unwrap().insert(37).unwrap(), true);
    /// assert_eq!(set.pin().unwrap().is_empty(), false);
    ///
    /// set.pin().unwrap().insert(37).unwrap();
    /// assert_eq!(set.pin().unwrap().insert(37).unwrap(), false);
    /// assert_eq!(set.pin().unwrap().get(&37), Some(&37));
    /// ```
    #[inline]
    pub fn insert(&self, key: K, guard: &impl Guard) -> Result<bool, AllocError> {
        match self.raw.insert(key, (), true, self.raw.verify(guard))? {
            InsertResult::Inserted(_) => Ok(true),
            InsertResult::Replaced(_) => Ok(false),
            InsertResult::Error { .. } => unreachable!(),
        }
    }

    /// Removes a key from the set, returning the value at the key if the key
    /// was previously in the set.
    ///
    /// The key may be any borrowed form of the set's key type, but
    /// [`Hash`] and [`Eq`] on the borrowed form *must* match those for
    /// the key type.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    ///
    /// let set = HashSet::new().unwrap();
    /// set.pin().unwrap().insert(1).unwrap();
    /// assert_eq!(set.pin().unwrap().remove(&1).unwrap(), true);
    /// assert_eq!(set.pin().unwrap().remove(&1).unwrap(), false);
    /// ```
    #[inline]
    pub fn remove<Q>(&self, key: &Q, guard: &impl Guard) -> Result<bool, AllocError>
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        match self.raw.remove(key, self.raw.verify(guard))? {
            Some((_, _)) => Ok(true),
            None => Ok(false),
        }
    }

    /// Tries to reserve capacity for `additional` more elements to be inserted
    /// in the `HashSet`.
    ///
    /// After calling this method, the set should be able to hold at least `capacity` elements
    /// before resizing. However, the capacity is an estimate, and the set may prematurely resize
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
    /// use papaya::HashSet;
    ///
    /// let set: HashSet<&str> = HashSet::new().unwrap();
    /// set.pin().unwrap().reserve(10).unwrap();
    /// ```
    #[inline]
    pub fn reserve(&self, additional: usize, guard: &impl Guard) -> Result<(), AllocError> {
        self.raw.reserve(additional, self.raw.verify(guard))
    }

    /// Clears the set, removing all values.
    ///
    /// Note that this method will block until any in-progress resizes are
    /// completed before proceeding. See the [consistency](crate#consistency)
    /// section for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    ///
    /// let set = HashSet::new().unwrap();
    ///
    /// set.pin().unwrap().insert(1).unwrap();
    /// set.pin().unwrap().clear().unwrap();
    /// assert!(set.pin().unwrap().is_empty());
    /// ```
    #[inline]
    pub fn clear(&self, guard: &impl Guard) -> Result<(), AllocError> {
        self.raw.clear(self.raw.verify(guard))
    }

    /// Retains only the elements specified by the predicate.
    ///
    /// In other words, remove all values `v` for which `f(&v)` returns `false`.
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
    /// use papaya::HashSet;
    ///
    /// let set: HashSet<i32> = (0..8).collect();
    /// set.pin().unwrap().retain(|&v| v % 2 == 0).unwrap();
    /// assert_eq!(set.len(), 4);
    /// assert_eq!(set.pin().unwrap().contains(&1), false);
    /// assert_eq!(set.pin().unwrap().contains(&2), true);
    /// ```
    #[inline]
    pub fn retain<F>(&mut self, mut f: F, guard: &impl Guard) -> Result<(), AllocError>
    where
        F: FnMut(&K) -> bool,
    {
        self.raw.retain(|k, _| f(k), self.raw.verify(guard))
    }

    /// An iterator visiting all values in arbitrary order.
    ///
    /// Note that this method will block until any in-progress resizes are
    /// completed before proceeding. See the [consistency](crate#consistency)
    /// section for details.
    ///
    /// # Examples
    ///
    /// ```
    /// use papaya::HashSet;
    ///
    /// let set = HashSet::from([
    ///     "a",
    ///     "b",
    ///     "c"
    /// ]);
    ///
    /// for val in set.pin().unwrap().iter().unwrap() {
    ///     println!("val: {val}");
    /// }
    #[inline]
    pub fn iter<'g, G>(&self, guard: &'g G) -> Result<Iter<'g, K, G>, AllocError>
    where
        G: Guard,
    {
        Ok(Iter {
            raw: self.raw.iter(self.raw.verify(guard))?,
        })
    }
}

impl<K, S, A> PartialEq for HashSet<K, S, A>
where
    K: Hash + Eq,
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
        iter.all(|key| other.get(key, guard2).is_some())
    }
}

impl<K, S, A> Eq for HashSet<K, S, A>
where
    K: Hash + Eq,
    S: BuildHasher,
    A: Allocator + Clone,
{
}

impl<K, S, A> fmt::Debug for HashSet<K, S, A>
where
    K: Hash + Eq + fmt::Debug,
    S: BuildHasher,
    A: Allocator + Clone,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self.guard().expect("failed to allocate");
        f.debug_set()
            .entries(self.iter(&guard).expect("failed to allocate"))
            .finish()
    }
}

impl<K, S, A> Extend<K> for &HashSet<K, S, A>
where
    K: Hash + Eq,
    S: BuildHasher,
    A: Allocator + Clone,
{
    fn extend<T: IntoIterator<Item = K>>(&mut self, iter: T) {
        // from `hashbrown::HashSet::extend`:
        // Keys may be already present or show multiple times in the iterator.
        // Reserve the entire hint lower bound if the set is empty.
        // Otherwise reserve half the hint (rounded up), so the set
        // will only resize twice in the worst case.
        let iter = iter.into_iter();
        let reserve = if self.is_empty() {
            iter.size_hint().0
        } else {
            (iter.size_hint().0 + 1) / 2
        };

        let guard = self.guard().expect("failed to allocate");
        self.reserve(reserve, &guard).expect("failed to allocate");

        for key in iter {
            self.insert(key, &guard).expect("failed to allocate");
        }
    }
}

impl<'a, K, S, A> Extend<&'a K> for &HashSet<K, S, A>
where
    K: Copy + Hash + Eq + 'a,
    S: BuildHasher,
    A: Allocator + Clone,
{
    fn extend<T: IntoIterator<Item = &'a K>>(&mut self, iter: T) {
        self.extend(iter.into_iter().copied());
    }
}

impl<K, const N: usize> From<[K; N]> for HashSet<K, RandomState>
where
    K: Hash + Eq,
{
    fn from(arr: [K; N]) -> Self {
        HashSet::from_iter(arr)
    }
}

impl<K, S, A> FromIterator<K> for HashSet<K, S, A>
where
    K: Hash + Eq,
    S: BuildHasher + Default,
    A: Allocator + Clone + Default + Send + Sync + 'static,
{
    fn from_iter<T: IntoIterator<Item = K>>(iter: T) -> Self {
        let mut iter = iter.into_iter();

        if let Some(key) = iter.next() {
            let (lower, _) = iter.size_hint();
            let set = HashSet::with_capacity_and_hasher_in(
                lower.saturating_add(1),
                S::default(),
                A::default(),
            )
            .expect("failed to allocate `HashSet`");

            // Ideally we could use an unprotected guard here. However, `insert`
            // returns references to values that were replaced and retired, so
            // we need a "real" guard. A `raw_insert` method that strictly returns
            // pointers would fix this.
            {
                let set = set.pin().expect("failed to allocate");
                set.insert(key).expect("failed to allocate");
                for key in iter {
                    set.insert(key).expect("failed to allocate");
                }
            }

            set
        } else {
            Self::default()
        }
    }
}

impl<K, S, A> Clone for HashSet<K, S, A>
where
    K: Clone + Hash + Eq,
    S: BuildHasher + Clone,
    A: Allocator + Clone + Send + Sync + 'static,
{
    /// Note that unlike the inherent constructors, this trait cannot report allocation
    /// failure, and so panics if the set cannot be allocated.
    fn clone(&self) -> HashSet<K, S, A> {
        let other = HashSet::builder()
            .capacity(self.len())
            .hasher(self.raw.hasher.clone())
            .allocator(self.raw.allocator.clone())
            .build()
            .expect("failed to allocate `HashSet`");

        {
            let (guard1, guard2) = (
                &self.guard().expect("failed to allocate"),
                &other.guard().expect("failed to allocate"),
            );

            for key in self.iter(guard1).expect("failed to allocate") {
                other
                    .insert(key.clone(), guard2)
                    .expect("failed to allocate");
            }
        }

        other
    }
}

/// A pinned reference to a [`HashSet`].
///
/// This type is created with [`HashSet::pin`] and can be used to easily access a [`HashSet`]
/// without explicitly managing a guard. See the [crate-level documentation](crate#usage) for details.
pub struct HashSetRef<'set, K, S, A, G>
where
    A: Allocator + Clone,
{
    guard: MapGuard<G>,
    set: &'set HashSet<K, S, A>,
}

impl<'set, K, S, A, G> HashSetRef<'set, K, S, A, G>
where
    K: Hash + Eq,
    S: BuildHasher,
    A: Allocator + Clone,
    G: Guard,
{
    /// Returns a reference to the inner [`HashSet`].
    #[inline]
    pub fn set(&self) -> &'set HashSet<K, S, A> {
        self.set
    }

    /// Returns the number of entries in the set.
    ///
    /// See [`HashSet::len`] for details.
    #[inline]
    pub fn len(&self) -> usize {
        self.set.raw.len()
    }

    /// Returns `true` if the set is empty. Otherwise returns `false`.
    ///
    /// See [`HashSet::is_empty`] for details.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` if the set contains a value for the specified key.
    ///
    /// See [`HashSet::contains`] for details.
    #[inline]
    pub fn contains<Q>(&self, key: &Q) -> bool
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        self.get(key).is_some()
    }

    /// Returns a reference to the value corresponding to the key.
    ///
    /// See [`HashSet::get`] for details.
    #[inline]
    pub fn get<Q>(&self, key: &Q) -> Option<&K>
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        match self.set.raw.get(key, &self.guard) {
            Some((k, _)) => Some(k),
            None => None,
        }
    }

    /// Inserts a key-value pair into the set.
    ///
    /// See [`HashSet::insert`] for details.
    #[inline]
    pub fn insert(&self, key: K) -> Result<bool, AllocError> {
        match self.set.raw.insert(key, (), true, &self.guard)? {
            InsertResult::Inserted(_) => Ok(true),
            InsertResult::Replaced(_) => Ok(false),
            InsertResult::Error { .. } => unreachable!(),
        }
    }

    /// Removes a key from the set, returning the value at the key if the key
    /// was previously in the set.
    ///
    /// See [`HashSet::remove`] for details.
    #[inline]
    pub fn remove<Q>(&self, key: &Q) -> Result<bool, AllocError>
    where
        Q: Equivalent<K> + Hash + ?Sized,
    {
        match self.set.raw.remove(key, &self.guard)? {
            Some((_, _)) => Ok(true),
            None => Ok(false),
        }
    }

    /// Clears the set, removing all values.
    ///
    /// See [`HashSet::clear`] for details.
    #[inline]
    pub fn clear(&self) -> Result<(), AllocError> {
        self.set.raw.clear(&self.guard)
    }

    /// Retains only the elements specified by the predicate.
    ///
    /// See [`HashSet::retain`] for details.
    #[inline]
    pub fn retain<F>(&mut self, mut f: F) -> Result<(), AllocError>
    where
        F: FnMut(&K) -> bool,
    {
        self.set.raw.retain(|k, _| f(k), &self.guard)
    }

    /// Tries to reserve capacity for `additional` more elements to be inserted
    /// in the set.
    ///
    /// See [`HashSet::reserve`] for details.
    #[inline]
    pub fn reserve(&self, additional: usize) -> Result<(), AllocError> {
        self.set.raw.reserve(additional, &self.guard)
    }

    /// An iterator visiting all values in arbitrary order.
    /// The iterator element type is `(&K, &V)`.
    ///
    /// See [`HashSet::iter`] for details.
    #[inline]
    pub fn iter(&self) -> Result<Iter<'_, K, G>, AllocError> {
        Ok(Iter {
            raw: self.set.raw.iter(&self.guard)?,
        })
    }
}

impl<K, S, A, G> fmt::Debug for HashSetRef<'_, K, S, A, G>
where
    K: Hash + Eq + fmt::Debug,
    S: BuildHasher,
    A: Allocator + Clone,
    G: Guard,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set()
            .entries(self.iter().expect("failed to allocate"))
            .finish()
    }
}

impl<'a, K, S, A, G> IntoIterator for &'a HashSetRef<'_, K, S, A, G>
where
    K: Hash + Eq,
    S: BuildHasher,
    A: Allocator + Clone,
    G: Guard,
{
    type Item = &'a K;
    type IntoIter = Iter<'a, K, G>;

    /// Note that this trait cannot report allocation failure, and so panics if
    /// completing an in-progress resize requires an allocation that fails.
    fn into_iter(self) -> Self::IntoIter {
        self.iter().expect("failed to allocate")
    }
}

/// An iterator over a set's entries.
///
/// This struct is created by the [`iter`](HashSet::iter) method on [`HashSet`]. See its documentation for details.
pub struct Iter<'g, K, G> {
    raw: raw::Iter<'g, K, (), MapGuard<G>>,
}

impl<'g, K: 'g, G> Iterator for Iter<'g, K, G>
where
    G: Guard,
{
    type Item = &'g K;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.raw.next().map(|(k, _)| k)
    }
}

impl<K, G> fmt::Debug for Iter<'_, K, G>
where
    K: fmt::Debug,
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
