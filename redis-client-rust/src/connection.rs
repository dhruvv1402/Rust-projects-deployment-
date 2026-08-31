//! A single TCP connection, and the framing that turns a byte stream into
//! RESP values.
//!
//! TCP gives no message boundaries: one `read` may return half a reply, or three
//! replies at once. [`Connection`] keeps a buffer and repeatedly asks the
//! decoder whether a complete frame is present, reading more only when it is
//! not. That is the piece most hand-rolled clients get wrong.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter};
use tokio::net::{TcpStream, ToSocketAddrs};

use crate::error::{Error, Result};
use crate::resp::{decode, Command, Value};

/// Initial size of the read buffer. Grows as needed.
const READ_BUFFER_CAPACITY: usize = 8 * 1024;

/// One connection to a Redis server.
#[derive(Debug)]
pub struct Connection {
    stream: BufWriter<TcpStream>,
    buffer: Vec<u8>,
    /// How much of `buffer` currently holds unparsed bytes.
    filled: usize,
}

impl Connection {
    /// Opens a connection to `addr`, for example `"127.0.0.1:6379"`.
    pub async fn connect(addr: impl ToSocketAddrs) -> Result<Self> {
        let stream = TcpStream::connect(addr).await?;
        // Redis is a request/response protocol over many small messages, so
        // Nagle buffering only adds latency.
        stream.set_nodelay(true)?;
        Ok(Self::from_stream(stream))
    }

    /// Opens a connection, giving up after `timeout`.
    pub async fn connect_timeout(addr: impl ToSocketAddrs, timeout: Duration) -> Result<Self> {
        match tokio::time::timeout(timeout, Self::connect(addr)).await {
            Ok(result) => result,
            Err(_) => Err(Error::Timeout(timeout)),
        }
    }

    /// Wraps an already-open stream.
    pub fn from_stream(stream: TcpStream) -> Self {
        Self {
            stream: BufWriter::new(stream),
            buffer: vec![0; READ_BUFFER_CAPACITY],
            filled: 0,
        }
    }

    /// Sends one command and waits for its reply.
    ///
    /// Server errors are surfaced as [`Error::Server`] rather than returned as
    /// a `Value`, so `?` propagates them like any other failure.
    pub async fn execute(&mut self, command: &Command) -> Result<Value> {
        let value = self.execute_raw(command).await?;
        match value {
            Value::Error(message) => Err(Error::Server(message)),
            Value::BlobError(bytes) => {
                Err(Error::Server(String::from_utf8_lossy(&bytes).into_owned()))
            }
            other => Ok(other),
        }
    }

    /// Sends one command and returns the reply as-is, including error frames.
    pub async fn execute_raw(&mut self, command: &Command) -> Result<Value> {
        self.write_all(&command.encode()).await?;
        self.read_frame().await
    }

    /// Sends many commands in a single write, then collects one reply each.
    ///
    /// This is pipelining: the round-trip cost is paid once for the whole batch
    /// instead of once per command, which is the single biggest win available
    /// against a remote server.
    ///
    /// Replies come back in request order. Server errors are returned in place
    /// as `Value::Error` rather than failing the batch, so one bad command does
    /// not hide the results of the others.
    pub async fn pipeline(&mut self, commands: &[Command]) -> Result<Vec<Value>> {
        if commands.is_empty() {
            return Ok(Vec::new());
        }

        let mut out = Vec::with_capacity(commands.len() * 32);
        for command in commands {
            command.encode_into(&mut out);
        }
        self.write_all(&out).await?;

        let mut replies = Vec::with_capacity(commands.len());
        for _ in 0..commands.len() {
            replies.push(self.read_frame().await?);
        }
        Ok(replies)
    }

    async fn write_all(&mut self, bytes: &[u8]) -> Result<()> {
        self.stream.write_all(bytes).await?;
        // BufWriter would otherwise sit on the request while we wait for a
        // reply that can never arrive: a self-inflicted deadlock.
        self.stream.flush().await?;
        Ok(())
    }

    /// Reads until one complete frame is available, then removes it from the
    /// buffer.
    pub async fn read_frame(&mut self) -> Result<Value> {
        loop {
            // Try to satisfy the read from what we already have.
            if self.filled > 0 {
                if let Some((value, used)) = decode(&self.buffer[..self.filled])? {
                    self.consume(used);
                    return Ok(value);
                }
            }

            // Not enough bytes yet. Make room and read more.
            if self.filled == self.buffer.len() {
                self.buffer.resize(self.buffer.len() * 2, 0);
            }

            let n = self.stream.read(&mut self.buffer[self.filled..]).await?;
            if n == 0 {
                return if self.filled == 0 {
                    Err(Error::ConnectionClosed)
                } else {
                    // A half-written frame followed by EOF is a protocol fault,
                    // not a clean shutdown.
                    Err(Error::Protocol(crate::error::ProtocolError::Malformed {
                        reason: "connection closed mid-frame".into(),
                    }))
                };
            }
            self.filled += n;
        }
    }

    /// Drops `used` bytes from the front of the buffer, keeping any bytes that
    /// belong to the next frame.
    fn consume(&mut self, used: usize) {
        if used == self.filled {
            self.filled = 0;
        } else {
            self.buffer.copy_within(used..self.filled, 0);
            self.filled -= used;
        }
    }

