# Operations

## Metrics

`/metrics` serves Prometheus text format. It is not rate-limited and needs no token. It
includes:

- tile requests by outcome;
- cache hits, misses, entries and bytes;
- circuit state and pool use;
- open event streams and delivered events, and whether the `LISTEN` connection behind them
  and hot reload is up (`planisphere_listener_connected`);
- catalog reloads and generation;
- `planisphere_tile_db_seconds{layer}`, a histogram of database time per layer (cache
  misses only).

### Admission control

How many tile queries run at once is learned, not configured:

- **The limit** starts at one query per pooled connection. It grows by one each time a
  query succeeds with every slot busy, up to `database.breaker.max_concurrency`
  (default 4 per pooled connection). It drops to three quarters on overload: a pool
  wait timeout, a statement timeout, or a lost connection. Latency alone doesn't move
  it, because layers legitimately differ a hundredfold.
- **Requests over the limit wait** instead of failing, because a map view asks for dozens
  of tiles at once and MapLibre doesn't retry a refused tile. They're served in arrival
  order, so a new request never overtakes one already waiting. CoDel watches those waits:
  a burst passes, but once waits stay above `tiles.queue_target_ms` for a whole
  `tiles.queue_interval_ms`, requests are shed with `503` and `Retry-After`. No request
  waits longer than `tiles.queue_max_wait_ms`.
- **Visibility:** `/status` and `/metrics` show the limit, the queries running and the
  count shed (`planisphere_tile_concurrency_limit`,
  `planisphere_tile_queries_in_flight`, `planisphere_tiles_total{outcome="shed"}`).

Tile queries slower than `tiles.slow_ms` (default 1000 ms) are logged with the layer and
z/x/y.

## Admin MCP endpoint

`/mcp` serves [MCP](https://modelcontextprotocol.io) tools:

| Tool | |
|---|---|
| `status` | the `/status` snapshot: circuit, pool, counters, layers, extensions |
| `list_layers`, `describe_layer` | layer metadata, including the function's SQL source |
| `probe_tile` | render one tile through the circuit breaker and time it |
| `hot_tiles` | the most requested tiles since start (Space-Saving heavy hitters over 64 counters, with each count's possible overestimate): candidates to pre-render or cache longer |
| `layer_stats` | per-layer tile timings (count, mean, t-digest p50/p95/p99, max) beside `pg_stat_statements` for the same query (calls, mean, stddev, max, rows, cache hit ratio), slowest first. The database side needs `pg_stat_statements`, which RDS preloads by default |
| `diagnose_layer` | a behavior tree: describe the layer, probe its centre tile at min/mid/max zoom in parallel, then ask the client's model for an assessment (skipped if the client can't sample) |
| `reload` | rediscover layers and extensions now, and report what changed |

On a loopback listener no token is needed. On any other address planisphere refuses to start
without a bearer token in `$PLANISPHERE_MCP_TOKEN` (or set `mcp.enabled = false`).

```sh
claude mcp add --transport http planisphere http://127.0.0.1:8080/mcp
```

## Extensions

PostGIS is the only requirement. planisphere also detects the established extensions it can
build on: h3, pgRouting, pgvector, pg_cron, pg_partman, pgTAP, hypopg, pg_repack and others.
Features use these rather than reimplementing them. Every extension on the list is available
on Amazon RDS for PostgreSQL 18, so nothing locks you out of managed Postgres (which is why
TimescaleDB is not on the list). `planisphere check`, `/status` and the MCP `status` tool show
what is installed, what could be, and version caveats. For example, pgRouting 4.x removed
`pgr_createTopology`, which RDS's 3.8 still has.

## Performance

`examples/load.rs` drives keep-alive HTTP/1.1 connections at random tiles of one layer:

```sh
cargo run --release --example load -- http://127.0.0.1:8080 cities 0-6 32 10
```

Indicative numbers: an 8-core Apple M1, PostgreSQL 18 in Docker on the same machine, 32
connections, a 16-connection pool, rate limiting off.

| layer | tile cache | throughput | p50 | p99 |
|---|---|---|---|---|
| `cities` (points), z0–6 | off | 17,000 req/s | 1.7 ms | 3.9 ms |
| `hexbins` (generated polygons), z0–5 | off | 1,000 req/s | 31 ms | 51 ms |
| `cities` | on | 129,000 req/s | 0.23 ms | 0.53 ms |
| `hexbins` | on | 93,000 req/s | 0.27 ms | 0.58 ms |

Uncached throughput is whatever the tile functions allow: `hexbins` builds its hexagons per
request. The MCP `layer_stats` tool shows which layer spends where.

