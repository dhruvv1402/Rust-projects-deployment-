//! Value transfers between two parties.
//!
//! Transactions are validated on construction, so an amount that is negative,
//! zero, infinite or `NaN` can never reach a block. Every balance derived from
//! the chain is therefore finite by construction.

use serde::{Deserialize, Serialize};
use std::fmt;

use crate::error::TransactionError;

/// A single transfer of value from one account to another.
///
/// Construct with [`Transaction::new`] to get validation, or via the struct
/// literal only when the values are already known to be sound (for example
/// when deserializing a chain that was validated elsewhere).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Transaction {
    pub sender: String,
    pub recipient: String,
    pub amount: f64,
}

impl Transaction {
    /// Creates a validated transaction.
    ///
    /// # Errors
    ///
    /// Returns [`TransactionError`] if either party is blank, if the sender and
    /// recipient are the same account, or if the amount is not a positive,
    /// finite number. Rejecting `NaN` matters: `NaN` breaks the ordering and
    /// summation used by [`crate::Blockchain::balance_of`].
    pub fn new(
        sender: impl Into<String>,
        recipient: impl Into<String>,
        amount: f64,
    ) -> Result<Self, TransactionError> {
        let sender = sender.into().trim().to_string();
        let recipient = recipient.into().trim().to_string();

        if sender.is_empty() {
            return Err(TransactionError::EmptyParty { field: "sender" });
        }
        if recipient.is_empty() {
            return Err(TransactionError::EmptyParty { field: "recipient" });
        }
        if sender == recipient {
            return Err(TransactionError::SelfTransfer { account: sender });
        }
        if !amount.is_finite() {
            return Err(TransactionError::NonFiniteAmount);
        }
        if amount <= 0.0 {
            return Err(TransactionError::NonPositiveAmount { amount });
        }

        Ok(Self {
            sender,
            recipient,
            amount,
        })
    }

    /// Appends this transaction to a hash in a canonical, unambiguous form.
    ///
    /// Every variable-length field is length-prefixed so that two different
    /// transactions can never produce the same byte stream. Without the
    /// prefixes, `("ab", "c")` and `("a", "bc")` would hash identically.
    pub(crate) fn hash_into(&self, hasher: &mut impl sha2::Digest) {
        hasher.update((self.sender.len() as u64).to_be_bytes());
        hasher.update(self.sender.as_bytes());
        hasher.update((self.recipient.len() as u64).to_be_bytes());
        hasher.update(self.recipient.as_bytes());
        // Hash the exact IEEE-754 bits rather than a formatted string, so the
        // digest never depends on float formatting.
        hasher.update(self.amount.to_bits().to_be_bytes());
    }
}

impl fmt::Display for Transaction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} -> {}: {:.2}",
            self.sender, self.recipient, self.amount
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_a_valid_transaction() {
        let tx = Transaction::new("Alice", "Bob", 50.0).unwrap();
        assert_eq!(tx.sender, "Alice");
        assert_eq!(tx.recipient, "Bob");
        assert_eq!(tx.amount, 50.0);
    }

    #[test]
    fn trims_surrounding_whitespace() {
        let tx = Transaction::new("  Alice  ", "\tBob\n", 1.0).unwrap();
        assert_eq!(tx.sender, "Alice");
        assert_eq!(tx.recipient, "Bob");
    }

    #[test]
    fn rejects_blank_parties() {
        assert!(matches!(
            Transaction::new("   ", "Bob", 1.0),
            Err(TransactionError::EmptyParty { field: "sender" })
        ));
        assert!(matches!(
            Transaction::new("Alice", "", 1.0),
            Err(TransactionError::EmptyParty { field: "recipient" })
        ));
    }

    #[test]
    fn rejects_self_transfer() {
        assert!(matches!(
            Transaction::new("Alice", "Alice", 1.0),
            Err(TransactionError::SelfTransfer { .. })
        ));
    }

    #[test]
    fn rejects_zero_and_negative_amounts() {
        assert!(matches!(
            Transaction::new("Alice", "Bob", 0.0),
            Err(TransactionError::NonPositiveAmount { .. })
        ));
        assert!(matches!(
            Transaction::new("Alice", "Bob", -5.0),
            Err(TransactionError::NonPositiveAmount { .. })
        ));
    }

    #[test]
    fn rejects_nan_and_infinity() {
        assert!(matches!(
            Transaction::new("Alice", "Bob", f64::NAN),
            Err(TransactionError::NonFiniteAmount)
        ));
        assert!(matches!(
            Transaction::new("Alice", "Bob", f64::INFINITY),
            Err(TransactionError::NonFiniteAmount)
        ));
    }

    #[test]
    fn length_prefixing_prevents_field_collisions() {
        use sha2::{Digest, Sha256};

        let one = Transaction::new("ab", "c", 1.0).unwrap();
        let two = Transaction::new("a", "bc", 1.0).unwrap();

        let mut ha = Sha256::new();
        one.hash_into(&mut ha);
        let mut hb = Sha256::new();
        two.hash_into(&mut hb);

        assert_ne!(ha.finalize(), hb.finalize());
    }
}
