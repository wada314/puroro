//! The [`Optional`] type and [`HasDefault`] trait for explicit-presence and
//! oneof fields with a non-type-default `[default = …]`.

use ::core::fmt;
use ::core::marker::PhantomData;

/// Compile-time default value marker for an explicit-presence field.
///
/// Generated code defines a zero-sized marker implementing this trait for each
/// explicit-presence or oneof field whose `[default = …]` differs from the
/// protobuf type default.
pub trait HasDefault<T: Copy> {
    /// The field's declared `[default = …]` value.
    const DEFAULT: T;
}

/// Return type for explicit-presence and oneof scalar/enum/string/bytes field
/// accessors that declare a `[default = …]` differing from `T::default()`.
///
/// Fields whose effective protobuf default equals `T::default()` return
/// `Option<T>` directly instead of `Optional`.
///
/// # Compatibility with `Option<T>`
///
/// `Optional` is **not** compatible with `std::option::Option<T>`:
///
/// - **No `Optional -> Option` conversion.** There is no `to_option`,
///   `into_option`, `get_opt`, `From<Optional<T, D>> for Option<T>`, or
///   `AsRef<Option<T>>`, because dropping `D::DEFAULT` loses the schema default.
/// - **No fallback/combinator methods.** `unwrap`, `expect`, `unwrap_or`,
///   `unwrap_or_else`, `map`, `and_then`, `ok_or`, and `Deref` are intentionally
///   omitted so incompatible `Option` call sites fail to compile when a field
///   switches to `Optional`.
/// - **`Option -> Optional` is allowed** via [`Optional::new`] and
///   `From<Option<T>>`.
/// - **Cross-type bridge methods.** [`is_some`](Self::is_some),
///   [`is_none`](Self::is_none), and by-value
///   [`unwrap_or_default`](Self::unwrap_or_default), matching
///   `Option::unwrap_or_default(self)`, let callers that only check presence or
///   read the schema default keep compiling across `Option` ↔ `Optional`
///   changes.
/// - **Opt-in custom-default read.** [`get(&self)`](Self::get) intentionally
///   does not exist on `Option<T>`, so callers that rely specifically on a
///   custom `.proto` default fail to compile if `[default = …]` is removed.
/// - **Equality.** `PartialEq` / `Eq` are implemented only for the **same**
///   default marker `D`, comparing presence and value, so an unset field with
///   default `3` is not equal to a field explicitly set to `3`.
///   `PartialEq<Option<T>>`, `PartialEq<T>`, cross-`D` equality, `PartialOrd`,
///   and `Ord` are intentionally omitted.
///
/// # Compile-fail guarantees
///
/// No conversion from `Optional` to `Option`:
///
/// ```compile_fail
/// use ::puroro::{HasDefault, Optional};
///
/// struct DefaultThree;
/// impl HasDefault<i32> for DefaultThree {
///     const DEFAULT: i32 = 3;
/// }
///
/// let opt = Optional::<i32, DefaultThree>::new(Some(3));
/// let _: Option<i32> = opt.into();
/// ```
///
/// No `unwrap_or(fallback)` that could silently clash with `[default = …]`:
///
/// ```compile_fail
/// use ::puroro::{HasDefault, Optional};
///
/// struct DefaultThree;
/// impl HasDefault<i32> for DefaultThree {
///     const DEFAULT: i32 = 3;
/// }
///
/// let opt = Optional::<i32, DefaultThree>::new(None);
/// let _ = opt.unwrap_or(10);
/// ```
///
/// No cross-`D` equality between fields with different defaults:
///
/// ```compile_fail
/// use ::puroro::{HasDefault, Optional};
///
/// struct DefaultThree;
/// impl HasDefault<i32> for DefaultThree {
///     const DEFAULT: i32 = 3;
/// }
///
/// struct DefaultFive;
/// impl HasDefault<i32> for DefaultFive {
///     const DEFAULT: i32 = 5;
/// }
///
/// let a = Optional::<i32, DefaultThree>::new(None);
/// let b = Optional::<i32, DefaultFive>::new(None);
/// let _ = a == b;
/// ```
///
/// No equality comparison against `Option<T>`:
///
/// ```compile_fail
/// use ::puroro::{HasDefault, Optional};
///
/// struct DefaultThree;
/// impl HasDefault<i32> for DefaultThree {
///     const DEFAULT: i32 = 3;
/// }
///
/// let opt = Optional::<i32, DefaultThree>::new(Some(3));
/// let _ = opt == Some(3);
/// ```
pub struct Optional<T: Copy, D: HasDefault<T>> {
    value: Option<T>,
    _phantom: PhantomData<D>,
}

impl<T: Copy, D: HasDefault<T>> Optional<T, D> {
    /// Creates an `Optional` using the default marker `D` from the field type.
    #[inline]
    pub fn new(value: Option<T>) -> Self {
        Self {
            value,
            _phantom: PhantomData,
        }
    }