    /// `PING`, used as a liveness check.
    pub async fn ping(&mut self) -> Result<()> {
        self.execute(&Command::new("PING")).await.map(|_| ())
    }

    /// Authenticates with `AUTH`, optionally with a username (Redis 6 ACLs).
    pub async fn auth(&mut self, username: Option<&str>, password: &str) -> Result<()> {
        let command = match username {
            Some(user) => Command::new("AUTH").arg(user).arg(password),
            None => Command::new("AUTH").arg(password),
        };
        match self.execute(&command).await {
            Ok(_) => Ok(()),
            Err(Error::Server(message)) => Err(Error::Auth(message)),
            Err(other) => Err(other),
        }
    }

    /// Selects a numbered database.
    pub async fn select(&mut self, db: u32) -> Result<()> {
        self.execute(&Command::new("SELECT").arg(db))
            .await
            .map(|_| ())
    }

    /// Switches the connection to RESP3 with `HELLO 3`.
    ///
    /// Servers older than Redis 6 do not know `HELLO`, so a failure here is
    /// reported rather than treated as fatal by the caller.
    pub async fn hello_resp3(&mut self) -> Result<Value> {
        self.execute(&Command::new("HELLO").arg(3)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use tokio::net::TcpListener;

    /// Starts a fake server that replies with `script` and returns what it read.
    async fn fake_server(script: Vec<u8>) -> (String, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut received = vec![0u8; 4096];

            let n = socket.read(&mut received).await.unwrap();
            received.truncate(n);

            socket.write_all(&script).await.unwrap();
            socket.flush().await.unwrap();
            received
        });

        (addr, handle)
    }

    #[tokio::test]
    async fn sends_a_command_and_reads_the_reply() {
        let (addr, server) = fake_server(b"+PONG\r\n".to_vec()).await;
        let mut conn = Connection::connect(&addr).await.unwrap();

        let reply = conn.execute(&Command::new("PING")).await.unwrap();
        assert_eq!(reply, Value::SimpleString("PONG".into()));
        assert_eq!(server.await.unwrap(), b"*1\r\n$4\r\nPING\r\n");
    }

    #[tokio::test]
    async fn server_errors_become_rust_errors() {
        let (addr, _server) = fake_server(b"-WRONGTYPE not a list\r\n".to_vec()).await;
        let mut conn = Connection::connect(&addr).await.unwrap();

        match conn.execute(&Command::new("LPUSH").arg("k").arg("v")).await {
            Err(Error::Server(message)) => assert!(message.starts_with("WRONGTYPE")),
            other => panic!("expected a server error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_reply_split_across_packets_is_reassembled() {
        // The framing has to survive a reply arriving in pieces.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();

        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut scratch = vec![0u8; 1024];
            let _ = socket.read(&mut scratch).await.unwrap();

            for chunk in [&b"$1"[..], b"1\r\nhello ", b"world\r\n"] {
                socket.write_all(chunk).await.unwrap();
                socket.flush().await.unwrap();
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        });

        let mut conn = Connection::connect(&addr).await.unwrap();
        let reply = conn.execute(&Command::new("GET").arg("k")).await.unwrap();
        assert_eq!(reply, Value::bulk("hello world"));
    }

    #[tokio::test]
    async fn several_replies_in_one_packet_are_split_apart() {
        let (addr, server) = fake_server(b"+OK\r\n:42\r\n$3\r\nabc\r\n".to_vec()).await;
        let mut conn = Connection::connect(&addr).await.unwrap();

        let replies = conn
            .pipeline(&[
                Command::new("SET").arg("k").arg("v"),
                Command::new("INCR").arg("n"),
                Command::new("GET").arg("k"),
            ])
            .await
            .unwrap();

        assert_eq!(
            replies,
            vec![
                Value::SimpleString("OK".into()),
                Value::Integer(42),
                Value::bulk("abc"),
            ]
        );

        // All three commands must have gone out in a single write.
        let sent = server.await.unwrap();
        assert_eq!(
            sent,
            b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$1\r\nv\r\n\
              *2\r\n$4\r\nINCR\r\n$1\r\nn\r\n\
              *2\r\n$3\r\nGET\r\n$1\r\nk\r\n"
        );
    }

    #[tokio::test]
    async fn a_closed_connection_is_reported() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            drop(socket);
        });

        let mut conn = Connection::connect(&addr).await.unwrap();
        assert!(conn.execute(&Command::new("PING")).await.is_err());
    }

    #[tokio::test]
    async fn an_empty_pipeline_does_no_work() {
        let (addr, _server) = fake_server(Vec::new()).await;
        let mut conn = Connection::connect(&addr).await.unwrap();
        assert_eq!(conn.pipeline(&[]).await.unwrap(), Vec::new());
    }

    #[tokio::test]
    async fn a_reply_larger_than_the_buffer_grows_it() {
        let payload = "x".repeat(64 * 1024);
        let script = format!("${}\r\n{}\r\n", payload.len(), payload).into_bytes();
        let (addr, _server) = fake_server(script).await;

        let mut conn = Connection::connect(&addr).await.unwrap();
        let reply = conn.execute(&Command::new("GET").arg("big")).await.unwrap();
        assert_eq!(reply, Value::bulk(payload));
    }
}
