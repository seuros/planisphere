# Authentication, live updates and caching

## Authentication and tenant isolation

Each app signs its own users' tokens, planisphere verifies them, and PostgreSQL enforces
isolation. planisphere never sees your user database.

1. **Your app mints a short-lived JWT** (5–15 minutes) after its own login. It must be
   signed with an asymmetric key (`EdDSA`, `ES256`/`ES384`, `RS*`, `PS*`); `HS*` tokens
   are always refused, because holding a verification key must never let anyone mint
   tokens. Required claims are `iss`, `aud` (`planisphere`) and `exp`; `nbf` is checked
   if present. Add `sub`, `tenant`, and anything your policies need, such as `roles` or
   `nation`.
2. **planisphere verifies it** against `[[auth.issuers]]`: a PEM public key, a JWKS file,
   or a JWKS URL, with keys selected by `kid` for rotation. Key files are re-read on
   `SIGHUP` or the MCP `reload` tool. A `jwks_url` is fetched at startup (planisphere
   won't start if it can't be fetched), then refetched every `jwks_refresh_secs`
   (default 300). A token naming an unknown `kid` triggers an early refetch, at most once
   every 30 seconds, and gets a `401` until then. To rotate, publish the new key before
   signing with it. A failed refresh keeps the last good keys. Use `https://`; plain
   `http://` is only accepted for loopback addresses. Clients send
   `Authorization: Bearer <token>`; with MapLibre, set it in `transformRequest`.
3. **PostgreSQL enforces isolation.** planisphere runs each authenticated tile query in a
   transaction with `request.jwt.claims` set to the verified claims. Install
   [`sql/planisphere-auth.sql`](../sql/planisphere-auth.sql) and write policies with its helpers:

   ```sql
   ALTER TABLE depots ENABLE ROW LEVEL SECURITY;
   CREATE POLICY depots_tenant ON depots FOR SELECT USING (tenant = planisphere.tenant());
   ```

   Outside an authenticated request the helpers return `NULL`, so policies fail closed.

Rules that follow:

- A layer marked `"public": true` in its comment needs no token. Every other layer
  returns `401` without a valid token, and an invalid token is always a `401`.
- Authenticated responses are `Cache-Control: private` with `Vary: Authorization`, so a
  CDN never serves one tenant's tiles to another.
- **planisphere refuses to start** with auth on when its database role is a superuser or
  `BYPASSRLS`, because row-level security would silently not apply. It also warns about
  RLS tables the role owns without `FORCE ROW LEVEL SECURITY`, and about
  `SECURITY DEFINER` tile functions, which run as their owner.
- `planisphere token --key k.pem --iss dev --tenant acme` mints a token for development.
  `dev/keys.sh` creates a dev keypair.
- The MCP `probe_tile` tool takes `claims` (for example `{"tenant": "acme"}`) to show
  what a tenant would see.

The demo fixtures include `tiles.depots`, protected by row-level security, with rows for
two tenants.

## Live updates

Maps repaint when your data changes, without polling.

1. Install [`sql/planisphere-changes.sql`](../sql/planisphere-changes.sql) and attach its trigger
   to the tables behind a layer, naming the layer and, optionally, the tenant column:

   ```sql
   CREATE TRIGGER depots_changed AFTER INSERT OR UPDATE OR DELETE ON depots
     FOR EACH ROW EXECUTE FUNCTION planisphere.notify_layer_change('depots', 'tenant');
   ```

   Or call `planisphere.notify_change(layer, tenant, bbox)` yourself. Notifications go out
   at `COMMIT`, so nothing is sent for a rollback. Identical ones collapse per transaction:
   a bulk update costs one event per (layer, tenant), not one per row.
2. Clients subscribe to `GET /events` (SSE), optionally with `?layers=a,b`. The stream
   carries these events:
   - `ready`;
   - `change` (`{"layer", "bbox"?}`): refetch that layer, for example with MapLibre's
     `map.refreshTiles(layer)`;
   - `catalog`: layers were added or changed;
   - `resync`: the client fell behind, so refetch everything;
   - `expired`.
3. Each event reaches only clients allowed to read the layer. A change with a `tenant`
   reaches only that tenant, and events never carry tenant ids. `EventSource` cannot set
   headers, so `/events` also accepts `?access_token=`. The stream closes when the token
   expires; reconnect with a fresh one.

`/viewer` subscribes automatically; add `?token=<jwt>` to see protected layers.

### Tile cache

Tiles are cached in memory (`tiles.cache_max_mb`, default 256 MB), keyed by layer, tile,
query and the caller's claims. Two users of one tenant with different roles never share
an entry, because row-level security may read any claim. Concurrent requests for the same
uncached tile share one database query.

- A `change` event refreshes that layer for the affected tenant. Other tenants keep
  their cached tiles.
- A catalog reload (any function DDL) drops everything.
- `tiles.cache_ttl_secs` (default 1 hour) bounds staleness for data changed without a
  trigger.

Invalidation bumps version counters rather than deleting entries, so a query that was
already running when the change committed can never serve its stale result to anyone
afterwards. `/status` shows the hit rate and size.

