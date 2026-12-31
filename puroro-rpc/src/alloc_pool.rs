//! Per-RPC request allocator providers and reusable arena pools.
//!
//! [`RequestAllocProvider`] lets [`crate::Server`] check out an exclusive
//! allocator lease for each inbound RPC and release it (resetting and returning
//! an arena to a pool) as soon as the RPC future completes, errors, or is
//! dropped.
//!
//! [`LocalArenaPool`] is a single-threaded (`RefCell`-backed) pool suitable for
//! `!Send` arenas and `h2::serve_connection*` / `h2::serve_io*`. [`ArenaPool`]
//! is a thread-safe (`Mutex`-backed) pool suitable for multi-threaded
//! `h2::serve*` / `h2::serve_listener*` when the arena type and callbacks are
//! `Send` / `Sync`.

use ::allocator_api2::alloc::{Allocator, Global};
use ::core::fmt;
use ::core::hash::{Hash, Hasher};
use ::core::marker::PhantomData;
use ::core::mem;
use ::std::boxed::Box;
use ::std::cell::RefCell;
use ::std::rc::Rc;
use ::std::sync::{Arc, Mutex, TryLockError};
use ::std::vec::Vec;

/// Default maximum number of idle arenas retained by [`LocalArenaPool`] and
/// [`ArenaPool`].
pub const DEFAULT_MAX_RETAINED_ARENAS: usize = 64;

/// Lifetime-indexed family of request allocators (`'rpc -> Alloc<'rpc>`).
///
/// Decoupled from [`RequestAllocProvider`] so non-`'static` providers (such as
/// `&LocalArenaPool<Bump>` or pools with local closures) still allow
/// `for<'rpc> T: Service<F::Alloc<'rpc>>`. Because this trait requires
/// `'static`, pooled arena types used with [`BorrowedAlloc<T>`] must also be
/// `'static`. Note that [`crate::codegen::DynScopedService::handles_path`] invokes
/// `<T as Service<F::Alloc<'static>>>::handles_path` without acquiring a lease.
pub trait RequestAllocFamily: 'static {
    /// Request allocator type for one RPC lifetime `'rpc`.
    type Alloc<'rpc>: Allocator + Clone + 'rpc;
}

/// [`RequestAllocFamily`] producing `&'rpc T` for any `'static` arena `T`
/// whose shared reference implements [`Allocator`].
pub struct BorrowedAlloc<T>(PhantomData<fn() -> T>);

impl<T> Clone for BorrowedAlloc<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for BorrowedAlloc<T> {}

impl<T> Default for BorrowedAlloc<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<T> PartialEq for BorrowedAlloc<T> {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl<T> Eq for BorrowedAlloc<T> {}

impl<T> Hash for BorrowedAlloc<T> {
    fn hash<H: Hasher>(&self, _state: &mut H) {}
}

impl<T> fmt::Debug for BorrowedAlloc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BorrowedAlloc").finish()
    }
}

impl<T> RequestAllocFamily for BorrowedAlloc<T>
where
    T: 'static,
    for<'rpc> &'rpc T: Allocator,
{
    type Alloc<'rpc> = &'rpc T;
}

impl RequestAllocFamily for Global {
    type Alloc<'rpc> = Global;
}

/// Supplies an exclusive per-RPC request allocator lease for each inbound RPC.
///
/// The lease is held for the lifetime of a single [`crate::codegen::Service::call`]
/// future and dropped strictly after that future is dropped, ensuring all
/// request and response messages allocated from the lease are gone before the
/// underlying arena is reset or recycled.
pub trait RequestAllocProvider {
    /// `'static` lifetime-indexed allocator family produced by this provider.
    type Family: RequestAllocFamily;

    /// RAII lease held for the duration of a single RPC dispatch.
    type Lease<'a>
    where
        Self: 'a;

    /// Acquires a request-allocator lease for one inbound RPC.
    fn acquire(&self) -> Self::Lease<'_>;

    /// Borrows the per-RPC allocator from an active lease.
    fn allocator<'a, 'rpc>(
        lease: &'rpc Self::Lease<'a>,
    ) -> <Self::Family as RequestAllocFamily>::Alloc<'rpc>
    where
        Self: 'a,
        'a: 'rpc;
}

