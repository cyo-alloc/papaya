//! Support for custom memory allocators.
//!
//! Every allocation performed by a [`HashMap`](crate::HashMap) or [`HashSet`](crate::HashSet)
//! goes through an [`Allocator`], which can be configured with
//! [`HashMapBuilder::allocator`](crate::HashMapBuilder::allocator) or one of the `*_in`
//! constructors. The default allocator is [`Global`], which forwards to the global allocator
//! registered with `#[global_allocator]`.
//!
//! [`Allocator`] and [`Global`] are re-exports of `seize::alloc::Allocator` and
//! `seize::alloc::Global`, which are themselves re-exports of the equivalent types from the
//! [`allocator-api2`] crate. Any allocator from the `allocator-api2` ecosystem, such as
//! `bumpalo::Bump`, can be used directly.
//!
//! Note that the allocator is also used by the garbage collector, so *all* memory used by a
//! map, including the memory it uses to track retired entries, comes from it.
//!
//! # Allocation Failure
//!
//! `papaya` never aborts on allocation failure. Operations that may allocate return
//! [`AllocError`], leaving the map unchanged on failure. See the
//! [crate-level documentation](crate#allocation-failure) for details.
//!
//! [`allocator-api2`]: https://docs.rs/allocator-api2

use std::alloc::Layout;
use std::ptr::NonNull;

pub use seize::alloc::{AllocError, Allocator, Global};

// Allocates a block of memory with the given layout.
#[inline]
pub(crate) fn alloc<A>(alloc: &A, layout: Layout) -> Result<NonNull<u8>, AllocError>
where
    A: Allocator,
{
    alloc.allocate(layout).map(NonNull::cast)
}

// Allocates a zeroed block of memory with the given layout.
#[inline]
pub(crate) fn alloc_zeroed<A>(alloc: &A, layout: Layout) -> Result<NonNull<u8>, AllocError>
where
    A: Allocator,
{
    alloc.allocate_zeroed(layout).map(NonNull::cast)
}

// Returns the layout of `T` extended with a trailing copy of the allocator `A`,
// as well as the offset of the allocator within the allocation.
//
// Allocations that outlive the map reference, such as entries that are freed by the
// garbage collector, store a copy of the allocator inline. Note that this is free for
// zero-sized allocators such as `Global`.
//
// Note that this layout is derived entirely from `T` and `A`, both of which are valid
// Rust types, so the extended layout can only overflow if `T` is within `align_of::<A>()`
// bytes of `isize::MAX`, which no allocator could have provided in the first place.
#[inline]
pub(crate) fn layout_with_allocator<T, A>() -> (Layout, usize) {
    // Note that `Layout::extend` pads the offset of the allocator for its alignment.
    match Layout::new::<T>().extend(Layout::new::<A>()) {
        Ok((layout, offset)) => (layout, offset),
        Err(_) => unreachable!("allocation size overflowed `isize::MAX`"),
    }
}
