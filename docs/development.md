# Development

Run against the compose database:

```sh
docker compose up -d postgis
cargo run -- -c planisphere.example.toml serve
```

```sh
cargo test
cargo clippy --all-targets
bundle exec rake test           # gem stub
bundle exec rake native:build   # platform gem for this machine, into pkg/
dev/cite-tiles.sh   # OGC API - Tiles conformance suite (Docker, amd64 image)
dev/cite-wms.sh     # WMS 1.3.0 suite: loads the CITE dataset into schema `cite`, runs it
```

## Fault injection

A debug build with the `chaos` feature injects faults into tile queries, for hardening
drills. Release builds refuse the feature, so it never reaches a binary or a gem.

```sh
cargo run --features chaos -- -c planisphere.example.toml serve
```

It adds three MCP tools (MCP must be enabled):

| Tool | |
|---|---|
| `chaos_arm` | for `seconds` (at most 3600), make `percent` of one layer's tile queries `raise` (fail like a lost connection), `delay` (run `delay_ms` late, holding their slot) or `garble` (succeed with a body that isn't a tile) |
| `chaos_disarm` | end one layer's experiment, or all of them |
| `chaos_status` | live experiments, with what is left of each |

Faults run inside the admission gate and the circuit breaker, so they get the same
reaction a real fault would: five `raise` failures open the circuit for every layer, and a
`delay` longer than the queue target makes CoDel shed. A garbled tile is cached like a
real one until it is evicted or the catalog reloads. `examples/load.rs` drives the traffic.