impl RequestAllocProvider for Global {
    type Family = Global;
    type Lease<'a> = ();

    fn acquire(&self) -> Self::Lease<'_> {}

    fn allocator<'a, 'rpc>(
        _lease: &'rpc Self::Lease<'a>,
    ) -> <Self::Family as RequestAllocFamily>::Alloc<'rpc>
    where
        Self: 'a,
        'a: 'rpc,
    {
        Global
    }
}

impl<P> RequestAllocProvider for &P
where
    P: RequestAllocProvider + ?Sized,
{
    type Family = P::Family;
    type Lease<'a>
        = P::Lease<'a>
    where
        Self: 'a;

    fn acquire(&self) -> Self::Lease<'_> {
        let inner: &P = self;
        inner.acquire()
    }

    fn allocator<'a, 'rpc>(
        lease: &'rpc Self::Lease<'a>,
    ) -> <Self::Family as RequestAllocFamily>::Alloc<'rpc>
    where
        Self: 'a,
        'a: 'rpc,
    {
        P::allocator(lease)
    }
}

impl<P> RequestAllocProvider for Box<P>
where
    P: RequestAllocProvider + ?Sized,
{
    type Family = P::Family;
    type Lease<'a>
        = P::Lease<'a>
    where
        Self: 'a;

    fn acquire(&self) -> Self::Lease<'_> {
        let inner: &P = self;
        inner.acquire()
    }

    fn allocator<'a, 'rpc>(
        lease: &'rpc Self::Lease<'a>,
    ) -> <Self::Family as RequestAllocFamily>::Alloc<'rpc>
    where
        Self: 'a,
        'a: 'rpc,
    {
        P::allocator(lease)
    }
}

impl<P> RequestAllocProvider for Rc<P>
where
    P: RequestAllocProvider + ?Sized,
{
    type Family = P::Family;
    type Lease<'a>
        = P::Lease<'a>
    where
        Self: 'a;

    fn acquire(&self) -> Self::Lease<'_> {
        let inner: &P = self;
        inner.acquire()
    }

    fn allocator<'a, 'rpc>(
        lease: &'rpc Self::Lease<'a>,
    ) -> <Self::Family as RequestAllocFamily>::Alloc<'rpc>
    where
        Self: 'a,
        'a: 'rpc,
    {
        P::allocator(lease)
    }
}

impl<P> RequestAllocProvider for Arc<P>
where
    P: RequestAllocProvider + ?Sized,
{
    type Family = P::Family;
    type Lease<'a>
        = P::Lease<'a>
    where
        Self: 'a;

    fn acquire(&self) -> Self::Lease<'_> {
        let inner: &P = self;
        inner.acquire()
    }

    fn allocator<'a, 'rpc>(
        lease: &'rpc Self::Lease<'a>,
    ) -> <Self::Family as RequestAllocFamily>::Alloc<'rpc>
    where
        Self: 'a,
        'a: 'rpc,
    {
        P::allocator(lease)
    }
}

/// Single-threaded (`RefCell`-backed) pool of reusable arenas.
///
/// Each RPC checks out an exclusive arena via [`LocalArenaLease`]. When the
/// lease drops, the `reset` callback runs and the arena is returned to the idle
/// list (up to `max_retained`; set to `0` to drop every arena without resetting
/// or pooling). When `max_retained > 0`, `reset` also runs if the idle list is
/// already full before the excess arena is dropped.
///
/// # Memory retention and panic contract
///
/// - **High-water mark:** Allocators such as `bumpalo::Bump::reset()` retain
///   their largest allocated chunk. A single oversized RPC can leave that chunk
///   cached inside up to `max_retained` idle arenas. To cap retained bytes,
///   replace oversized arenas inside `reset` (e.g., check
///   `allocated_bytes_including_metadata()` and assign a fresh `Bump::new()`
///   when above a threshold).
/// - **No panics in `reset`:** `reset` runs inside `Drop`. If an RPC handler
///   is already unwinding from a panic and `reset` panics too, Rust aborts the
///   process.
pub struct LocalArenaPool<T, Init = fn() -> T, Reset = fn(&mut T)> {
    idle: RefCell<Vec<T>>,
    init: Init,
    reset: Reset,
    max_retained: usize,
}

