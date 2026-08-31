//! Blocks and the proof-of-work search that seals them.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::transaction::Transaction;

/// The `previous_hash` recorded by the genesis block, which has no parent.
pub const GENESIS_PREVIOUS_HASH: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// One block in the chain.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub index: u64,
    pub timestamp: i64,
    pub transactions: Vec<Transaction>,
    pub previous_hash: String,
    pub hash: String,
    pub nonce: u64,
}

/// The result of a bounded proof-of-work search.
///
/// Mining is exposed as a bounded search rather than an open loop so that a
/// caller keeps control: a CLI can print progress between rounds, and the
/// WebAssembly build can yield to the browser event loop instead of freezing
/// the tab.
#[derive(Debug, Clone, PartialEq)]
pub enum MineOutcome {
    /// A qualifying hash was found.
    Found { nonce: u64, attempts: u64 },
    /// The attempt budget ran out. Call again to keep searching.
    Exhausted { attempts: u64 },
}

impl Block {
    /// Builds a block and computes its hash at nonce zero.
    ///
    /// The block is *not* mined yet; call [`Block::mine`] to satisfy a
    /// difficulty target.
    pub fn new(
        index: u64,
        transactions: Vec<Transaction>,
        previous_hash: String,
        timestamp: i64,
    ) -> Self {
        let nonce = 0;
        let hash = Self::calculate_hash(index, timestamp, &transactions, &previous_hash, nonce);
        Self {
            index,
            timestamp,
            transactions,
            previous_hash,
            hash,
            nonce,
        }
    }

    /// Computes the SHA-256 digest of the block contents as lowercase hex.
    ///
    /// Two details matter:
    ///
    /// 1. The digest is rendered with [`hex::encode`], producing 64 hex
    ///    characters. A difficulty target is then a plain prefix comparison
    ///    against that string.
    /// 2. Every field is hashed length-prefixed, never through a `Display` or
    ///    `Debug` rendering. Those are not stable serialization formats, and a
    ///    consensus rule must not depend on one. The length prefixes are what
    ///    keep `("ab", "c")` and `("a", "bc")` from hashing alike.
    pub fn calculate_hash(
        index: u64,
        timestamp: i64,
        transactions: &[Transaction],
        previous_hash: &str,
        nonce: u64,
    ) -> String {
        let mut hasher = Sha256::new();
        hasher.update(index.to_be_bytes());
        hasher.update(timestamp.to_be_bytes());
        hasher.update((transactions.len() as u64).to_be_bytes());
        for tx in transactions {
            tx.hash_into(&mut hasher);
        }
        hasher.update((previous_hash.len() as u64).to_be_bytes());
        hasher.update(previous_hash.as_bytes());
        hasher.update(nonce.to_be_bytes());
        hex::encode(hasher.finalize())
    }

    /// Recomputes the hash of this block from its own contents.
    pub fn recompute_hash(&self) -> String {
        Self::calculate_hash(
            self.index,
            self.timestamp,
            &self.transactions,
            &self.previous_hash,
            self.nonce,
        )
    }

    /// Whether the stored hash clears `difficulty` leading zeros.
    ///
    /// Counts bytes rather than slicing, so a `difficulty` longer than the hash
    /// answers `false` instead of indexing out of bounds.
    pub fn meets_difficulty(&self, difficulty: usize) -> bool {
        self.hash.len() >= difficulty && self.hash.bytes().take(difficulty).all(|b| b == b'0')
    }

