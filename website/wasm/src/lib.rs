//! WebAssembly bridge for the three Rust projects.
//!
//! The site runs the real crates rather than a JavaScript reimplementation:
//! `blockchain-rust`, `redis-client-rust` and `rusty-cli` are ordinary path
//! dependencies here, built with their native-only features turned off.
//!
//! # ABI
//!
//! Rather than a large `extern "C"` surface, there is one entry point that
//! takes a JSON request and returns a JSON response. That keeps the JavaScript
//! glue to about thirty lines and needs no `wasm-bindgen` toolchain.
//!
//! ```text
//! alloc(len)            -> ptr            reserve a buffer for the request
//! dispatch(ptr, len)    -> ptr            run it; result is length-prefixed
//! free_result(ptr)                        release the response
//! dealloc(ptr, len)                       release the request
//! ```
//!
//! A response buffer is a little-endian `u32` byte length followed by that many
//! bytes of UTF-8 JSON.

use serde::{Deserialize, Serialize};

use blockchain_rust::{Block, Blockchain, MineOutcome, Transaction};
use redis_client::resp::{decode, Command, Value};
use rusty_cli::compute;

// --- memory ---

/// Reserves `len` bytes for the host to write a request into.
///
/// # Safety
///
/// The returned pointer must be released with [`dealloc`] using the same `len`.
#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let buffer = vec![0u8; len].into_boxed_slice();
    Box::into_raw(buffer) as *mut u8
}

/// Releases a buffer obtained from [`alloc`].
///
/// # Safety
///
/// `ptr` must come from [`alloc`] with the same `len`, and must not be used
/// afterwards.
#[no_mangle]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    let slice = std::slice::from_raw_parts_mut(ptr, len);
    drop(Box::from_raw(slice as *mut [u8]));
}

/// Releases a response buffer returned by [`dispatch`].
///
/// # Safety
///
/// `ptr` must be a pointer returned by [`dispatch`] that has not already been
/// freed.
#[no_mangle]
pub unsafe extern "C" fn free_result(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    let len = u32::from_le_bytes([*ptr, *ptr.add(1), *ptr.add(2), *ptr.add(3)]) as usize;
    let slice = std::slice::from_raw_parts_mut(ptr, 4 + len);
    drop(Box::from_raw(slice as *mut [u8]));
}

/// Packs a JSON string into a length-prefixed buffer the host can read.
fn respond(json: String) -> *mut u8 {
    let bytes = json.into_bytes();
    let mut buffer = Vec::with_capacity(4 + bytes.len());
    buffer.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    buffer.extend_from_slice(&bytes);

    // into_boxed_slice makes capacity equal length, so free_result can
    // reconstruct the allocation exactly.
    let boxed = buffer.into_boxed_slice();
    Box::into_raw(boxed) as *mut u8
}

fn error_response(message: impl std::fmt::Display) -> String {
    serde_json::json!({ "ok": false, "error": message.to_string() }).to_string()
}

/// Runs one JSON request and returns a length-prefixed JSON response.
///
/// # Safety
///
/// `ptr` must point to `len` readable bytes of UTF-8 JSON, normally from
/// [`alloc`]. The returned pointer must be released with [`free_result`].
#[no_mangle]
pub unsafe extern "C" fn dispatch(ptr: *const u8, len: usize) -> *mut u8 {
    let bytes = std::slice::from_raw_parts(ptr, len);

    let response = match std::str::from_utf8(bytes) {
        Ok(text) => match serde_json::from_str::<Request>(text) {
            Ok(request) => handle(request),
            Err(e) => error_response(format!("bad request: {e}")),
        },
        Err(_) => error_response("request was not valid UTF-8"),
    };

    respond(response)
}

// --- request model ---

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    // Blockchain
    BcNew {
        difficulty: usize,
        timestamp: i64,
    },
    BcAddTx {
        chain: Blockchain,
        sender: String,
        recipient: String,
        amount: f64,
    },
    BcMineBegin {
        chain: Blockchain,
        timestamp: i64,
    },
    BcMineStep {
        block: Block,
        difficulty: usize,
        max_attempts: u64,
    },
    BcMineCommit {
        chain: Blockchain,
        block: Block,
    },
    BcValidate {
        chain: Blockchain,
    },
    BcTamper {
        chain: Blockchain,
        block_index: usize,
        amount: f64,
    },
    BcHash {
        index: u64,
        timestamp: i64,
        previous_hash: String,
        nonce: u64,
    },

    // RESP
    RespDecode {
        input: String,
    },
    RespEncode {
        args: Vec<String>,
    },

    // Compute
    SumOfSquares {
        n: u32,
    },
    CountPrimes {
        limit: u64,
    },
    IsPrime {
        n: u64,
    },
}

