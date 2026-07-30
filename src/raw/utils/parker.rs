use std::ptr;
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread::{self, Thread};

// A simple thread parker.
//
// This parker is rarely used and relatively naive. Ideally this would just use a futex
// but the hashmap needs to park on tagged pointer state so we would either need mixed-sized
// atomic accesses (https://github.com/rust-lang/unsafe-code-guidelines/issues/345) which are
// questionable, or 64-bit futexes, which are not available on most platforms.
//
// Parked threads are tracked with an intrusive linked list of nodes stored on the stack
// of the parked thread, avoiding any allocation. The parker may be sharded if it is found
// to be a bottleneck.
#[derive(Default)]
pub struct Parker {
    pending: AtomicUsize,
    state: Mutex<State>,
}

// The list of parked threads.
struct State {
    // Invariant: Every node in this list is valid for reads and writes while
    // the lock is held, as parked threads must acquire the lock before returning.
    head: *mut Node,
}

impl Default for State {
    fn default() -> State {
        State {
            head: ptr::null_mut(),
        }
    }
}

// Safety: Nodes are only ever accessed while holding the lock, and remain
// valid for as long as they are linked into the list.
unsafe impl Send for State {}

// A parked thread.
struct Node {
    // The address of the atomic this thread is parked on.
    key: usize,

    // A handle to the parked thread.
    thread: Thread,

    // Whether this node was unparked, and so removed from the list.
    unparked: bool,

    next: *mut Node,
    prev: *mut Node,
}

impl State {
    // Add a node to the list.
    //
    // # Safety
    //
    // The node must be valid for writes, and not already linked into a list.
    unsafe fn push(&mut self, node: *mut Node) {
        // Safety: Guaranteed by the caller.
        unsafe {
            (*node).prev = ptr::null_mut();
            (*node).next = self.head;

            if !self.head.is_null() {
                (*self.head).prev = node;
            }
        }

        self.head = node;
    }

    // Remove a node from the list.
    //
    // # Safety
    //
    // The node must be valid for writes, and linked into this list.
    unsafe fn unlink(&mut self, node: *mut Node) {
        // Safety: Guaranteed by the caller.
        unsafe {
            let (prev, next) = ((*node).prev, (*node).next);

            match prev.is_null() {
                true => self.head = next,
                false => (*prev).next = next,
            }

            if !next.is_null() {
                (*next).prev = prev;
            }
        }
    }
}

impl Parker {
    // Block the current thread until the park condition is false.
    //
    // This method is guaranteed to establish happens-before with the unpark condition
    // before it returns.
    pub fn park<T>(&self, atomic: &impl Atomic<T>, should_park: impl Fn(T) -> bool) {
        let key = atomic as *const _ as usize;

        loop {
            // Announce our thread.
            //
            // This must be done before inserting our thread to prevent
            // incorrect decrements if we are unparked in-between inserting
            // the thread and incrementing the counter.
            //
            // Note that the `SeqCst` store here establishes a total order
            // with the `SeqCst` store that establishes the unpark condition.
            self.pending.fetch_add(1, Ordering::SeqCst);

            // Our node is stored on the stack, and is guaranteed to be removed from
            // the list before this frame is popped.
            let mut node = Node {
                key,
                thread: thread::current(),
                unparked: false,
                next: ptr::null_mut(),
                prev: ptr::null_mut(),
            };

            // Note that the node is only ever accessed through this pointer from
            // now on, as it may be modified by another thread through the list.
            let node: *mut Node = &mut node;

            // Insert our thread into the parker.
            {
                let mut state = self.state.lock().unwrap();

                // Safety: We hold the lock and the node is not linked into any list.
                unsafe { state.push(node) };
            }

            // Check the park condition.
            //
            // Note that `SeqCst` is necessary here to participate in the
            // total order established above.
            if !should_park(atomic.load(Ordering::SeqCst)) {
                // Don't need to park, remove our thread if it wasn't already unparked.
                let parked = {
                    let mut state = self.state.lock().unwrap();

                    // Safety: We hold the lock and the node is linked into the list
                    // unless it was already unparked.
                    unsafe {
                        match (*node).unparked {
                            true => false,
                            false => {
                                state.unlink(node);
                                true
                            }
                        }
                    }
                };

                if parked {
                    self.pending.fetch_sub(1, Ordering::Relaxed);
                }

                return;
            }

            // Park until we are unparked.
            loop {
                thread::park();

                let _state = self.state.lock().unwrap();

                // Safety: We hold the lock, so the node cannot be modified concurrently.
                if unsafe { (*node).unparked } {
                    break;
                }
            }

            // Ensure we were unparked for the correct reason.
            //
            // Establish happens-before with the unpark condition.
            if !should_park(atomic.load(Ordering::Acquire)) {
                return;
            }
        }
    }

    // Unpark all threads waiting on the given atomic.
    //
    // Note that any modifications must be `SeqCst` to be visible to unparked threads.
    pub fn unpark<T>(&self, atomic: &impl Atomic<T>) {
        let key = atomic as *const _ as usize;

        // Fast-path, no one waiting to be unparked.
        //
        // Note that `SeqCst` is necessary here to participate in the
        // total order established between the increment of `self.pending`
        // in `park` and the `SeqCst` store of the unpark condition by
        // the caller.
        if self.pending.load(Ordering::SeqCst) == 0 {
            return;
        }

        // Remove and unpark any threads waiting on the atomic.
        let mut unparked = 0;
        {
            let mut state = self.state.lock().unwrap();
            let mut node = state.head;

            while !node.is_null() {
                // Safety: We hold the lock, so every node in the list is valid.
                unsafe {
                    let next = (*node).next;

                    if (*node).key == key {
                        state.unlink(node);
                        (*node).unparked = true;
                        unparked += 1;

                        // Note that the thread is unparked while the lock is held, as it
                        // cannot return from `park`, invalidating the node, until it
                        // acquires the lock and observes the flag we set above.
                        (*node).thread.unpark();
                    }

                    node = next;
                }
            }
        }

        if unparked > 0 {
            self.pending.fetch_sub(unparked, Ordering::Relaxed);
        }
    }
}

/// A generic atomic variable.
pub trait Atomic<T> {
    /// Load the value using the given ordering.
    fn load(&self, ordering: Ordering) -> T;
}

impl<T> Atomic<*mut T> for AtomicPtr<T> {
    fn load(&self, ordering: Ordering) -> *mut T {
        self.load(ordering)
    }
}

impl Atomic<u8> for AtomicU8 {
    fn load(&self, ordering: Ordering) -> u8 {
        self.load(ordering)
    }
}
