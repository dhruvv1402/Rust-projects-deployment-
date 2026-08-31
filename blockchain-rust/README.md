# Blockchain-RUST

A proof-of-work blockchain in Rust: SHA-256 block sealing over a canonical
length-prefixed encoding, a nonce search against a difficulty target, and full
chain validation that re-derives every hash rather than trusting what is stored.

The library core has no clock and no I/O, so the same code that runs the CLI also
compiles to `wasm32-unknown-unknown` and powers the live mining demo on the
project site.

## Quick start

```bash
cargo run -- demo --difficulty 4
```

That builds a chain, mines it, prints it, validates it, then tampers with a block
and shows validation catching the change.

## Using the CLI

The chain persists to `chain.json` between runs (`--file` to point elsewhere).

```bash
cargo build --release
BC=./target/release/blockchain

$BC init --difficulty 4          # start a fresh chain
$BC send Alice Bob 120.50        # queue a transaction in the mempool
$BC send Bob Charlie 20          # queue another
$BC mine                         # seal them into a mined block
$BC balance                      # net balances for every account
$BC balance Alice                # or just one
$BC show                         # print the chain (--json for raw JSON)
$BC validate                     # re-derive every hash and link
```

Transactions are validated when queued, so mistakes are caught before they reach
a block:

```console
$ blockchain send Alice Alice 5
Error: that transaction is not valid

Caused by:
    sender and recipient are the same account (Alice)
```

## How it works

**Hashing.** A block commits to its index, timestamp, transaction list, parent
hash and nonce. Every variable-length field is length-prefixed before it enters
the digest, so no two different blocks can produce the same byte stream. Amounts
are hashed as raw IEEE-754 bits, never as formatted text.

**Mining.** `Block::mine` increments the nonce until the hex digest begins with
`difficulty` zeros. Expected work is roughly `16^difficulty` hashes, so
difficulty 4 lands in the tens of thousands and stays interactive.

`Block::mine_bounded` does the same search with an attempt budget and returns
`MineOutcome::Exhausted` when the budget runs out. That is what keeps the browser
demo responsive: it mines in short bursts and yields between them instead of
blocking the tab.

**Validation.** `Blockchain::validate` walks the chain and checks that blocks are
numbered in sequence, that every stored hash matches a fresh recomputation, that
each block links to its parent, that every block carries the required proof of
work, and that timestamps never run backwards. It returns a typed `ChainError`
naming the first problem and the block it is in, rather than a bare `false`.

Editing a transaction changes the block hash. Repairing that hash invalidates the
proof of work and breaks the child block that committed to the old value, which
is exactly the property the tests assert.

## Library use

```rust
use blockchain_rust::{Blockchain, Transaction};

let mut chain = Blockchain::with_difficulty(4, 1_700_000_000);

chain.add_transaction(Transaction::new("Alice", "Bob", 50.0)?);
chain.mine_pending_transactions(1_700_000_010);

assert!(chain.is_chain_valid());
assert_eq!(chain.balance_of("Bob"), 50.0);
# Ok::<(), blockchain_rust::TransactionError>(())
```

Timestamps are passed in rather than read from a system clock. That keeps the
core deterministic, makes the tests reproducible, and is what allows a wasm build
where `SystemTime::now` would panic.

## Project layout

| File | Contains |
| --- | --- |
| `src/block.rs` | `Block`, canonical hashing, bounded and unbounded mining |
| `src/blockchain.rs` | The chain, mempool, validation, balances |
| `src/transaction.rs` | `Transaction` and its construction-time validation |
| `src/error.rs` | `TransactionError` and `ChainError` |
| `src/main.rs` | The CLI |
| `tests/chain_integrity.rs` | End-to-end tamper and integrity tests |

## Testing

```bash
cargo test                 # 35 tests: unit, integration and doc
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

## Building for the browser

```bash
rustup target add wasm32-unknown-unknown
cargo build --lib --no-default-features --target wasm32-unknown-unknown
```

`--no-default-features` drops the CLI dependencies and the `std-clock` feature.

## Design notes

A few decisions are worth calling out, because they are the ones that make the
chain hold together rather than merely run:

- **Hashing is canonical and length-prefixed.** Every field is fed to SHA-256 as
  its big-endian length followed by its bytes, never through a `Display` or
  `Debug` rendering. Those are not stable serialization formats, and a consensus
  rule must not depend on one. The length prefixes are what stop `("ab", "c")`
  and `("a", "bc")` from producing the same digest.
- **Digests are hex, not bytes.** `hex::encode` gives 64 characters, so a
  difficulty target is a plain string-prefix comparison.
- **The difficulty check counts bytes rather than slicing,** so a difficulty
  longer than the hash answers `false` instead of indexing out of bounds.
- **The genesis block is mined like any other,** so validation can hold block 0
  to exactly the same proof-of-work rule as the rest of the chain.
- **Validation re-derives every hash from block contents** rather than trusting
  the one stored in the block, and also checks ordering, parent links, proof of
  work and that timestamps never move backwards. That is what makes tampering
  detectable.
- **Transactions are validated on construction,** so a negative, zero, infinite
  or `NaN` amount can never reach a block and every derived balance is finite.
- **The core carries no I/O.** Timestamps are passed in rather than read from a
  clock, which is what lets the crate compile for `wasm32-unknown-unknown` and
  run in a browser.

35 tests cover the above, with CI across Linux, macOS and Windows.


## License

MIT. See [LICENSE](LICENSE).