#[derive(Debug, Serialize)]
struct ChainInfo {
    blocks: usize,
    transactions: usize,
    pending: usize,
    difficulty: usize,
}

fn chain_response(chain: &Blockchain) -> serde_json::Value {
    serde_json::json!({
        "ok": true,
        "chain": chain,
        "info": ChainInfo {
            blocks: chain.chain.len(),
            transactions: chain.transaction_count(),
            pending: chain.pending_transactions.len(),
            difficulty: chain.difficulty,
        },
        "balances": chain.balances(),
    })
}

fn handle(request: Request) -> String {
    match request {
        // --- blockchain ---
        Request::BcNew {
            difficulty,
            timestamp,
        } => {
            // Cap the difficulty so a visitor cannot wedge their own tab: each
            // extra level multiplies the expected work by 16.
            let difficulty = difficulty.min(6);
            let chain = Blockchain::with_difficulty(difficulty, timestamp);
            chain_response(&chain).to_string()
        }

        Request::BcAddTx {
            mut chain,
            sender,
            recipient,
            amount,
        } => match Transaction::new(sender, recipient, amount) {
            Ok(tx) => {
                chain.add_transaction(tx);
                chain_response(&chain).to_string()
            }
            // Validation errors are shown to the visitor, so this path is a
            // feature of the demo rather than a failure.
            Err(e) => error_response(e),
        },

        Request::BcMineBegin { chain, timestamp } => {
            if chain.pending_transactions.is_empty() {
                return error_response("no pending transactions to mine");
            }
            let previous = chain.latest_block();
            let block = Block::new(
                previous.index + 1,
                chain.pending_transactions.clone(),
                previous.hash.clone(),
                timestamp.max(previous.timestamp),
            );
            serde_json::json!({ "ok": true, "block": block }).to_string()
        }

        Request::BcMineStep {
            mut block,
            difficulty,
            max_attempts,
        } => {
            // Bounded search: the browser stays responsive between calls.
            let outcome = block.mine_bounded(difficulty.min(6), max_attempts.min(2_000_000));
            let (found, attempts) = match outcome {
                MineOutcome::Found { attempts, .. } => (true, attempts),
                MineOutcome::Exhausted { attempts } => (false, attempts),
            };
            serde_json::json!({
                "ok": true,
                "found": found,
                "attempts": attempts,
                "block": block,
            })
            .to_string()
        }

        Request::BcMineCommit { mut chain, block } => {
            chain.chain.push(block);
            chain.pending_transactions.clear();
            chain_response(&chain).to_string()
        }

        Request::BcValidate { chain } => match chain.validate() {
            Ok(()) => serde_json::json!({ "ok": true, "valid": true }).to_string(),
            Err(e) => serde_json::json!({
                "ok": true,
                "valid": false,
                "error": e.to_string(),
            })
            .to_string(),
        },

        Request::BcTamper {
            mut chain,
            block_index,
            amount,
        } => {
            let Some(block) = chain.chain.get_mut(block_index) else {
                return error_response(format!("no block at index {block_index}"));
            };
            let Some(tx) = block.transactions.first_mut() else {
                return error_response(format!("block {block_index} has no transactions"));
            };
            tx.amount = amount;
            chain_response(&chain).to_string()
        }

        Request::BcHash {
            index,
            timestamp,
            previous_hash,
            nonce,
        } => {
            let hash = Block::calculate_hash(index, timestamp, &[], &previous_hash, nonce);
            serde_json::json!({ "ok": true, "hash": hash }).to_string()
        }

        // --- RESP ---
        Request::RespDecode { input } => {
            let bytes = unescape(&input);
            match decode(&bytes) {
                Ok(Some((value, used))) => serde_json::json!({
                    "ok": true,
                    "status": "complete",
                    "type": value.type_name(),
                    "used": used,
                    "total": bytes.len(),
                    "display": value.to_string(),
                    "tree": value_to_json(&value),
                    "reencoded": escape(&value.encode()),
                })
                .to_string(),
                Ok(None) => serde_json::json!({
                    "ok": true,
                    "status": "incomplete",
                    "total": bytes.len(),
                    "message": "valid so far, but the frame is not finished. More bytes are needed.",
                })
                .to_string(),
                Err(e) => serde_json::json!({
                    "ok": true,
                    "status": "invalid",
                    "total": bytes.len(),
                    "message": e.to_string(),
                })
                .to_string(),
            }
        }

        Request::RespEncode { args } => {
            let Some((name, rest)) = args.split_first() else {
                return error_response("no command given");
            };
            let command = Command::new(name).args(rest.iter().map(String::as_str));
            let bytes = command.encode();
            serde_json::json!({
                "ok": true,
                "escaped": escape(&bytes),
                "bytes": bytes.len(),
                "lines": String::from_utf8_lossy(&bytes)
                    .split("\r\n")
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect::<Vec<_>>(),
            })
            .to_string()
        }

        // --- compute ---
        Request::SumOfSquares { n } => match compute::sum_of_squares(n) {
            Ok(value) => serde_json::json!({
                "ok": true,
                "value": value.to_string(),
                "exceeds_u32": value > u32::MAX as u64,
            })
            .to_string(),
            // The whole point of the demo: overflow is a value, not a crash.
            Err(e) => serde_json::json!({
                "ok": true,
                "overflow": true,
                "error": e.to_string(),
            })
            .to_string(),
        },

        Request::CountPrimes { limit } => {
            // Bound the work so a stray zero cannot hang the page.
            let limit = limit.min(2_000_000);
            serde_json::json!({
                "ok": true,
                "limit": limit,
                "count": compute::count_primes(limit),
            })
            .to_string()
        }

        Request::IsPrime { n } => serde_json::json!({
            "ok": true,
            "prime": compute::is_prime(n),
        })
        .to_string(),
    }
}

