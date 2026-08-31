//! An async Redis client built from the wire protocol up.
//!
//! Nothing here wraps an existing Redis crate. The RESP2/RESP3 codec, the
//! framing that turns a TCP byte stream back into replies, command
//! construction, pipelining and the connection pool are all implemented in this
//! crate.
//!
//! # Layers
//!
//! | Module | Responsibility |
//! | --- | --- |
//! | [`resp`] | The wire format: [`Value`], [`Command`], encoder and incremental decoder. Pure, no I/O. |
//! | [`connection`] | One TCP connection and the framing over it. |
//! | [`client`] | Typed commands that return Rust types. |
//! | [`pool`] | A bounded pool of reusable connections. |
//!
//! # Example
//!
//! ```no_run
//! use redis_client::{Client, Result};
//!
//! #[tokio::main]
//! async fn main() -> Result<()> {
//!     let mut client = Client::connect_url("redis://127.0.0.1:6379").await?;
//!
//!     client.set("greeting", "hello").await?;
//!     assert_eq!(client.get("greeting").await?.as_deref(), Some("hello"));
//!
//!     let hits = client.incr("page:views").await?;
//!     println!("{hits} views");
//!     Ok(())
//! }
//! ```
//!
//! # Pipelining
//!
//! Sending a batch in one write pays the network round trip once instead of
//! once per command:
//!
//! ```no_run
//! # use redis_client::{Client, Command, Result};
//! # async fn run(client: &mut Client) -> Result<()> {
//! let replies = client
//!     .pipeline(&[
//!         Command::new("SET").arg("a").arg("1"),
//!         Command::new("SET").arg("b").arg("2"),
//!         Command::new("MGET").arg("a").arg("b"),
//!     ])
//!     .await?;
//!
//! assert_eq!(replies.len(), 3);
//! # Ok(()) }
//! ```
//!
//! # Without a network
//!
//! The [`resp`] module has no dependency on Tokio or on sockets, so it builds
//! for `wasm32-unknown-unknown` and drives the protocol explorer on the project
//! site:
//!
//! ```text
//! cargo build --lib --no-default-features --target wasm32-unknown-unknown
//! ```

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

pub mod error;
pub mod resp;

#[cfg(feature = "net")]
pub mod client;
#[cfg(feature = "net")]
pub mod connection;
#[cfg(feature = "net")]
pub mod pool;

pub use error::{Error, ProtocolError, Result};
pub use resp::{decode, Command, IntoArg, Value};

#[cfg(feature = "net")]
pub use client::{Client, ConnectionInfo};
#[cfg(feature = "net")]
pub use connection::Connection;
#[cfg(feature = "net")]
pub use pool::{Pool, PooledConnection};
