//! The chain: block assembly, the mempool, validation and balances.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::block::{Block, GENESIS_PREVIOUS_HASH};
use crate::error::ChainError;
use crate::transaction::Transaction;

/// Default number of leading zero hex characters a block hash must have.
pub const DEFAULT_DIFFICULTY: usize = 4;

/// A proof-of-work chain plus the pending transactions waiting to be sealed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Blockchain {
    pub chain: Vec<Block>,
    pub pending_transactions: Vec<Transaction>,
    pub difficulty: usize,
}

impl Blockchain {
    /// Creates a chain with a mined genesis block at [`DEFAULT_DIFFICULTY`].
    pub fn new(genesis_timestamp: i64) -> Self {
        Self::with_difficulty(DEFAULT_DIFFICULTY, genesis_timestamp)
    }

    /// Creates a chain whose genesis block is mined at `difficulty`.
    ///
    /// The genesis block is mined like any other, so every block in the chain
    /// carries proof of work and [`Blockchain::validate`] can hold block 0 to
    /// the same rule as the rest.
    pub fn with_difficulty(difficulty: usize, genesis_timestamp: i64) -> Self {
        let mut genesis = Block::new(
            0,
            Vec::new(),
            GENESIS_PREVIOUS_HASH.to_string(),
            genesis_timestamp,
        );
        genesis.mine(difficulty);

        Self {
            chain: vec![genesis],
            pending_transactions: Vec::new(),
            difficulty,
        }
    }

    /// The most recent block. The chain always holds at least a genesis block.
    pub fn latest_block(&self) -> &Block {
        self.chain
            .last()
            .expect("a Blockchain always contains a genesis block")
    }

    /// Queues a validated transaction and returns the index of the block it
    /// will land in.
    ///
    /// Every transaction still pending is sealed into the same block, so this
    /// index is the same for all of them until [`Blockchain::mine_pending`]
    /// runs.
    pub fn add_transaction(&mut self, transaction: Transaction) -> u64 {
        self.pending_transactions.push(transaction);
        self.latest_block().index + 1
    }

    /// Seals every pending transaction into a freshly mined block.
    ///
    /// Returns `None` when the mempool is empty, so callers do not mine empty
    /// blocks by accident. `timestamp` is supplied by the caller, which keeps
    /// the core library free of a system clock and lets it build for wasm32.
    pub fn mine_pending_transactions(&mut self, timestamp: i64) -> Option<&Block> {
        if self.pending_transactions.is_empty() {
            return None;
        }

        let previous = self.latest_block();
        let previous_index = previous.index;
        let previous_hash = previous.hash.clone();
        // Never let a block claim a timestamp earlier than its parent, which
        // would fail `validate`.
        let timestamp = timestamp.max(previous.timestamp);

        let mut block = Block::new(
            previous_index + 1,
            std::mem::take(&mut self.pending_transactions),
            previous_hash,
            timestamp,
        );
        block.mine(self.difficulty);

        self.chain.push(block);
        self.chain.last()
    }

    /// Validates the whole chain, naming the first problem found.
    ///
    /// Checks block ordering, that every stored hash matches its contents, that
    /// each block links to its parent, that every block carries the required
    /// proof of work, and that timestamps never move backwards. Hashes are
    /// re-derived from block contents rather than trusted as stored.
    pub fn validate(&self) -> Result<(), ChainError> {
        let genesis = self.chain.first().ok_or(ChainError::Empty)?;

        if genesis.previous_hash != GENESIS_PREVIOUS_HASH {
            return Err(ChainError::BadGenesis {
                expected: GENESIS_PREVIOUS_HASH.to_string(),
                found: genesis.previous_hash.clone(),
            });
        }

        for (position, block) in self.chain.iter().enumerate() {
            let expected_index = position as u64;
            if block.index != expected_index {
                return Err(ChainError::OutOfOrder {
                    index: block.index,
                    expected: expected_index,
                });
            }

            let recomputed = block.recompute_hash();
            if block.hash != recomputed {
                return Err(ChainError::HashMismatch {
                    index: block.index,
                    stored: block.hash.clone(),
                    recomputed,
                });
            }

            if !block.meets_difficulty(self.difficulty) {
                return Err(ChainError::InsufficientWork {
                    index: block.index,
                    hash: block.hash.clone(),
                    difficulty: self.difficulty,
                });
            }

            if position > 0 {
                let previous = &self.chain[position - 1];

                if block.previous_hash != previous.hash {
                    return Err(ChainError::BrokenLink {
                        index: block.index,
                        expected: previous.hash.clone(),
                        found: block.previous_hash.clone(),
                    });
                }

                if block.timestamp < previous.timestamp {
                    return Err(ChainError::TimeTravel {
                        index: block.index,
                        timestamp: block.timestamp,
                        previous: previous.timestamp,
                    });
                }
            }
        }

        Ok(())
    }