/// Renders a decoded value as a JSON tree the page can draw.
fn value_to_json(value: &Value) -> serde_json::Value {
    use serde_json::json;

    match value {
        Value::SimpleString(s) => json!({ "kind": "simple", "value": s }),
        Value::Error(s) => json!({ "kind": "error", "value": s }),
        Value::Integer(i) => json!({ "kind": "integer", "value": i }),
        Value::BulkString(b) => json!({
            "kind": "bulk",
            "value": String::from_utf8_lossy(b),
            "bytes": b.len(),
        }),
        Value::Null => json!({ "kind": "null" }),
        Value::Boolean(b) => json!({ "kind": "boolean", "value": b }),
        Value::Double(d) => json!({ "kind": "double", "value": d.to_string() }),
        Value::BigNumber(s) => json!({ "kind": "bignum", "value": s }),
        Value::BlobError(b) => json!({
            "kind": "error",
            "value": String::from_utf8_lossy(b),
        }),
        Value::VerbatimString { format, text } => json!({
            "kind": "verbatim",
            "format": format,
            "value": text,
        }),
        Value::Array(items) => json!({
            "kind": "array",
            "items": items.iter().map(value_to_json).collect::<Vec<_>>(),
        }),
        Value::Set(items) => json!({
            "kind": "set",
            "items": items.iter().map(value_to_json).collect::<Vec<_>>(),
        }),
        Value::Push(items) => json!({
            "kind": "push",
            "items": items.iter().map(value_to_json).collect::<Vec<_>>(),
        }),
        Value::Map(pairs) => json!({
            "kind": "map",
            "items": pairs
                .iter()
                .map(|(k, v)| json!({ "key": value_to_json(k), "value": value_to_json(v) }))
                .collect::<Vec<_>>(),
        }),
    }
}

/// Turns `\r`, `\n`, `\t`, `\\`, `\0` and `\xNN` into the bytes they name.
fn unescape(input: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch != '\\' {
            let mut buf = [0u8; 4];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
            continue;
        }
        match chars.next() {
            Some('r') => out.push(b'\r'),
            Some('n') => out.push(b'\n'),
            Some('t') => out.push(b'\t'),
            Some('0') => out.push(0),
            Some('\\') => out.push(b'\\'),
            Some('x') => {
                let hex: String = chars.by_ref().take(2).collect();
                match u8::from_str_radix(&hex, 16) {
                    Ok(byte) => out.push(byte),
                    Err(_) => {
                        out.extend_from_slice(b"\\x");
                        out.extend_from_slice(hex.as_bytes());
                    }
                }
            }
            Some(other) => {
                out.push(b'\\');
                let mut buf = [0u8; 4];
                out.extend_from_slice(other.encode_utf8(&mut buf).as_bytes());
            }
            None => out.push(b'\\'),
        }
    }
    out
}

/// The inverse of [`unescape`], for showing wire bytes readably.
fn escape(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() + 8);
    for &byte in bytes {
        match byte {
            b'\r' => out.push_str("\\r"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(byte as char),
            other => out.push_str(&format!("\\x{other:02x}")),
        }
    }
    out
}
