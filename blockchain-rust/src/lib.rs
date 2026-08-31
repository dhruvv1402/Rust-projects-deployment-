//! An educational proof-of-work blockchain.
//!
//! The crate is deliberately small, but every consensus-relevant rule is real:
//! blocks are sealed with SHA-256 over a canonical, length-prefixed encoding of
//! their contents, mining searches for a nonce that clears a difficulty target,
//! and [`Blockchain::validate`] re-derives every hash and link rather than
//! trusting what is stored.
//!
//! # Example
//!
//! ```
//! use blockchain_rust::{Blockchain, Transaction};
//!
//! // Difficulty 2 keeps the example quick.
//! let mut chain = Blockchain::with_difficulty(2, 1_700_000_000);
//!
//! chain.add_transaction(Transaction::new("Alice", "Bob", 50.0)?);
//! chain.mine_pending_transactions(1_700_000_010);
//!
//! assert!(chain.is_chain_valid());
//! assert_eq!(chain.balance_of("Bob"), 50.0);
//! # Ok::<(), blockchain_rust::TransactionError>(())
//! ```
//!
//! # Building for the browser
//!
//! The library core carries no clock and no I/O: callers pass timestamps in.
//! That is what lets it compile to `wasm32-unknown-unknown` and drive the live
//! mining demo on the project site. Build it without the CLI feature:
//!
//! ```text
//! cargo build --lib --no-default-features --target wasm32-unknown-unknown
//! ```

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

pub mod block;
pub mod blockchain;
pub mod error;
pub mod transaction;

pub use block::{Block, MineOutcome, GENESIS_PREVIOUS_HASH};
pub use blockchain::{Blockchain, DEFAULT_DIFFICULTY};
pub use error::{ChainError, TransactionError};
pub use transaction::Transaction;

/// Current Unix time in seconds.
///
/// Only available with the `std-clock` feature, which is off for wasm builds
/// because `SystemTime::now` panics on `wasm32-unknown-unknown`. Browser
/// callers pass a timestamp from `Date.now()` instead.
#[cfg(feature = "std-clock")]
pub fn current_timestamp() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};

    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
