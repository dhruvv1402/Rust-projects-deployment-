//! A fixed-size async connection pool.
//!
//! Opening a TCP connection per operation is the usual way a Redis client
//! becomes the bottleneck it was meant to remove. The pool keeps a bounded set
//! of live connections and hands them out; callers wait when all of them are
//! busy, which also caps the load placed on the server.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, Semaphore};

use crate::client::ConnectionInfo;
use crate::connection::Connection;
use crate::error::{Error, Result};
use crate::resp::{Command, Value};

/// A pool of reusable connections.
///
/// Cloning is cheap and shares the same underlying pool.
#[derive(Debug, Clone)]
pub struct Pool {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    info: ConnectionInfo,
    idle: Mutex<VecDeque<Connection>>,
    /// Caps how many connections can exist at once. A permit is held for as
    /// long as a connection is checked out.
    permits: Arc<Semaphore>,
    max_size: usize,
}

impl Pool {
    /// Builds a pool of at most `max_size` connections.
    ///
    /// No connections are opened yet; call [`Pool::warm_up`] to open them
    /// eagerly.
    pub fn new(info: ConnectionInfo, max_size: usize) -> Self {
        let max_size = max_size.max(1);
        Self {
            inner: Arc::new(Inner {
                info,
                idle: Mutex::new(VecDeque::with_capacity(max_size)),
                permits: Arc::new(Semaphore::new(max_size)),
                max_size,
            }),
        }
    }

    /// Builds a pool from a `redis://` URL.
    pub fn from_url(url: &str, max_size: usize) -> Result<Self> {
        Ok(Self::new(ConnectionInfo::from_url(url)?, max_size))
    }

    /// The configured ceiling on live connections.
    pub fn max_size(&self) -> usize {
        self.inner.max_size
    }

    /// How many connections are currently idle in the pool.
    pub async fn idle_count(&self) -> usize {
        self.inner.idle.lock().await.len()
    }

    /// Opens `count` connections up front so the first requests do not pay for
    /// the handshake.
    pub async fn warm_up(&self, count: usize) -> Result<()> {
        let count = count.min(self.inner.max_size);
        let mut opened = Vec::with_capacity(count);
        for _ in 0..count {
            opened.push(self.checkout().await?);
        }
        // Dropping the guards returns every connection to the idle queue.
        drop(opened);
        Ok(())
    }

    /// Takes a connection, waiting if every one is busy.
    ///
    /// The returned guard puts the connection back when it is dropped.
    pub async fn checkout(&self) -> Result<PooledConnection> {
        let permit = self
            .inner
            .permits
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::PoolClosed)?;

        // Reuse an idle connection if one is waiting.
        let existing = self.inner.idle.lock().await.pop_front();

        let connection = match existing {
            Some(connection) => connection,
            None => open(&self.inner.info).await?,
        };

        Ok(PooledConnection {
            connection: Some(connection),
            pool: Arc::clone(&self.inner),
            _permit: permit,
        })
    }

    /// Takes a connection, giving up after `timeout`.
    pub async fn checkout_timeout(&self, timeout: Duration) -> Result<PooledConnection> {
        match tokio::time::timeout(timeout, self.checkout()).await {
            Ok(result) => result,
            Err(_) => Err(Error::Timeout(timeout)),
        }
    }

    /// Runs one command on a pooled connection.
    pub async fn execute(&self, command: &Command) -> Result<Value> {
        let mut guard = self.checkout().await?;
        guard.execute(command).await
    }
}

async fn open(info: &ConnectionInfo) -> Result<Connection> {
    let mut connection = match info.connect_timeout {
        Some(timeout) => Connection::connect_timeout(info.address(), timeout).await?,
        None => Connection::connect(info.address()).await?,
    };

    if let Some(password) = &info.password {
        connection.auth(info.username.as_deref(), password).await?;
    }
    if info.use_resp3 {
        connection.hello_resp3().await?;
    }
    if info.database != 0 {
        connection.select(info.database).await?;
    }
    Ok(connection)
}

