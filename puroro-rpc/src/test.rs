//! Crate-private tests only (`#[cfg(test)]` from `lib.rs`). Not public API.

mod unary_alloc;

#[cfg(feature = "h2")]
mod h2_loopback;
