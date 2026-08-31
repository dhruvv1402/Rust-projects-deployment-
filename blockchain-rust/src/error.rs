//! Error types for transaction construction and chain validation.

use thiserror::Error;

/// Why a [`crate::Transaction`] could not be created.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum TransactionError {
    #[error("transaction {field} must not be empty")]
    EmptyParty { field: &'static str },

    #[error("sender and recipient are the same account ({account})")]
    SelfTransfer { account: String },

    #[error("transaction amount must be finite (got NaN or infinity)")]
    NonFiniteAmount,

    #[error("transaction amount must be greater than zero (got {amount})")]
    NonPositiveAmount { amount: f64 },
}

/// Why a chain failed [`crate::Blockchain::validate`].
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ChainError {
    #[error("the chain is empty; it must contain at least a genesis block")]
    Empty,

    #[error("genesis block has previous_hash {found:?}, expected {expected:?}")]
    BadGenesis { expected: String, found: String },

    #[error("block {index} has a stored hash that does not match its contents (stored {stored}, recomputed {recomputed})")]
    HashMismatch {
        index: u64,
        stored: String,
        recomputed: String,
    },

    #[error("block {index} points at previous hash {found}, but block {} has hash {expected}", index - 1)]
    BrokenLink {
        index: u64,
        expected: String,
        found: String,
    },

    #[error("block {index} has hash {hash}, which does not meet the required difficulty of {difficulty} leading zeros")]
    InsufficientWork {
        index: u64,
        hash: String,
        difficulty: usize,
    },

    #[error("block {index} is numbered out of sequence (expected {expected})")]
    OutOfOrder { index: u64, expected: u64 },

    #[error("block {index} has timestamp {timestamp}, which is earlier than block {} at {previous}", index - 1)]
    TimeTravel {
        index: u64,
        timestamp: i64,
        previous: i64,
    },
}
