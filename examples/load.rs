//! Tile load generator: concurrent keep-alive HTTP/1.1 connections requesting random tiles
//! of one layer, then throughput, latency quantiles and status counts.
//!
//!     cargo run --release --example load -- [base] [layer] [zmin-zmax] [connections] [seconds]
//!     cargo run --release --example load -- http://127.0.0.1:8080 cities 0-6 32 10
//!
//! Plain HTTP only (point it at planisphere directly, not through TLS).

#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "statistics and tile arithmetic on small numbers"
)]

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpStream;

struct Outcome {
    latencies: Vec<Duration>,
    statuses: BTreeMap<u16, u64>,
    bytes: u64,
    errors: u64,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let base = args.next().unwrap_or_else(|| "http://127.0.0.1:8080".into());
    let layer = args.next().unwrap_or_else(|| "cities".into());
    let zooms = args.next().unwrap_or_else(|| "0-6".into());
    let connections: usize = args.next().and_then(|v| v.parse().ok()).unwrap_or(32);
    let seconds: u64 = args.next().and_then(|v| v.parse().ok()).unwrap_or(10);
    let (zmin, zmax) = zooms.split_once('-').ok_or("zoom range is MIN-MAX")?;
    let (zmin, zmax): (u8, u8) = (zmin.parse()?, zmax.parse()?);
    let authority = base
        .strip_prefix("http://")
        .ok_or("base must be http://host:port")?
        .trim_end_matches('/')
        .to_owned();

    let deadline = Instant::now() + Duration::from_secs(seconds);
    let started = Instant::now();
    let workers: Vec<_> = (0..connections)
        .map(|worker| {
            let (authority, layer) = (authority.clone(), layer.clone());
            tokio::spawn(async move {
                run(&authority, &layer, (zmin, zmax), deadline, worker as u64).await
            })
        })
        .collect();
    let mut total =
        Outcome { latencies: Vec::new(), statuses: BTreeMap::new(), bytes: 0, errors: 0 };
    for worker in workers {
        let outcome = worker.await?;
        total.latencies.extend(outcome.latencies);
        for (status, n) in outcome.statuses {
            *total.statuses.entry(status).or_default() += n;
        }
        total.bytes += outcome.bytes;
        total.errors += outcome.errors;
    }
    let elapsed = started.elapsed().as_secs_f64();
    total.latencies.sort_unstable();
    let quantile = |q: f64| {
        let n = total.latencies.len();
        if n == 0 {
            return 0.0;
        }
        let i = ((q * n as f64).ceil() as usize).clamp(1, n) - 1;
        total.latencies[i].as_secs_f64() * 1000.0
    };
    println!("{layer} z{zmin}-{zmax}, {connections} connections, {elapsed:.1} s");
    println!(
        "  {} requests, {:.0} req/s, {:.1} MB/s, {} errors",
        total.latencies.len(),
        total.latencies.len() as f64 / elapsed,
        total.bytes as f64 / elapsed / 1e6,
        total.errors
    );
    println!(
        "  latency ms: p50 {:.2}  p90 {:.2}  p99 {:.2}  max {:.2}",
        quantile(0.5),
        quantile(0.9),
        quantile(0.99),
        quantile(1.0)
    );
    println!("  statuses: {:?}", total.statuses);
    Ok(())
}

/// One keep-alive connection issuing requests back to back until the deadline.
async fn run(
    authority: &str,
    layer: &str,
    (zmin, zmax): (u8, u8),
    deadline: Instant,
    seed: u64,
) -> Outcome {
    let mut outcome =
        Outcome { latencies: Vec::new(), statuses: BTreeMap::new(), bytes: 0, errors: 0 };
    let mut rng = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        // xorshift64*: deterministic per worker, no dependency.
        rng ^= rng >> 12;
        rng ^= rng << 25;
        rng ^= rng >> 27;
        rng.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    let mut conn: Option<BufReader<TcpStream>> = None;
    while Instant::now() < deadline {
        let zoom = zmin + (next() % u64::from(zmax - zmin + 1)) as u8;
        let side = 1u64 << zoom;
        let (col, row) = (next() % side, next() % side);
        let request = format!(
            "GET /tiles/{layer}/{zoom}/{col}/{row}.mvt HTTP/1.1\r\nHost: {authority}\r\n\r\n"
        );
        let started = Instant::now();
        let stream = if let Some(open) = conn.take() {
            open
        } else if let Ok(fresh) = TcpStream::connect(authority).await {
            BufReader::new(fresh)
        } else {
            outcome.errors += 1;
            continue;
        };
        match exchange(stream, &request).await {
            Ok((stream, status, bytes, keep_alive)) => {
                outcome.latencies.push(started.elapsed());
                *outcome.statuses.entry(status).or_default() += 1;
                outcome.bytes += bytes;
                if keep_alive {
                    conn = Some(stream);
                }
            }
            Err(_) => outcome.errors += 1,
        }
    }
    outcome
}

/// Send one request; read status, headers and a `content-length` body.
async fn exchange(
    mut stream: BufReader<TcpStream>,
    request: &str,
) -> std::io::Result<(BufReader<TcpStream>, u16, u64, bool)> {
    stream.get_mut().write_all(request.as_bytes()).await?;
    let mut line = String::new();
    stream.read_line(&mut line).await?;
    let status: u16 = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let (mut length, mut keep_alive) = (0u64, true);
    loop {
        line.clear();
        stream.read_line(&mut line).await?;
        let header = line.trim_end();
        if header.is_empty() {
            break;
        }
        let lower = header.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            length = v.trim().parse().unwrap_or(0);
        } else if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            return Err(std::io::Error::other("chunked responses are not supported"));
        } else if lower.starts_with("connection:") && lower.contains("close") {
            keep_alive = false;
        }
    }
    let mut body = vec![0; usize::try_from(length).unwrap_or(0)];
    stream.read_exact(&mut body).await?;
    Ok((stream, status, length, keep_alive))
}
