# Redis-Client-RUST

An async Redis client written from the wire protocol up: a hand-written
RESP2/RESP3 codec, correct stream framing over TCP, a typed command surface,
pipelining and a bounded connection pool.

No Redis crate is wrapped here. The protocol parsing, the framing, command
encoding and the pool are all implemented in this repository.

## Quick start

```rust
use redis_client::{Client, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let mut client = Client::connect_url("redis://127.0.0.1:6379").await?;

    client.set("greeting", "hello").await?;
    assert_eq!(client.get("greeting").await?.as_deref(), Some("hello"));

    println!("{} views", client.incr("page:views").await?);
    Ok(())
}
```

```bash
docker run --rm -p 6379:6379 redis:7   # a server to talk to
cargo run --example basics
```

## The CLI

```bash
cargo build --release
RC=./target/release/redis-cli-rs

$RC repl                          # interactive prompt
$RC run SET greeting "hello"      # one command
$RC bench --count 5000            # sequential vs pipelined
$RC pool-demo --connections 8 --requests 200
```

Two subcommands need no server at all, because the codec is independent of the
network:

```console
$ redis-cli-rs encode SET greeting "hello world"
command SET with 2 argument(s)
45 bytes on the wire

*3\r\n$3\r\nSET\r\n$8\r\ngreeting\r\n$11\r\nhello world\r\n

$ redis-cli-rs inspect '*2\r\n$3\r\nfoo\r\n:42\r\n'
decoded array
used    18 of 18 bytes

value
1) "foo"
2) (integer) 42

$ redis-cli-rs inspect '$10\r\nabc'
incomplete: this is a partial frame, more bytes are needed
```

## Architecture

| Module | Responsibility |
| --- | --- |
| `resp.rs` | `Value`, `Command`, the encoder and the incremental decoder. Pure: no I/O, no clock. |
| `connection.rs` | One TCP connection and the framing over it. |
| `client.rs` | Typed commands returning ordinary Rust types. |
| `pool.rs` | A bounded pool of reusable connections. |
| `error.rs` | `ProtocolError` and `Error`. |

### The protocol

Every RESP frame starts with one byte naming its type and ends with `\r\n`:

| Byte | Type | Example |
| --- | --- | --- |
| `+` | Simple string | `+OK\r\n` |
| `-` | Error | `-ERR unknown command\r\n` |
| `:` | Integer | `:1000\r\n` |
| `$` | Bulk string | `$6\r\nfoobar\r\n`, null is `$-1\r\n` |
| `*` | Array | `*2\r\n$3\r\nfoo\r\n$3\r\nbar\r\n` |

RESP3 adds `_` null, `#` boolean, `,` double, `(` big number, `!` blob error,
`=` verbatim string, `%` map, `~` set and `>` push. All are implemented, and
`HELLO 3` negotiates them.

### Framing is the hard part

TCP delivers a byte stream with no message boundaries. One `read` may return
half a reply, or three replies at once. The decoder is therefore incremental:

```rust
pub fn decode(input: &[u8]) -> Result<Option<(Value, usize)>, ProtocolError>
```

`Ok(None)` means "this is a valid prefix, send me more bytes" rather than an
error, and a success reports exactly how many bytes were consumed so the
connection can drain that much and keep the remainder for the next frame. The
test suite feeds every prefix of a multi-frame buffer through the decoder to
prove a split at any byte offset is handled.

### Pipelining

`pipeline` writes a batch of commands in a single syscall and then reads one
reply each, paying the network round trip once for the whole batch:

```rust
let replies = client.pipeline(&[
    Command::new("SET").arg("a").arg(1),
    Command::new("SET").arg("b").arg(2),
    Command::new("MGET").arg("a").arg("b"),
]).await?;
```

`redis-cli-rs bench` measures the difference against a live server.

### Pooling

`Pool` keeps a bounded set of live connections behind a semaphore. Callers wait
when all of them are busy, which caps load on the server as well as reusing
sockets. A connection that fails on transport is dropped instead of recycled: a
socket that died mid-frame has stale bytes buffered and would desynchronise the
next borrower. A server-side error such as `WRONGTYPE` is not a transport
failure, so those connections are kept.

### Hostile input

The decoder refuses input designed to exhaust the process rather than trusting
declared lengths:

- nesting deeper than 32 levels, which would otherwise recurse until the stack
  gave out
- bulk strings above 512 MiB
- aggregates declaring more than 1,048,576 elements

## Commands implemented

**Strings** GET, SET, SET EX, SET NX, MGET, INCR, INCRBY, DECR, APPEND
**Keys** DEL, EXISTS, EXPIRE, TTL, PERSIST, KEYS, SCAN, TYPE
**Lists** LPUSH, RPUSH, LPOP, LRANGE, LLEN
**Hashes** HSET, HGET, HGETALL, HDEL
**Server** PING, ECHO, INFO, DBSIZE, FLUSHDB, SELECT, AUTH, HELLO

Anything not listed is still reachable:

```rust
client.command(Command::new("ZADD").arg("scores").arg(99).arg("dhruv")).await?;
```

## Testing

```bash
cargo test    # 63 tests
```

The connection and pool tests spin up scripted TCP servers on ephemeral ports,
so the framing, pipelining and pooling paths are exercised over real sockets
without needing Redis installed. They cover replies split across packets,
several replies arriving in one packet, mid-frame disconnects, buffer growth
past 64 KiB, pool reuse, pool saturation and concurrent checkout.

## Building without a network

The `resp` module has no dependency on Tokio or on sockets:

```bash
cargo build --lib --no-default-features --target wasm32-unknown-unknown
```

That is what runs the RESP explorer in the browser on the project site.

## Design notes

- **The protocol is parsed here, not delegated.** No Redis crate is wrapped: the
  RESP2 and RESP3 grammars are implemented directly, which is the point of the
  project.
- **Decoding is incremental.** TCP has no message boundaries, so one `read` may
  hand back half a reply or three replies at once. `decode` returns
  `Ok(None)` for a valid-but-incomplete prefix, and on success reports how many
  bytes it consumed so the connection can drain one frame and keep the rest. The
  suite feeds every prefix of a multi-frame buffer through it, proving a split at
  any byte offset is handled.
- **Timeouts race real work.** A timeout is only meaningful when it competes
  against the operation it is bounding; racing it against another timer makes the
  slower arm unreachable dead code.
- **The pool is bounded.** Connections are capped and handed back on drop, so a
  burst of callers queues instead of opening sockets without limit.
- **The core carries no I/O.** Tokio and sockets sit behind the `net` feature, so
  the codec compiles for `wasm32-unknown-unknown` and the protocol inspector runs
  in a browser with no server at all.

63 tests cover the above, including scripted TCP servers that split replies
across packets and disconnect mid-frame, with CI across Linux, macOS and Windows.


## License

MIT. See [LICENSE](LICENSE).
