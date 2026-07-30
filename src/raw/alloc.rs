use std::alloc::Layout;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};
use std::{mem, ptr};

use super::{probe, State};
use crate::alloc::{self, AllocError, Allocator};

use seize::Collector;

// A hash-table laid out in a single allocation.
//
// Note that the `PhantomData<T>` ensures that the hash-table is invariant
// with respect to `T`, as this struct is stored behind an `AtomicPtr`.
#[repr(transparent)]
pub struct RawTable<T>(u8, PhantomData<T>);

// The layout of the table allocation.
#[repr(C)]
struct TableLayout<T> {
    /// A mask to get an index into the table from a hash.
    mask: usize,

    /// The maximum probe limit for this table.
    limit: usize,

    /// State for the table resize.
    state: State<T>,

    /// An array of metadata for each entry.
    meta: [AtomicU8; 0],

    /// An array of entries.
    entries: [AtomicPtr<T>; 0],
}

// Manages a table allocation.
#[repr(C)]
pub struct Table<T> {
    /// A mask to get an index into the table from a hash.
    pub mask: usize,

    /// The maximum probe limit for this table.
    pub limit: usize,

    // The raw table allocation.
    //
    // Invariant: This pointer is initialized and valid for reads and writes.
    pub raw: *mut RawTable<T>,
}

impl<T> Copy for Table<T> {}

impl<T> Clone for Table<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Table<T> {
    // Allocate a table with the provided length in the given allocator.
    //
    // Note that a copy of the allocator is stored in the table allocation, as tables
    // are deallocated by the garbage collector, without access to the map.
    pub fn alloc<A>(len: usize, allocator: &A) -> Result<Table<T>, AllocError>
    where
        A: Allocator + Clone,
    {
        assert!(len.is_power_of_two());

        // Pad the meta table to fulfill the alignment requirement of an entry.
        let len = len.max(mem::align_of::<AtomicPtr<T>>());
        let mask = len - 1;
        let limit = probe::limit(len);

        let (layout, allocator_offset) = Table::<T>::layout::<A>(len)?;

        // Allocate the table, zeroing the entries.
        let ptr = alloc::alloc_zeroed(allocator, layout)?.as_ptr();

        // Safety: We just allocated the pointer and it is valid for the entire layout.
        unsafe {
            // Write the table state.
            ptr.cast::<TableLayout<T>>().write(TableLayout {
                mask,
                limit,
                meta: [],
                entries: [],
                state: State::default(),
            });

            // Write a copy of the allocator.
            ptr.add(allocator_offset)
                .cast::<A>()
                .write(allocator.clone());

            // Initialize the meta table.
            ptr.add(mem::size_of::<TableLayout<T>>())
                .cast::<u8>()
                .write_bytes(super::meta::EMPTY, len);
        }

        Ok(Table {
            mask,
            limit,
            // Invariant: We allocated and initialized the allocation above.
            raw: ptr.cast::<RawTable<T>>(),
        })
    }

    // Creates a `Table` from a raw pointer.
    //
    // # Safety
    //
    // The pointer must either be null, or a valid pointer created with `Table::alloc`.
    #[inline]
    pub unsafe fn from_raw(raw: *mut RawTable<T>) -> Table<T> {
        if raw.is_null() {
            return Table {
                raw,
                mask: 0,
                limit: 0,
            };
        }

        // Safety: The caller guarantees that the pointer is valid.
        let layout = unsafe { &*raw.cast::<TableLayout<T>>() };

        Table {
            raw,
            mask: layout.mask,
            limit: layout.limit,
        }
    }

    // Returns the metadata entry at the given index.
    //
    // # Safety
    //
    // The index must be in-bounds for the length of the table.
    #[inline]
    pub unsafe fn meta(&self, i: usize) -> &AtomicU8 {
        debug_assert!(i < self.len());

        // Safety: The caller guarantees the index is in-bounds.
        unsafe {
            let meta = self.raw.add(mem::size_of::<TableLayout<T>>());
            &*meta.cast::<AtomicU8>().add(i)
        }
    }