impl<T, Init, Reset> LocalArenaPool<T, Init, Reset>
where
    Init: Fn() -> T,
    Reset: Fn(&mut T),
{
    /// Creates a new pool with [`DEFAULT_MAX_RETAINED_ARENAS`].
    ///
    /// `reset` runs inside [`LocalArenaLease`]'s `Drop` implementation and
    /// must not panic (panicking while already unwinding aborts the process).
    pub fn new(init: Init, reset: Reset) -> Self {
        Self {
            idle: RefCell::new(Vec::new()),
            init,
            reset,
            max_retained: DEFAULT_MAX_RETAINED_ARENAS,
        }
    }
}

impl<T, Init, Reset> LocalArenaPool<T, Init, Reset> {
    /// Sets the maximum number of idle arenas retained by this pool,
    /// truncating any currently idle arenas beyond `max_retained`.
    pub fn with_max_retained(mut self, max_retained: usize) -> Self {
        self.max_retained = max_retained;
        self.idle.get_mut().truncate(max_retained);
        self
    }

    /// Returns the maximum number of idle arenas retained by this pool.
    pub fn max_retained(&self) -> usize {
        self.max_retained
    }

    /// Returns the number of idle arenas currently cached in this pool.
    pub fn idle_len(&self) -> usize {
        self.idle.borrow().len()
    }

    /// Drops all idle arenas currently cached in this pool.
    ///
    /// Takes ownership of the idle buffer before dropping its elements so
    /// arena destructors never run while the `RefCell` borrow is active.
    pub fn clear_idle(&self) {
        let dropped = mem::take(&mut *self.idle.borrow_mut());
        drop(dropped);
    }
}

impl<T, Init, Reset> fmt::Debug for LocalArenaPool<T, Init, Reset> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("LocalArenaPool");
        match self.idle.try_borrow() {
            Ok(idle) => {
                s.field("idle_len", &idle.len());
            }
            Err(_) => {
                s.field("idle_len", &"<borrowed>");
            }
        }
        s.field("max_retained", &self.max_retained).finish()
    }
}

/// RAII lease for an arena checked out from [`LocalArenaPool`].
pub struct LocalArenaLease<'a, T, Init = fn() -> T, Reset = fn(&mut T)>
where
    Reset: Fn(&mut T),
{
    pool: &'a LocalArenaPool<T, Init, Reset>,
    arena: Option<T>,
}

impl<T, Init, Reset> LocalArenaLease<'_, T, Init, Reset>
where
    Reset: Fn(&mut T),
{
    /// Returns a shared reference to the leased arena.
    pub fn allocator(&self) -> &T {
        self.arena
            .as_ref()
            .expect("arena present while lease is alive")
    }
}

impl<T, Init, Reset> fmt::Debug for LocalArenaLease<'_, T, Init, Reset>
where
    T: fmt::Debug,
    Reset: Fn(&mut T),
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalArenaLease")
            .field("arena", &self.arena)
            .finish()
    }
}

impl<T, Init, Reset> Drop for LocalArenaLease<'_, T, Init, Reset>
where
    Reset: Fn(&mut T),
{
    fn drop(&mut self) {
        let Some(mut arena) = self.arena.take() else {
            return;
        };
        if self.pool.max_retained == 0 {
            return;
        }
        // Reset before borrowing `idle` so a panicking `reset` drops the arena
        // cleanly instead of returning a half-reset instance to the pool.
        (self.pool.reset)(&mut arena);
        if let Ok(mut idle) = self.pool.idle.try_borrow_mut()
            && idle.len() < self.pool.max_retained
        {
            idle.push(arena);
        }
    }
}

