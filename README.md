# planisphere

A map server for **PostGIS**. Write your layers as SQL functions; planisphere serves them
as vector tiles, OGC API Tiles and WMS images. No mapfiles, no GDAL, no GUI.

- **Vector tiles** (MVT) with TileJSON
- **OGC API - Tiles** and **WMS 1.3.0 / 1.1.1**, both passing the OGC conformance suites
- **Per-tenant access** with JWTs and PostgreSQL row-level security
- **Live maps**: layers reload on DDL, clients repaint when data changes
- **Geocoding** from OpenStreetMap addresses, for the countries you pick
- A live `/status` dashboard, Prometheus metrics and an admin MCP endpoint

Requires PostgreSQL 18 with PostGIS 3.6.

## Try it

```sh
docker compose up --build
```

Open <http://127.0.0.1:8080/viewer> for a map of the demo layers, and
<http://127.0.0.1:8080/status> to see the server.

## Install

```sh
cargo install planisphere
```

Or in a Ruby or Rails app, which gets a precompiled binary (`arm64-darwin`, `aarch64-linux`)
plus token signing, map repaints and a client; see [Ruby and Rails](docs/ruby.md):

```ruby
gem 'planisphere'
```

On other platforms, point `PLANISPHERE_EXECUTABLE` at a `cargo install`ed binary.

A container image builds from the [`Dockerfile`](Dockerfile).

## Use it

**1. Point it at your database.** A minimal `planisphere.toml`:

```toml
listen = "127.0.0.1:8080"

[database]
url = "postgres://planisphere@localhost/gis"

[tiles]
schemas = ["tiles"]
```

**2. Write a layer.** Any function `(z, x, y) RETURNS bytea` in those schemas is a layer:

```sql
CREATE FUNCTION tiles.roads(z integer, x integer, y integer)
RETURNS bytea LANGUAGE sql STABLE PARALLEL SAFE AS $$
  SELECT ST_AsMVT(t, 'roads', 4096, 'geom') FROM (
    SELECT name, ST_AsMVTGeom(geom, ST_TileEnvelope(z, x, y), 4096, 64) AS geom
    FROM roads
    WHERE geom && ST_TileEnvelope(z, x, y, margin => 64.0 / 4096)
  ) t WHERE geom IS NOT NULL
$$;

COMMENT ON FUNCTION tiles.roads(integer, integer, integer) IS '{"public": true}';
```

Functions written for Martin or pg_tileserv work unchanged.

**3. Run it.**

```sh
planisphere check   # verifies the database and lists the layers it found
planisphere serve
```

Your layer is now at `/tiles/roads/{z}/{x}/{y}.mvt`, at `/wms`, and on `/viewer`.

## Commands

| Command | |
|---|---|
| `serve` | run the map server |
| `check` | validate the config and list layers and extensions |
| `worker` | run scheduled jobs (the geocoder sync) |
| `geocoder sync` | load OpenStreetMap addresses once |
| `token` | mint a signed token for development |

`-c <file>` picks the config (default `planisphere.toml`, or `$PLANISPHERE_CONFIG`).

## Endpoints

| Path | |
|---|---|
| `/tiles`, `/tiles/{layer}.json`, `/tiles/{layer}/{z}/{x}/{y}.mvt` | layers, TileJSON, vector tiles |
| `/`, `/collections/…`, `/tileMatrixSets/…` | OGC API - Tiles |
| `/wms` | `GetCapabilities`, `GetMap`, `GetFeatureInfo`, `GetLegendGraphic` |
| `/fonts/{fontstack}/{range}.pbf` | glyphs for MapLibre styles |
| `/functions/{name}` | query functions |
| `/events` | live change events (SSE) |
| `/viewer` | MapLibre map of every layer |
| `/status`, `/metrics`, `/health`, `/ready` | dashboard, Prometheus, probes |
| `/mcp` | admin MCP endpoint |

## Documentation

- [Configuration](docs/configuration.md): every option, database TLS, RDS IAM
- [Layers and query functions](docs/layers.md): the function contracts, metadata, live reload
- [Authentication, live updates and caching](docs/auth.md): JWTs, row-level security, `/events`
- [WMS](docs/wms.md): styling, labels, icons, legends
- [Geocoder](docs/geocoder.md): address search, the worker, disk space
- [Operations](docs/operations.md): metrics, admission control, MCP tools, performance
- [Ruby and Rails](docs/ruby.md): tokens, map repaints, the client, the install generator
- [Development](docs/development.md): tests, conformance suites, fault injection

## License

MIT
