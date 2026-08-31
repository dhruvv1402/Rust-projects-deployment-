//! A tour of the client against a live server.
//!
//! Start Redis first:
//!
//! ```text
//! docker run --rm -p 6379:6379 redis:7
//! cargo run --example basics
//! ```

use std::time::Duration;

use redis_client::{Client, Command, Pool, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let url = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "redis://127.0.0.1:6379".to_string());

    let mut client = Client::connect_url(&url).await?;
    println!("connected to {url} in {:?}\n", client.ping().await?);

    // --- strings ---
    client.set("demo:greeting", "hello from rust").await?;
    println!(
        "GET demo:greeting -> {:?}",
        client.get("demo:greeting").await?
    );

    // A missing key is None rather than an error.
    println!(
        "GET demo:absent   -> {:?}",
        client.get("demo:absent").await?
    );

    // --- counters ---
    client.del(&["demo:hits"]).await?;
    for _ in 0..3 {
        client.incr("demo:hits").await?;
    }
    println!(
        "INCR demo:hits    -> {}",
        client.incr_by("demo:hits", 10).await?
    );

    // --- expiry ---
    client
        .set_ex("demo:session", "token", Duration::from_secs(60))
        .await?;
    println!(
        "TTL demo:session  -> {:?}",
        client.ttl("demo:session").await?
    );

    // SET NX is the primitive behind a lock: only the first caller wins.
    client.del(&["demo:lock"]).await?;
    println!(
        "SET NX first      -> {}",
        client.set_nx("demo:lock", "a").await?
    );
    println!(
        "SET NX second     -> {}",
        client.set_nx("demo:lock", "b").await?
    );

    // --- lists ---
    client.del(&["demo:queue"]).await?;
    client.rpush("demo:queue", &["one", "two", "three"]).await?;
    println!(
        "LRANGE demo:queue -> {:?}",
        client.lrange("demo:queue", 0, -1).await?
    );
    println!(
        "LPOP demo:queue   -> {:?}",
        client.lpop("demo:queue").await?
    );

    // --- hashes ---
    client.del(&["demo:user"]).await?;
    client.hset("demo:user", "name", "Dhruv").await?;
    client.hset("demo:user", "language", "Rust").await?;
    println!(
        "HGETALL demo:user -> {:?}",
        client.hgetall("demo:user").await?
    );

    // --- pipelining ---
    let replies = client
        .pipeline(&[
            Command::new("SET").arg("demo:a").arg(1),
            Command::new("SET").arg("demo:b").arg(2),
            Command::new("MGET").arg("demo:a").arg("demo:b"),
        ])
        .await?;
    println!("\npipelined 3 commands in one round trip:");
    for reply in &replies {
        println!("  {reply}");
    }

    // --- pool ---
    let pool = Pool::from_url(&url, 4)?;
    pool.warm_up(4).await?;

    let mut tasks = Vec::new();
    for i in 0..20 {
        let pool = pool.clone();
        tasks.push(tokio::spawn(async move {
            let mut conn = pool.checkout().await?;
            conn.execute(&Command::new("SET").arg(format!("demo:pool:{i}")).arg(i))
                .await
        }));
    }
    let succeeded = futures_count(tasks).await;
    println!(
        "\n{succeeded}/20 pooled writes succeeded over {} connections",
        pool.max_size()
    );

    // --- server info ---
    let info = client.info().await?;
    if let Some(version) = info.get("redis_version") {
        println!("\nserver version {version}");
    }
    println!("keys in db: {}", client.dbsize().await?);

    // Clean up after ourselves.
    let keys = client.scan_all(Some("demo:*")).await?;
    if !keys.is_empty() {
        let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
        println!("removed {} demo keys", client.del(&refs).await?);
    }

    Ok(())
}

async fn futures_count(tasks: Vec<tokio::task::JoinHandle<Result<redis_client::Value>>>) -> usize {
    let mut ok = 0;
    for task in tasks {
        if matches!(task.await, Ok(Ok(_))) {
            ok += 1;
        }
    }
    ok
}