impl<T, Init, Reset> RequestAllocProvider for LocalArenaPool<T, Init, Reset>
where
    T: 'static,
    for<'rpc> &'rpc T: Allocator,
    Init: Fn() -> T,
    Reset: Fn(&mut T),
{
    type Family = BorrowedAlloc<T>;
    type Lease<'a>
        = LocalArenaLease<'a, T, Init, Reset>
    where
        Self: 'a;

    fn acquire(&self) -> Self::Lease<'_> {
        let maybe_arena = if self.max_retained == 0 {
            None
        } else {
            self.idle.borrow_mut().pop()
        };
        let arena = maybe_arena.unwrap_or_else(&self.init);
        LocalArenaLease {
            pool: self,
            arena: Some(arena),
        }
    }

    fn allocator<'a, 'rpc>(
        lease: &'rpc Self::Lease<'a>,
    ) -> <Self::Family as RequestAllocFamily>::Alloc<'rpc>
    where
        Self: 'a,
        'a: 'rpc,
    {
        lease.allocator()
    }
}

/// Thread-safe (`Mutex`-backed) pool of reusable arenas.
///
/// Auto-implements `Send + Sync` when `T: Send`, `Init: Send + Sync`, and
/// `Reset: Send + Sync`, allowing use with multi-threaded `h2::serve`.
///
/// Each RPC checks out an exclusive arena via [`ArenaLease`]. When the lease
/// drops, the `reset` callback runs outside the lock and the arena is returned
/// to the idle list (up to `max_retained`; set to `0` to drop every arena
/// without resetting or pooling). When `max_retained > 0`, `reset` also runs
/// if the idle list is already full before the excess arena is dropped.
///
/// # Memory retention, poison recovery, and panic contract
///
/// - **High-water mark:** Allocators such as `bumpalo::Bump::reset()` retain
///   their largest allocated chunk. A single oversized RPC can leave that chunk
///   cached inside up to `max_retained` idle arenas. To cap retained bytes,
///   replace oversized arenas inside `reset` (e.g., check
///   `allocated_bytes_including_metadata()` and assign a fresh `Bump::new()`
///   when above a threshold).
/// - **No panics in `reset`:** `reset` runs inside `Drop`. If an RPC handler
///   is already unwinding from a panic and `reset` panics too, Rust aborts the
///   process.
/// - **Mutex poison handling:** The idle vector only stores already-reset
///   arenas, so all operations consistently recover from a poisoned mutex via
///   `into_inner()`.
pub struct ArenaPool<T, Init = fn() -> T, Reset = fn(&mut T)> {
    idle: Mutex<Vec<T>>,
    init: Init,
    reset: Reset,
    max_retained: usize,
}

impl<T, Init, Reset> ArenaPool<T, Init, Reset>
where
    Init: Fn() -> T,
    Reset: Fn(&mut T),
{
    /// Creates a new pool with [`DEFAULT_MAX_RETAINED_ARENAS`].
    ///
    /// `reset` runs inside [`ArenaLease`]'s `Drop` implementation and must not
    /// panic (panicking while already unwinding aborts the process).
    pub fn new(init: Init, reset: Reset) -> Self {
        Self {
            idle: Mutex::new(Vec::new()),
            init,
            reset,
            max_retained: DEFAULT_MAX_RETAINED_ARENAS,
        }
    }
}

impl<T, Init, Reset> ArenaPool<T, Init, Reset> {
    /// Sets the maximum number of idle arenas retained by this pool,
    /// truncating any currently idle arenas beyond `max_retained`.
    pub fn with_max_retained(mut self, max_retained: usize) -> Self {
        self.max_retained = max_retained;
        self.idle
            .get_mut()
            .unwrap_or_else(|poison| poison.into_inner())
            .truncate(max_retained);
        self
    }

    /// Returns the maximum number of idle arenas retained by this pool.
    pub fn max_retained(&self) -> usize {
        self.max_retained
    }

    /// Returns the number of idle arenas currently cached in this pool.
    pub fn idle_len(&self) -> usize {
        self.idle
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .len()
    }

    /// Drops all idle arenas currently cached in this pool.
    ///
    /// Takes ownership of the idle buffer before releasing the lock so arena
    /// destructors never run while the mutex is held.
    pub fn clear_idle(&self) {
        let dropped = {
            let mut idle = self
                .idle
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            mem::take(&mut *idle)
        };
        drop(dropped);
    }
}