    // Returns the entry at the given index.
    //
    // # Safety
    //
    // The index must be in-bounds for the length of the table.
    #[inline]
    pub unsafe fn entry(&self, i: usize) -> &AtomicPtr<T> {
        debug_assert!(i < self.len());

        // Safety: The caller guarantees the index is in-bounds.
        unsafe {
            let meta = self.raw.add(mem::size_of::<TableLayout<T>>());
            let entries = meta.add(self.len()).cast::<AtomicPtr<T>>();
            &*entries.add(i)
        }
    }

    /// Returns the length of the table.
    #[inline]
    pub fn len(&self) -> usize {
        self.mask + 1
    }

    // Returns a reference to the table state.
    #[inline]
    pub fn state(&self) -> &State<T> {
        // Safety: The raw table pointer is always valid for reads and writes.
        unsafe { &(*self.raw.cast::<TableLayout<T>>()).state }
    }

    // Returns a mutable reference to the table state.
    #[inline]
    pub fn state_mut(&mut self) -> &mut State<T> {
        // Safety: The raw table pointer is always valid for reads and writes.
        unsafe { &mut (*self.raw.cast::<TableLayout<T>>()).state }
    }

    // Returns a reference to the allocator this table was allocated in.
    //
    // # Safety
    //
    // `A` must be the allocator type this table was allocated with, and the returned
    // reference may not be used after the table is deallocated.
    #[inline]
    pub unsafe fn allocator<'a, A>(&self) -> &'a A
    where
        A: Allocator,
    {
        // Safety: Guaranteed by the caller.
        let (_, allocator_offset) = unsafe { Table::<T>::allocated_layout::<A>(self.len()) };

        // Safety: The allocator was initialized by `Table::alloc`, and the caller
        // guarantees that the table is still allocated.
        unsafe { &*self.raw.cast::<u8>().add(allocator_offset).cast::<A>() }
    }

    // Returns a pointer to the next table, if it has already been created.
    #[inline]
    pub fn next_table(&self) -> Option<Self> {
        let next = self.state().next.load(Ordering::Acquire);

        if !next.is_null() {
            // Safety: We verified that the pointer is non-null, and the
            // next pointer is otherwise a valid pointer to a table allocation.
            return unsafe { Some(Table::from_raw(next)) };
        }

        None
    }

    // Deallocate the table.
    //
    // # Safety
    //
    // `A` must be the allocator type this table was allocated with. Additionally, the
    // table may not be accessed in any way after this method is called.
    pub unsafe fn dealloc<A>(table: Table<T>)
    where
        A: Allocator,
    {
        // Safety: Guaranteed by the caller.
        let (layout, allocator_offset) = unsafe { Self::allocated_layout::<A>(table.len()) };

        // Safety: The raw table pointer is valid and was allocated with `Table::alloc`.
        // Additionally, the caller guarantees that the allocation will not be accessed
        // after this point.
        unsafe {
            // Take ownership of the allocator stored in the table.
            let allocator = ptr::read(table.raw.cast::<u8>().add(allocator_offset).cast::<A>());

            ptr::drop_in_place(table.raw.cast::<TableLayout<T>>());

            let ptr = ptr::NonNull::new_unchecked(table.raw.cast::<u8>());
            allocator.deallocate(ptr, layout);
        };
    }

    // Returns the non-zero layout for a table allocation, as well as the offset of the
    // allocator stored within it.
    //
    // Returns an error if the layout would overflow `isize::MAX`, in which case no
    // allocator could have satisfied it anyway.
    fn layout<A>(len: usize) -> Result<(Layout, usize), AllocError> {
        let size = mem::size_of::<TableLayout<T>>()
            .checked_add(mem::size_of::<u8>().wrapping_mul(len)) // Metadata table.
            .and_then(|size| size.checked_add(mem::size_of::<AtomicPtr<T>>().checked_mul(len)?)); // Entry pointers.

        let table = size
            .ok_or(AllocError)
            .and_then(|size| {
                Layout::from_size_align(size, mem::align_of::<TableLayout<T>>())
                    .map_err(|_| AllocError)
            })?;

        // Reserve space for a copy of the allocator.
        table.extend(Layout::new::<A>()).map_err(|_| AllocError)
    }

