use std::alloc::Layout;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicPtr, Ordering};

use crate::alloc::{self, AllocError, Allocator};

/// A simple lock-free, append-only, stack of pointers.
///
/// This stack is used to defer the reclamation of borrowed entries during
/// an incremental resize, which is relatively rare.
///
/// Alternative, the deletion algorithm could traverse and delete the entry
/// from previous tables to ensure it is unreachable from the root. However,
/// it's not clear whether this is better than an allocation or even lock.
pub struct Stack<T> {
    head: AtomicPtr<Node<T>>,
}

/// A node in the stack.
struct Node<T> {
    value: T,
    next: *mut Node<T>,
}

impl<T> Stack<T> {
    /// Create a new `Stack`.
    pub fn new() -> Self {
        Self {
            head: AtomicPtr::new(ptr::null_mut()),
        }
    }

    /// Add an entry to the stack, allocating the node in the given allocator.
    pub fn push<A>(&self, value: T, allocator: &A) -> Result<(), AllocError>
    where
        A: Allocator,
    {
        let node = alloc::alloc(allocator, Layout::new::<Node<T>>())?.as_ptr() as *mut Node<T>;

        // Safety: We just allocated the node above.
        unsafe {
            node.write(Node {
                value,
                next: ptr::null_mut(),
            })
        }

        loop {
            // Load the head node.
            //
            // `Relaxed` is sufficient here as all reads are through `&mut self`.
            let head = self.head.load(Ordering::Relaxed);

            // Link the node to the stack.
            unsafe { (*node).next = head }

            // Attempt to push the node.
            //
            // `Relaxed` is similarly sufficient here.
            if self
                .head
                .compare_exchange(head, node, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
        }

        Ok(())
    }

    /// Drain all elements from the stack, deallocating the nodes.
    ///
    /// # Safety
    ///
    /// The allocator must be the one all nodes in this stack were allocated in.
    pub unsafe fn drain<A>(&mut self, mut f: impl FnMut(T), allocator: &A)
    where
        A: Allocator,
    {
        let mut head = *self.head.get_mut();

        while !head.is_null() {
            // Safety: We have `&mut self` and the node is non-null. Additionally,
            // the caller guarantees that the node was allocated in `allocator`.
            let (value, next) = unsafe {
                let node = ptr::read(head);

                allocator.deallocate(
                    NonNull::new_unchecked(head.cast::<u8>()),
                    Layout::new::<Node<T>>(),
                );

                (node.value, node.next)
            };

            // Drain the element.
            f(value);

            // Continue iterating over the stack.
            head = next;
        }
    }
}
