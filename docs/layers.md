# Layers and query functions

## Layers are SQL functions

Any function in a configured schema with this signature becomes a layer, named after the function:

```sql
fn(z integer, x integer, y integer [, query json | jsonb]) RETURNS bytea
```

It's the same contract as Martin and pg_tileserv, so existing functions work unchanged:

```sql
CREATE FUNCTION tiles.roads(z integer, x integer, y integer)
RETURNS bytea LANGUAGE sql STABLE PARALLEL SAFE AS $$
  SELECT ST_AsMVT(t, 'roads', 4096, 'geom') FROM (
    SELECT name, ST_AsMVTGeom(geom, ST_TileEnvelope(z, x, y), 4096, 64) AS geom
    FROM roads
    WHERE geom && ST_TileEnvelope(z, x, y, margin => 64.0 / 4096)
  ) t WHERE geom IS NOT NULL
$$;

COMMENT ON FUNCTION tiles.roads(integer, integer, integer) IS
  '{"description": "Road network", "minzoom": 4, "maxzoom": 16,
    "vector_layers": [{"id": "roads", "fields": {"name": "String"}}]}';
```

- **Metadata** is optional JSON in the function comment: `title`, `description`,
  `attribution`, `minzoom`, `maxzoom` (≤ 24), `bounds` (WGS84 `[w, s, e, n]`; a
  single-point extent is widened by 0.0001°), `vector_layers`. A plain-text comment
  becomes the description.
- **Query parameters** reach the optional `query` argument as JSON, so
  `/tiles/roads/10/512/340.mvt?kind=motorway` sees `{"kind": "motorway"}`.
- Mark functions `STABLE PARALLEL SAFE`, not `IMMUTABLE`, since they read tables.
- Use `&&` against an envelope **in the table's SRID**. Transforming the indexed column
  (`ST_Transform(geom, 3857) && …`) disables the spatial index.
- Return an empty `bytea` for an empty tile; planisphere answers `204 No Content`.

`planisphere check` lists the layers it found.

The scripts in [`sql/`](../sql) create their helpers in a `planisphere` schema. PostgreSQL's
default `search_path` is `"$user", public`, so a role named `planisphere` creates its
unqualified tables in that schema instead of `public`. Don't run application code as a
role called `planisphere`, or pin it:
`ALTER ROLE planisphere IN DATABASE <db> SET search_path = public;`.

### Live layers

Create, change or drop a tile function and planisphere picks it up without a restart. Each
reload rediscovers layers and extensions and reloads the WMS style file, then swaps the whole
catalog atomically. In-flight requests finish on the catalog they started with. A reload that
fails (for example, a broken style) is logged and the current catalog keeps serving.

There are three ways to reload:

- **Automatically:** install [`sql/planisphere-reload.sql`](../sql/planisphere-reload.sql). An event
  trigger sends `NOTIFY planisphere_reload` on function, comment, grant and extension DDL.
  planisphere listens on a dedicated connection, coalesces bursts (such as a migration) into
  one reload, and catches up after reconnecting. Event triggers need a superuser; on
  Amazon RDS, install it as the master user. Drop the trigger before a major-version
  upgrade, and run DDL against the primary, since read replicas don't fire event triggers.
- `kill -HUP <pid>`, or `NOTIFY planisphere_reload` from any session.
- The MCP `reload` tool, which also reports what changed.

`/status` shows the catalog generation and when it was loaded.

## Query functions

Request-shaped work that isn't a tile (routes, lookups, statistics) uses a second
contract, discovered the same way in `[functions] schemas` (default `["api"]`):

```sql
fn(params jsonb) RETURNS jsonb
```

- `GET /functions/{name}?a=1&b=2` passes `{"a": "1", "b": "2"}`, and
  `POST /functions/{name}` passes the JSON body. `GET /functions` lists them.
- They follow the same rules as tile functions: `"public": true` in the comment, verified
  claims set in the transaction (so row-level security applies), `statement_timeout`,
  the circuit breaker, and hot reload.
- A `RAISE EXCEPTION` (or a data error) returns `400` with the function's message, for
  example "no route between those points". Other failures return `500`.
- A result whose `type` is `FeatureCollection` is served as `application/geo+json`.

The demo fixtures route over a street grid with pgRouting
(`/functions/route?from=4.405,51.882&to=4.545,51.955`). They use only functions
present in both pgRouting 3.8 (Amazon RDS) and 4.0.