impl<T, Init, Reset> fmt::Debug for ArenaPool<T, Init, Reset> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("ArenaPool");
        match self.idle.try_lock() {
            Ok(idle) => {
                s.field("idle_len", &idle.len());
            }
            Err(TryLockError::WouldBlock) => {
                s.field("idle_len", &"<locked>");
            }
            Err(TryLockError::Poisoned(_)) => {
                s.field("idle_len", &"<poisoned>");
            }
        }
        s.field("max_retained", &self.max_retained).finish()
    }
}

/// RAII lease for an arena checked out from [`ArenaPool`].
pub struct ArenaLease<'a, T, Init = fn() -> T, Reset = fn(&mut T)>
where
    Reset: Fn(&mut T),
{
    pool: &'a ArenaPool<T, Init, Reset>,
    arena: Option<T>,
}

impl<T, Init, Reset> ArenaLease<'_, T, Init, Reset>
where
    Reset: Fn(&mut T),
{
    /// Returns a shared reference to the leased arena.
    pub fn allocator(&self) -> &T {
        self.arena
            .as_ref()
            .expect("arena present while lease is alive")
    }
}

impl<T, Init, Reset> fmt::Debug for ArenaLease<'_, T, Init, Reset>
where
    T: fmt::Debug,
    Reset: Fn(&mut T),
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArenaLease")
            .field("arena", &self.arena)
            .finish()
    }
}

impl<T, Init, Reset> Drop for ArenaLease<'_, T, Init, Reset>
where
    Reset: Fn(&mut T),
{
    fn drop(&mut self) {
        let Some(mut arena) = self.arena.take() else {
            return;
        };
        if self.pool.max_retained == 0 {
            return;
        }
        // Reset outside the mutex so a slow or panicking `reset` neither blocks
        // other workers nor poisons the idle list.
        (self.pool.reset)(&mut arena);
        let mut idle = self
            .pool
            .idle
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if idle.len() < self.pool.max_retained {
            idle.push(arena);
        }
    }
}