    /// Convenience wrapper over [`Blockchain::validate`].
    pub fn is_chain_valid(&self) -> bool {
        self.validate().is_ok()
    }

    /// Net balance of one account across every mined block.
    ///
    /// Pending transactions are deliberately excluded: they are not settled
    /// until a block seals them.
    pub fn balance_of(&self, account: &str) -> f64 {
        self.chain
            .iter()
            .flat_map(|block| &block.transactions)
            .fold(0.0, |balance, tx| {
                if tx.recipient == account {
                    balance + tx.amount
                } else if tx.sender == account {
                    balance - tx.amount
                } else {
                    balance
                }
            })
    }

    /// Net balances for every account that appears in the chain, sorted by name.
    pub fn balances(&self) -> BTreeMap<String, f64> {
        let mut balances = BTreeMap::new();
        for tx in self.chain.iter().flat_map(|block| &block.transactions) {
            *balances.entry(tx.recipient.clone()).or_insert(0.0) += tx.amount;
            *balances.entry(tx.sender.clone()).or_insert(0.0) -= tx.amount;
        }
        balances
    }

    /// Total number of transactions sealed into blocks.
    pub fn transaction_count(&self) -> usize {
        self.chain.iter().map(|b| b.transactions.len()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_700_000_000;
    // Difficulty 2 keeps the suite fast while still exercising the real search.
    const EASY: usize = 2;

    fn chain_with_two_blocks() -> Blockchain {
        let mut chain = Blockchain::with_difficulty(EASY, T0);
        chain.add_transaction(Transaction::new("Alice", "Bob", 50.0).unwrap());
        chain.add_transaction(Transaction::new("Bob", "Charlie", 25.0).unwrap());
        chain.mine_pending_transactions(T0 + 10);
        chain.add_transaction(Transaction::new("Charlie", "Alice", 30.0).unwrap());
        chain.mine_pending_transactions(T0 + 20);
        chain
    }

    #[test]
    fn genesis_block_is_mined_and_valid() {
        let chain = Blockchain::with_difficulty(EASY, T0);
        assert_eq!(chain.chain.len(), 1);
        assert_eq!(chain.latest_block().index, 0);
        assert!(chain.latest_block().meets_difficulty(EASY));
        assert_eq!(chain.validate(), Ok(()));
    }

    #[test]
    fn a_built_chain_validates() {
        let chain = chain_with_two_blocks();
        assert_eq!(chain.chain.len(), 3);
        assert_eq!(chain.validate(), Ok(()));
        assert_eq!(chain.transaction_count(), 3);
    }

    #[test]
    fn mining_clears_the_mempool() {
        let mut chain = Blockchain::with_difficulty(EASY, T0);
        chain.add_transaction(Transaction::new("Alice", "Bob", 1.0).unwrap());
        assert_eq!(chain.pending_transactions.len(), 1);
        chain.mine_pending_transactions(T0 + 1);
        assert!(chain.pending_transactions.is_empty());
    }

    #[test]
    fn an_empty_mempool_mines_nothing() {
        let mut chain = Blockchain::with_difficulty(EASY, T0);
        assert!(chain.mine_pending_transactions(T0 + 1).is_none());
        assert_eq!(chain.chain.len(), 1);
    }

    #[test]
    fn tampering_with_an_amount_is_detected() {
        let mut chain = chain_with_two_blocks();
        chain.chain[1].transactions[0].amount = 9_999.0;

        assert!(matches!(
            chain.validate(),
            Err(ChainError::HashMismatch { index: 1, .. })
        ));
    }

    #[test]
    fn rewriting_a_block_and_its_hash_still_breaks_the_link() {
        let mut chain = chain_with_two_blocks();
        // A forger who edits a block and repairs its own hash still cannot fix
        // the child block that commits to the old hash.
        chain.chain[1].transactions[0].amount = 9_999.0;
        chain.chain[1].hash = chain.chain[1].recompute_hash();

        assert!(matches!(
            chain.validate(),
            Err(ChainError::InsufficientWork { index: 1, .. })
                | Err(ChainError::BrokenLink { index: 2, .. })
        ));
    }

    #[test]
    fn an_unmined_block_is_rejected() {
        let mut chain = Blockchain::with_difficulty(EASY, T0);
        let previous = chain.latest_block();
        let unmined = Block::new(
            previous.index + 1,
            vec![Transaction::new("Alice", "Bob", 1.0).unwrap()],
            previous.hash.clone(),
            T0 + 5,
        );
        // Only accept the test if the block genuinely lacks the work.
        if !unmined.meets_difficulty(EASY) {
            chain.chain.push(unmined);
            assert!(matches!(
                chain.validate(),
                Err(ChainError::InsufficientWork { index: 1, .. })
            ));
        }
    }

    #[test]
    fn backwards_timestamps_are_rejected() {
        let mut chain = chain_with_two_blocks();
        chain.chain[2].timestamp = T0 - 1_000;
        chain.chain[2].hash = chain.chain[2].recompute_hash();
        chain.chain[2].mine(EASY);

        assert!(matches!(
            chain.validate(),
            Err(ChainError::TimeTravel { index: 2, .. })
        ));
    }

    #[test]
    fn a_block_timestamp_never_predates_its_parent() {
        let mut chain = Blockchain::with_difficulty(EASY, T0);
        chain.add_transaction(Transaction::new("Alice", "Bob", 1.0).unwrap());
        // Ask for a timestamp in the past; the chain clamps it forward.
        chain.mine_pending_transactions(T0 - 5_000);
        assert_eq!(chain.validate(), Ok(()));
    }

    #[test]
    fn balances_track_senders_and_recipients() {
        let chain = chain_with_two_blocks();
        // Alice: -50 +30, Bob: +50 -25, Charlie: +25 -30
        assert_eq!(chain.balance_of("Alice"), -20.0);
        assert_eq!(chain.balance_of("Bob"), 25.0);
        assert_eq!(chain.balance_of("Charlie"), -5.0);
        assert_eq!(chain.balance_of("Nobody"), 0.0);
    }

    #[test]
    fn balances_sum_to_zero() {
        let chain = chain_with_two_blocks();
        let total: f64 = chain.balances().values().sum();
        assert!(total.abs() < f64::EPSILON, "total was {total}");
    }

    #[test]
    fn pending_transactions_do_not_count_towards_balances() {
        let mut chain = Blockchain::with_difficulty(EASY, T0);
        chain.add_transaction(Transaction::new("Alice", "Bob", 100.0).unwrap());
        assert_eq!(chain.balance_of("Bob"), 0.0);
        chain.mine_pending_transactions(T0 + 1);
        assert_eq!(chain.balance_of("Bob"), 100.0);
    }

    #[test]
    fn round_trips_through_json() {
        let chain = chain_with_two_blocks();
        let json = serde_json::to_string(&chain).unwrap();
        let restored: Blockchain = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.chain, chain.chain);
        assert_eq!(restored.validate(), Ok(()));
    }
}