/// A connection borrowed from a [`Pool`], returned on drop.
#[derive(Debug)]
pub struct PooledConnection {
    connection: Option<Connection>,
    pool: Arc<Inner>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl PooledConnection {
    /// Runs one command.
    pub async fn execute(&mut self, command: &Command) -> Result<Value> {
        let result = self.connection().execute(command).await;
        self.discard_if_broken(&result);
        result
    }

    /// Runs a batch of commands in one round trip.
    pub async fn pipeline(&mut self, commands: &[Command]) -> Result<Vec<Value>> {
        let result = self.connection().pipeline(commands).await;
        self.discard_if_broken(&result);
        result
    }

    fn connection(&mut self) -> &mut Connection {
        self.connection
            .as_mut()
            .expect("a checked-out connection is only taken on drop")
    }

    /// Drops the connection rather than recycling it after a transport failure.
    ///
    /// Returning a connection that failed mid-frame would leave unread bytes in
    /// its buffer and desynchronise whoever borrows it next. A server-side
    /// error is not a transport failure, so those keep the connection.
    fn discard_if_broken<T>(&mut self, result: &Result<T>) {
        let broken = matches!(
            result,
            Err(Error::Io(_)) | Err(Error::Protocol(_)) | Err(Error::ConnectionClosed)
        );
        if broken {
            self.connection = None;
        }
    }
}

impl Drop for PooledConnection {
    fn drop(&mut self) {
        let Some(connection) = self.connection.take() else {
            // Broken connection; the permit alone goes back, and the next
            // checkout opens a fresh socket.
            return;
        };

        let pool = Arc::clone(&self.pool);
        // Drop runs in a sync context, so the idle queue is refilled on a task.
        tokio::spawn(async move {
            let mut idle = pool.idle.lock().await;
            if idle.len() < pool.max_size {
                idle.push_back(connection);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A server that answers every command with `+OK`, counting connections.
    async fn ok_server() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&connections);

        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 1024];
                    while let Ok(n) = socket.read(&mut buf).await {
                        if n == 0 {
                            return;
                        }
                        // One reply per command in the batch.
                        let commands = buf[..n].iter().filter(|&&b| b == b'*').count().max(1);
                        for _ in 0..commands {
                            if socket.write_all(b"+OK\r\n").await.is_err() {
                                return;
                            }
                        }
                        let _ = socket.flush().await;
                    }
                });
            }
        });

        (addr, connections)
    }

    fn info_for(addr: &str) -> ConnectionInfo {
        let (host, port) = addr.rsplit_once(':').unwrap();
        ConnectionInfo {
            host: host.to_string(),
            port: port.parse().unwrap(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_connection_is_reused_rather_than_reopened() {
        let (addr, opened) = ok_server().await;
        let pool = Pool::new(info_for(&addr), 4);

        for _ in 0..5 {
            let mut guard = pool.checkout().await.unwrap();
            guard.execute(&Command::new("PING")).await.unwrap();
            drop(guard);
            // Let the drop task return the connection.
            tokio::task::yield_now().await;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        assert_eq!(
            opened.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the pool should have opened a single connection"
        );
    }

    #[tokio::test]
    async fn the_pool_never_exceeds_its_maximum() {
        let (addr, opened) = ok_server().await;
        let pool = Pool::new(info_for(&addr), 3);

        let mut guards = Vec::new();
        for _ in 0..3 {
            guards.push(pool.checkout().await.unwrap());
        }

        // A fourth checkout must wait rather than opening another socket.
        let waited = tokio::time::timeout(Duration::from_millis(150), pool.checkout()).await;
        assert!(waited.is_err(), "checkout should have blocked");

        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 3);
        drop(guards);
    }

    #[tokio::test]
    async fn a_waiting_checkout_proceeds_once_one_is_returned() {
        let (addr, _) = ok_server().await;
        let pool = Pool::new(info_for(&addr), 1);

        let guard = pool.checkout().await.unwrap();
        let pool2 = pool.clone();
        let waiter = tokio::spawn(async move { pool2.checkout().await.map(|_| ()) });

        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(guard);

        let result = tokio::time::timeout(Duration::from_secs(2), waiter).await;
        assert!(
            result.is_ok(),
            "the waiter should have been handed a connection"
        );
    }

    #[tokio::test]
    async fn concurrent_users_share_the_pool() {
        let (addr, opened) = ok_server().await;
        let pool = Pool::new(info_for(&addr), 4);

        let mut tasks = Vec::new();
        for _ in 0..20 {
            let pool = pool.clone();
            tasks.push(tokio::spawn(async move {
                let mut guard = pool.checkout().await.unwrap();
                guard.execute(&Command::new("PING")).await.unwrap()
            }));
        }

        for task in tasks {
            assert_eq!(task.await.unwrap(), Value::SimpleString("OK".into()));
        }
        assert!(
            opened.load(std::sync::atomic::Ordering::SeqCst) <= 4,
            "the pool opened more connections than its maximum"
        );
    }

    #[tokio::test]
    async fn warm_up_opens_connections_ahead_of_time() {
        let (addr, opened) = ok_server().await;
        let pool = Pool::new(info_for(&addr), 5);

        pool.warm_up(3).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(pool.idle_count().await, 3);
    }

    #[tokio::test]
    async fn max_size_is_never_zero() {
        let (addr, _) = ok_server().await;
        assert_eq!(Pool::new(info_for(&addr), 0).max_size(), 1);
    }
}
