//! End-to-end checks driven only through the public API.

use blockchain_rust::{Blockchain, ChainError, Transaction};

const T0: i64 = 1_700_000_000;
const EASY: usize = 2;

fn build_chain(blocks: usize) -> Blockchain {
    let mut chain = Blockchain::with_difficulty(EASY, T0);
    for i in 0..blocks {
        chain.add_transaction(
            Transaction::new(
                format!("acct{i}"),
                format!("acct{}", i + 1),
                10.0 + i as f64,
            )
            .unwrap(),
        );
        chain.mine_pending_transactions(T0 + (i as i64 + 1) * 10);
    }
    chain
}

#[test]
fn a_long_chain_stays_valid_and_linked() {
    let chain = build_chain(8);

    assert_eq!(chain.chain.len(), 9, "8 mined blocks plus genesis");
    assert_eq!(chain.validate(), Ok(()));

    for pair in chain.chain.windows(2) {
        assert_eq!(pair[1].previous_hash, pair[0].hash);
        assert_eq!(pair[1].index, pair[0].index + 1);
    }
}

#[test]
fn every_block_carries_real_proof_of_work() {
    let chain = build_chain(5);
    for block in &chain.chain {
        assert!(
            block.meets_difficulty(EASY),
            "block {} hash {} lacks the required work",
            block.index,
            block.hash
        );
        assert_eq!(block.hash, block.recompute_hash());
    }
}

#[test]
fn reordering_blocks_is_detected() {
    let mut chain = build_chain(4);
    chain.chain.swap(2, 3);

    assert!(matches!(
        chain.validate(),
        Err(ChainError::OutOfOrder { .. })
    ));
}

#[test]
fn dropping_a_block_is_detected() {
    let mut chain = build_chain(4);
    chain.chain.remove(2);

    assert!(chain.validate().is_err());
}

#[test]
fn substituting_a_recipient_is_detected() {
    let mut chain = build_chain(3);
    chain.chain[2].transactions[0].recipient = "Attacker".to_string();

    assert!(matches!(
        chain.validate(),
        Err(ChainError::HashMismatch { index: 2, .. })
    ));
}

#[test]
fn a_chain_survives_a_json_round_trip() {
    let chain = build_chain(4);
    let json = serde_json::to_string(&chain).unwrap();
    let restored: Blockchain = serde_json::from_str(&json).unwrap();

    assert_eq!(restored.validate(), Ok(()));
    assert_eq!(restored.balances(), chain.balances());
    assert_eq!(restored.transaction_count(), chain.transaction_count());
}

#[test]
fn higher_difficulty_needs_more_work() {
    // Not a strict guarantee for any single block, but across a few blocks the
    // harder target should cost more attempts overall.
    let mut easy_nonces = 0u64;
    let mut hard_nonces = 0u64;

    for seed in 0..3i64 {
        let mut easy = Blockchain::with_difficulty(1, T0 + seed);
        easy.add_transaction(Transaction::new("A", "B", 1.0).unwrap());
        easy.mine_pending_transactions(T0 + seed + 10);
        easy_nonces += easy.latest_block().nonce;

        let mut hard = Blockchain::with_difficulty(3, T0 + seed);
        hard.add_transaction(Transaction::new("A", "B", 1.0).unwrap());
        hard.mine_pending_transactions(T0 + seed + 10);
        hard_nonces += hard.latest_block().nonce;
    }

    assert!(
        hard_nonces > easy_nonces,
        "difficulty 3 took {hard_nonces} attempts, difficulty 1 took {easy_nonces}"
    );
}