    // Returns the layout of an existing table allocation.
    //
    // # Safety
    //
    // The table must have been allocated with `Table::alloc` in an allocator of type `A`.
    unsafe fn allocated_layout<A>(len: usize) -> (Layout, usize) {
        match Table::<T>::layout::<A>(len) {
            Ok(layout) => layout,
            // The layout was already computed successfully when the table was allocated.
            Err(_) => unreachable!("table was allocated with an invalid layout"),
        }
    }
}

// Allocates uninitialized storage for a `T` in the given allocator, storing a copy
// of the allocator alongside it.
//
// Values are deallocated by the garbage collector, without access to the map,
// so the allocator is stored inline. Note that this is free for zero-sized
// allocators, such as `Global`.
//
// Note that the returned pointer is *uninitialized*, and must be written to before
// it is read or deallocated with `take_value`.
#[inline]
pub fn alloc_uninit_value<T, A>(allocator: &A) -> Result<*mut T, AllocError>
where
    A: Allocator + Clone,
{
    let (layout, allocator_offset) = alloc::layout_with_allocator::<T, A>();
    let ptr = alloc::alloc(allocator, layout)?.as_ptr();

    // Safety: We just allocated the pointer and it is valid for the entire layout.
    unsafe {
        ptr.add(allocator_offset)
            .cast::<A>()
            .write(allocator.clone());
    }

    Ok(ptr.cast::<T>())
}

// Allocates `value` in the given allocator, storing a copy of the allocator
// alongside it.
//
// Note that `value` is dropped if the allocation fails.
#[inline]
pub fn alloc_value<T, A>(value: T, allocator: &A) -> Result<*mut T, AllocError>
where
    A: Allocator + Clone,
{
    let ptr = alloc_uninit_value::<T, A>(allocator)?;

    // Safety: We just allocated the pointer and it is valid for writes.
    unsafe { ptr.write(value) };

    Ok(ptr)
}

// Takes ownership of a value allocated with `alloc_value`, deallocating it.
//
// # Safety
//
// The pointer must have been allocated with `alloc_value` in an allocator of type `A`,
// and may not be accessed after this call.
#[inline]
pub unsafe fn take_value<T, A>(ptr: *mut T) -> T
where
    A: Allocator,
{
    let (layout, allocator_offset) = alloc::layout_with_allocator::<T, A>();

    // Safety: Guaranteed by the caller.
    unsafe {
        let value = ptr::read(ptr);

        // Take ownership of the allocator stored in the allocation.
        let allocator = ptr::read(ptr.cast::<u8>().add(allocator_offset).cast::<A>());

        let ptr = ptr::NonNull::new_unchecked(ptr.cast::<u8>());
        allocator.deallocate(ptr, layout);

        value
    }
}

// Drops and deallocates a value allocated with `alloc_value`.
//
// # Safety
//
// The safety requirements of `take_value` apply.
#[inline]
pub unsafe fn drop_value<T, A>(ptr: *mut T)
where
    A: Allocator,
{
    // Safety: Guaranteed by the caller.
    drop(unsafe { take_value::<T, A>(ptr) })
}

// A `seize` reclaimer for values allocated with `alloc_value`.
//
// # Safety
//
// The safety requirements of `take_value` apply.
pub unsafe fn reclaim_value<T, A>(ptr: *mut T, _collector: &Collector)
where
    A: Allocator,
{
    // Safety: Guaranteed by the caller.
    unsafe { drop_value::<T, A>(ptr) }
}

// Expected sizes are based on 64-bit assumptions
#[cfg(target_pointer_width = "64")]
#[test]
fn layout() {
    use crate::alloc::Global;

    unsafe {
        let table: Table<u8> = Table::alloc(4, &Global).unwrap();
        let table: Table<u8> = Table::from_raw(table.raw);

        // The capacity is padded for pointer alignment.
        assert_eq!(table.mask, 7);
        assert_eq!(table.len(), 8);
        Table::dealloc::<Global>(table);
    }
}