impl<T, Init, Reset> RequestAllocProvider for ArenaPool<T, Init, Reset>
where
    T: 'static,
    for<'rpc> &'rpc T: Allocator,
    Init: Fn() -> T,
    Reset: Fn(&mut T),
{
    type Family = BorrowedAlloc<T>;
    type Lease<'a>
        = ArenaLease<'a, T, Init, Reset>
    where
        Self: 'a;

    fn acquire(&self) -> Self::Lease<'_> {
        let maybe_arena = if self.max_retained == 0 {
            None
        } else {
            self.idle
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .pop()
        };
        let arena = maybe_arena.unwrap_or_else(&self.init);
        ArenaLease {
            pool: self,
            arena: Some(arena),
        }
    }

    fn allocator<'a, 'rpc>(
        lease: &'rpc Self::Lease<'a>,
    ) -> <Self::Family as RequestAllocFamily>::Alloc<'rpc>
    where
        Self: 'a,
        'a: 'rpc,
    {
        lease.allocator()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ArenaPool, BorrowedAlloc, DEFAULT_MAX_RETAINED_ARENAS, LocalArenaPool, RequestAllocFamily,
        RequestAllocProvider,
    };
    use ::allocator_api2::alloc::Global;
    use ::allocator_api2::vec::Vec as AllocVec;
    use ::bumpalo::Bump;
    use ::core::cell::Cell;
    use ::core::ptr;
    use ::std::boxed::Box;
    use ::std::collections::HashSet;
    use ::std::panic::{self, AssertUnwindSafe};
    use ::std::rc::Rc;
    use ::std::sync::Arc;
    use ::std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn local_pool_reuses_sequentially_and_separates_concurrent() {
        let inits = Cell::new(0_usize);
        let resets = Cell::new(0_usize);
        let pool = LocalArenaPool::new(
            || {
                inits.set(inits.get() + 1);
                Bump::new()
            },
            |b: &mut Bump| {
                resets.set(resets.get() + 1);
                b.reset();
            },
        );
        assert_eq!(pool.max_retained(), DEFAULT_MAX_RETAINED_ARENAS);
        assert_eq!(pool.idle_len(), 0);

        let first_chunk = {
            let lease = pool.acquire();
            let buf = lease.allocator().alloc([0_u8; 256]);
            assert!(lease.allocator().allocated_bytes() >= 256);
            buf.as_ptr()
        };
        assert_eq!(inits.get(), 1);
        assert_eq!(resets.get(), 1);
        assert_eq!(pool.idle_len(), 1);

        let second_chunk = {
            let lease = pool.acquire();
            lease.allocator().alloc([0_u8; 256]).as_ptr()
        };
        assert_eq!(first_chunk, second_chunk);
        assert_eq!(inits.get(), 1);
        assert_eq!(resets.get(), 2);

        let lease_a = pool.acquire();
        let lease_b = pool.acquire();
        assert!(!ptr::eq(lease_a.allocator(), lease_b.allocator()));
        assert_eq!(inits.get(), 2);
        assert_eq!(pool.idle_len(), 0);
        drop(lease_a);
        assert_eq!(pool.idle_len(), 1);
        drop(lease_b);
        assert_eq!(pool.idle_len(), 2);

        pool.clear_idle();
        assert_eq!(pool.idle_len(), 0);
    }

    #[test]
    fn arena_pool_reuses_and_truncates_max_retained() {
        let inits = Arc::new(AtomicUsize::new(0));
        let resets = Arc::new(AtomicUsize::new(0));
        let inits_c = Arc::clone(&inits);
        let resets_c = Arc::clone(&resets);
        let pool = ArenaPool::new(
            move || {
                inits_c.fetch_add(1, Ordering::Relaxed);
                Bump::new()
            },
            move |b: &mut Bump| {
                resets_c.fetch_add(1, Ordering::Relaxed);
                b.reset();
            },
        )
        .with_max_retained(2);

        assert_eq!(pool.max_retained(), 2);

        let l1 = pool.acquire();
        let l2 = pool.acquire();
        let l3 = pool.acquire();
        assert_eq!(inits.load(Ordering::Relaxed), 3);
        drop(l1);
        drop(l2);
        drop(l3);
        assert_eq!(resets.load(Ordering::Relaxed), 3);
        assert_eq!(pool.idle_len(), 2);

        let pool = pool.with_max_retained(1);
        assert_eq!(pool.idle_len(), 1);
        pool.clear_idle();
        assert_eq!(pool.idle_len(), 0);
    }

    #[test]
    fn max_retained_zero_skips_reset_and_pooling() {
        let resets_local = Cell::new(0_usize);
        let local_pool = LocalArenaPool::new(Bump::new, |b: &mut Bump| {
            resets_local.set(resets_local.get() + 1);
            b.reset();
        })
        .with_max_retained(0);
        let lease = local_pool.acquire();
        drop(lease);
        assert_eq!(resets_local.get(), 0);
        assert_eq!(local_pool.idle_len(), 0);

        let resets_sync = AtomicUsize::new(0);
        let sync_pool = ArenaPool::new(Bump::new, |b: &mut Bump| {
            resets_sync.fetch_add(1, Ordering::Relaxed);
            b.reset();
        })
        .with_max_retained(0);
        let lease = sync_pool.acquire();
        drop(lease);
        assert_eq!(resets_sync.load(Ordering::Relaxed), 0);
        assert_eq!(sync_pool.idle_len(), 0);
    }

    #[test]
    fn panic_in_reset_drops_arena_cleanly_without_poisoning() {
        let should_panic = Cell::new(true);
        let local_pool = LocalArenaPool::new(Bump::new, |b: &mut Bump| {
            if should_panic.get() {
                panic!("boom local reset");
            }
            b.reset();
        });
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            let _lease = local_pool.acquire();
        }));
        assert!(res.is_err());
        assert_eq!(local_pool.idle_len(), 0);
        should_panic.set(false);
        let _lease = local_pool.acquire();
        drop(_lease);
        assert_eq!(local_pool.idle_len(), 1);

        let sync_panic = AtomicUsize::new(1);
        let sync_pool = ArenaPool::new(Bump::new, |b: &mut Bump| {
            if sync_panic.swap(0, Ordering::Relaxed) == 1 {
                panic!("boom sync reset");
            }
            b.reset();
        });
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            let _lease = sync_pool.acquire();
        }));
        assert!(res.is_err());
        assert_eq!(sync_pool.idle_len(), 0);
        let lease = sync_pool.acquire();
        drop(lease);
        assert_eq!(sync_pool.idle_len(), 1);
    }

    #[test]
    fn delegating_provider_impls_and_global_work() {
        fn exercise<P: RequestAllocProvider>(provider: &P) {
            let lease = provider.acquire();
            let alloc = P::allocator(&lease);
            let mut v = AllocVec::new_in(alloc);
            v.push(42_u64);
            assert_eq!(v[0], 42);
        }

        exercise(&Global);
        let local = LocalArenaPool::new(Bump::new, Bump::reset);
        exercise(&local);
        exercise(&(&local));
        exercise(&Box::new(LocalArenaPool::new(Bump::new, Bump::reset)));
        exercise(&Rc::new(LocalArenaPool::new(Bump::new, Bump::reset)));
        exercise(&Arc::new(ArenaPool::new(Bump::new, Bump::reset)));
    }

    #[test]
    fn custom_provider_tracks_acquire_and_drop() {
        struct CountingLease<'a> {
            provider: &'a CountingProvider,
            bump: Bump,
            id: usize,
        }

        impl Drop for CountingLease<'_> {
            fn drop(&mut self) {
                self.provider.dropped.set(self.provider.dropped.get() + 1);
            }
        }

        struct CountingProvider {
            acquired: Cell<usize>,
            dropped: Cell<usize>,
        }

        impl RequestAllocProvider for CountingProvider {
            type Family = BorrowedAlloc<Bump>;
            type Lease<'a>
                = CountingLease<'a>
            where
                Self: 'a;

            fn acquire(&self) -> Self::Lease<'_> {
                let id = self.acquired.get();
                self.acquired.set(id + 1);
                CountingLease {
                    provider: self,
                    bump: Bump::new(),
                    id,
                }
            }

            fn allocator<'a, 'rpc>(
                lease: &'rpc Self::Lease<'a>,
            ) -> <Self::Family as RequestAllocFamily>::Alloc<'rpc>
            where
                Self: 'a,
                'a: 'rpc,
            {
                &lease.bump
            }
        }

        let provider = CountingProvider {
            acquired: Cell::new(0),
            dropped: Cell::new(0),
        };
        let l1 = provider.acquire();
        let l2 = provider.acquire();
        assert_eq!(l1.id, 0);
        assert_eq!(l2.id, 1);
        assert_eq!(provider.acquired.get(), 2);
        assert_eq!(provider.dropped.get(), 0);
        let mut v = AllocVec::new_in(CountingProvider::allocator(&l1));
        v.push(7_u32);
        assert_eq!(v[0], 7);
        drop(v);
        drop(l1);
        assert_eq!(provider.dropped.get(), 1);
        drop(l2);
        assert_eq!(provider.dropped.get(), 2);
    }

    #[test]
    fn debug_and_send_sync_bounds() {
        let local = LocalArenaPool::new(Bump::new, Bump::reset);
        assert!(format!("{local:?}").contains("LocalArenaPool"));
        {
            let lease = local.acquire();
            assert!(format!("{lease:?}").contains("LocalArenaLease"));
        }

        let sync_pool = ArenaPool::new(Bump::new, Bump::reset);
        assert!(format!("{sync_pool:?}").contains("ArenaPool"));
        {
            let lease = sync_pool.acquire();
            assert!(format!("{lease:?}").contains("ArenaLease"));
        }

        fn assert_send_sync_static<T: Send + Sync + 'static>(_: &T) {}
        assert_send_sync_static(&sync_pool);
        let arc_pool = Arc::new(sync_pool);
        assert_send_sync_static(&arc_pool);
    }

    #[test]
    fn clear_idle_drops_outside_borrow_and_lock() {
        struct DropObserver {
            on_drop: Option<Box<dyn FnOnce()>>,
        }

        impl Drop for DropObserver {
            fn drop(&mut self) {
                if let Some(f) = self.on_drop.take() {
                    f();
                }
            }
        }

        let local_pool = Rc::new(LocalArenaPool::new(
            || DropObserver { on_drop: None },
            |_| {},
        ));
        let local_check = Rc::clone(&local_pool);
        let saw_zero_local = Rc::new(Cell::new(false));
        let saw_zero_local_c = Rc::clone(&saw_zero_local);
        local_pool.idle.borrow_mut().push(DropObserver {
            on_drop: Some(Box::new(move || {
                // Must not panic with BorrowMutError and must observe an empty idle list.
                saw_zero_local_c.set(local_check.idle_len() == 0);
            })),
        });
        assert_eq!(local_pool.idle_len(), 1);
        local_pool.clear_idle();
        assert!(saw_zero_local.get());
        assert_eq!(local_pool.idle_len(), 0);

        struct SyncDropObserver {
            on_drop: Option<Box<dyn FnOnce() + Send>>,
        }

        impl Drop for SyncDropObserver {
            fn drop(&mut self) {
                if let Some(f) = self.on_drop.take() {
                    f();
                }
            }
        }

        let sync_pool = Arc::new(ArenaPool::new(
            || SyncDropObserver { on_drop: None },
            |_| {},
        ));
        let sync_check = Arc::clone(&sync_pool);
        let saw_zero_sync = Arc::new(AtomicUsize::new(0));
        let saw_zero_sync_c = Arc::clone(&saw_zero_sync);
        sync_pool.idle.lock().unwrap().push(SyncDropObserver {
            on_drop: Some(Box::new(move || {
                // Must not deadlock on `sync_pool.idle` and must observe an empty idle list.
                if sync_check.idle_len() == 0 {
                    saw_zero_sync_c.store(1, Ordering::Release);
                }
            })),
        });
        assert_eq!(sync_pool.idle_len(), 1);
        sync_pool.clear_idle();
        assert_eq!(saw_zero_sync.load(Ordering::Acquire), 1);
        assert_eq!(sync_pool.idle_len(), 0);
    }

    #[test]
    fn arena_pool_recovers_from_poisoned_mutex_and_reports_debug() {
        let pool = ArenaPool::new(Bump::new, Bump::reset);
        {
            let _lease = pool.acquire();
        }
        assert_eq!(pool.idle_len(), 1);

        // Poison the internal mutex by panicking while holding the guard.
        let res = panic::catch_unwind(AssertUnwindSafe(|| {
            let _guard = pool.idle.lock().unwrap();
            panic!("poison idle mutex");
        }));
        assert!(res.is_err());
        assert!(format!("{pool:?}").contains("<poisoned>"));
        assert_eq!(pool.idle_len(), 1);

        // Both acquire and drop must recover consistently rather than discarding arenas.
        let lease = pool.acquire();
        assert_eq!(pool.idle_len(), 0);
        drop(lease);
        assert_eq!(pool.idle_len(), 1);
    }

    #[test]
    fn spike_arena_can_be_capped_via_reset_callback() {
        const CAP_BYTES: usize = 64 * 1024;
        let pool = LocalArenaPool::new(Bump::new, |b: &mut Bump| {
            if b.allocated_bytes_including_metadata() > CAP_BYTES {
                *b = Bump::new();
            } else {
                b.reset();
            }
        });

        let spike_bytes = {
            let lease = pool.acquire();
            let _ = lease.allocator().alloc_slice_fill_default::<u8>(256 * 1024);
            lease.allocator().allocated_bytes_including_metadata()
        };
        assert!(spike_bytes > CAP_BYTES);

        let after_bytes = {
            let lease = pool.acquire();
            lease.allocator().allocated_bytes_including_metadata()
        };
        assert!(after_bytes <= CAP_BYTES);
    }

    #[test]
    fn borrowed_alloc_implements_marker_traits_without_t_bounds() {
        struct Opaque;

        let a: BorrowedAlloc<Opaque> = BorrowedAlloc::default();
        let b = a;
        let c = a;
        assert_eq!(b, c);
        assert!(format!("{a:?}").contains("BorrowedAlloc"));

        let mut set = HashSet::new();
        set.insert(b);
        assert!(set.contains(&c));
    }
}