    /// Returns the set value, or [`HasDefault::DEFAULT`] when absent.
    ///
    /// Unlike [`unwrap_or_default`](Self::unwrap_or_default), this method does
    /// not exist on `Option<T>`, so call sites fail to compile if the custom
    /// `[default = …]` is later removed from the schema.
    #[inline]
    pub fn get(&self) -> T {
        self.value.unwrap_or(D::DEFAULT)
    }

    /// Returns the set value, or [`HasDefault::DEFAULT`] when absent.
    ///
    /// Takes `self` by value to match `Option::unwrap_or_default(self)` so
    /// callers following the schema default keep compiling across `Option` ↔
    /// `Optional` switches.
    #[inline]
    pub fn unwrap_or_default(self) -> T {
        self.value.unwrap_or(D::DEFAULT)
    }

    /// `true` if explicitly set on the wire.
    #[inline]
    pub fn is_some(&self) -> bool {
        self.value.is_some()
    }

    /// `true` if unset; reading returns [`HasDefault::DEFAULT`].
    #[inline]
    pub fn is_none(&self) -> bool {
        self.value.is_none()
    }
}

impl<T: Copy, D: HasDefault<T>> Clone for Optional<T, D> {
    #[inline]
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Copy, D: HasDefault<T>> Copy for Optional<T, D> {}

impl<T: Copy, D: HasDefault<T>> Default for Optional<T, D> {
    #[inline]
    fn default() -> Self {
        Self::new(None)
    }
}

impl<T: Copy, D: HasDefault<T>> From<Option<T>> for Optional<T, D> {
    #[inline]
    fn from(value: Option<T>) -> Self {
        Self::new(value)
    }
}

impl<T: Copy + fmt::Debug, D: HasDefault<T>> fmt::Debug for Optional<T, D> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.value {
            Some(v) => f.debug_tuple("Set").field(&v).finish(),
            None => f.debug_tuple("Unset").field(&D::DEFAULT).finish(),
        }
    }
}

impl<T: Copy + PartialEq, D: HasDefault<T>> PartialEq for Optional<T, D> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.value == other.value
    }
}

impl<T: Copy + Eq, D: HasDefault<T>> Eq for Optional<T, D> {}

#[cfg(test)]
mod tests {
    use super::{HasDefault, Optional};

    struct TitleDefault;
    impl HasDefault<&'static str> for TitleDefault {
        const DEFAULT: &'static str = "foo";
    }

    // Intentionally does NOT implement Clone, Copy, Debug, PartialEq, or Eq.
    struct MaxRetriesDefault;
    impl HasDefault<i32> for MaxRetriesDefault {
        const DEFAULT: i32 = 3;
    }

    #[test]
    fn absent_get_and_unwrap_or_default_return_declared_default() {
        let title = Optional::<&str, TitleDefault>::new(None);
        assert!(!title.is_some());
        assert!(title.is_none());
        assert_eq!(title.get(), "foo");
        assert_eq!(title.unwrap_or_default(), "foo");

        let retries = Optional::<i32, MaxRetriesDefault>::default();
        assert!(!retries.is_some());
        assert!(retries.is_none());
        assert_eq!(retries.get(), 3);
        assert_eq!(retries.unwrap_or_default(), 3);
    }

    #[test]
    fn set_value_hides_default() {
        let title: Optional<&str, TitleDefault> = Some("Shore").into();
        assert!(title.is_some());
        assert!(!title.is_none());
        assert_eq!(title.get(), "Shore");
        assert_eq!(title.unwrap_or_default(), "Shore");
    }

    #[test]
    fn copy_and_clone_do_not_require_bounds_on_default_marker() {
        let a = Optional::<i32, MaxRetriesDefault>::new(Some(7));
        let b = a;
        let c = a;
        assert_eq!(a.get(), 7);
        assert_eq!(b.get(), 7);
        assert_eq!(c.unwrap_or_default(), 7);
    }

    #[test]
    fn debug_formats_set_and_unset_without_default_marker_debug() {
        let unset = Optional::<i32, MaxRetriesDefault>::new(None);
        let set = Optional::<i32, MaxRetriesDefault>::new(Some(3));
        assert_eq!(format!("{unset:?}"), "Unset(3)");
        assert_eq!(format!("{set:?}"), "Set(3)");
    }

    #[test]
    fn eq_is_presence_aware_for_same_default_marker() {
        let unset_a = Optional::<i32, MaxRetriesDefault>::new(None);
        let unset_b = Optional::<i32, MaxRetriesDefault>::default();
        let set_default = Optional::<i32, MaxRetriesDefault>::new(Some(3));
        let set_default_b = Optional::<i32, MaxRetriesDefault>::from(Some(3));
        let set_other = Optional::<i32, MaxRetriesDefault>::new(Some(5));

        assert_eq!(unset_a, unset_b);
        assert_ne!(unset_a, set_default);
        assert_eq!(set_default, set_default_b);
        assert_ne!(set_default, set_other);
    }
}