    /// Searches for a nonce whose hash begins with `difficulty` zeros, giving up
    /// after `max_attempts` so the caller keeps control.
    pub fn mine_bounded(&mut self, difficulty: usize, max_attempts: u64) -> MineOutcome {
        let mut attempts = 0;

        while attempts < max_attempts {
            if self.meets_difficulty(difficulty) {
                return MineOutcome::Found {
                    nonce: self.nonce,
                    attempts,
                };
            }
            // `wrapping_add` keeps an exhaustive search from panicking in debug
            // builds; in practice the search ends long before this matters.
            self.nonce = self.nonce.wrapping_add(1);
            self.hash = self.recompute_hash();
            attempts += 1;
        }

        if self.meets_difficulty(difficulty) {
            MineOutcome::Found {
                nonce: self.nonce,
                attempts,
            }
        } else {
            MineOutcome::Exhausted { attempts }
        }
    }

    /// Mines until a qualifying hash is found, returning the number of attempts.
    ///
    /// Expected work grows as 16^difficulty, so keep `difficulty` small (4 or 5)
    /// for interactive use.
    pub fn mine(&mut self, difficulty: usize) -> u64 {
        let mut total = 0;
        loop {
            match self.mine_bounded(difficulty, 1_000_000) {
                MineOutcome::Found { attempts, .. } => return total + attempts,
                MineOutcome::Exhausted { attempts } => total += attempts,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_txs() -> Vec<Transaction> {
        vec![Transaction::new("Alice", "Bob", 50.0).unwrap()]
    }

    #[test]
    fn hash_is_64_lowercase_hex_chars() {
        let block = Block::new(
            1,
            sample_txs(),
            GENESIS_PREVIOUS_HASH.to_string(),
            1_700_000_000,
        );
        assert_eq!(block.hash.len(), 64);
        assert!(block
            .hash
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    }

    #[test]
    fn hashing_is_deterministic() {
        let a = Block::new(1, sample_txs(), "abc".to_string(), 42);
        let b = Block::new(1, sample_txs(), "abc".to_string(), 42);
        assert_eq!(a.hash, b.hash);
    }

    #[test]
    fn any_field_change_changes_the_hash() {
        let base = Block::new(1, sample_txs(), "abc".to_string(), 42);

        assert_ne!(
            base.hash,
            Block::new(2, sample_txs(), "abc".into(), 42).hash
        );
        assert_ne!(
            base.hash,
            Block::new(1, sample_txs(), "abd".into(), 42).hash
        );
        assert_ne!(
            base.hash,
            Block::new(1, sample_txs(), "abc".into(), 43).hash
        );
        assert_ne!(base.hash, Block::new(1, vec![], "abc".into(), 42).hash);
    }

    #[test]
    fn mining_reaches_the_difficulty_target() {
        let mut block = Block::new(1, sample_txs(), "abc".to_string(), 42);
        let attempts = block.mine(3);

        assert!(block.hash.starts_with("000"), "hash was {}", block.hash);
        assert!(block.meets_difficulty(3));
        assert!(attempts > 0);
        // The hash must still be the honest hash of the block contents.
        assert_eq!(block.hash, block.recompute_hash());
    }

    #[test]
    fn difficulty_zero_is_satisfied_immediately() {
        let mut block = Block::new(1, sample_txs(), "abc".to_string(), 42);
        let before = block.hash.clone();
        assert_eq!(block.mine(0), 0);
        assert_eq!(block.hash, before);
    }

    #[test]
    fn meets_difficulty_does_not_panic_past_the_hash_length() {
        // A difficulty longer than the hash must answer false rather than
        // panic on an out-of-bounds byte index.
        let block = Block::new(1, sample_txs(), "abc".to_string(), 42);
        assert!(!block.meets_difficulty(1_000));
    }

    #[test]
    fn bounded_mining_resumes_where_it_left_off() {
        let mut block = Block::new(1, sample_txs(), "abc".to_string(), 42);
        let mut attempts = 0;
        loop {
            match block.mine_bounded(3, 64) {
                MineOutcome::Found { attempts: a, .. } => {
                    attempts += a;
                    break;
                }
                MineOutcome::Exhausted { attempts: a } => attempts += a,
            }
        }
        assert!(block.meets_difficulty(3));
        assert_eq!(block.nonce, attempts);
    }
}
