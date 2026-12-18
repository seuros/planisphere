# Ruby and Rails

The `planisphere` gem ships the server binary, and helpers to sign tokens, repaint maps and
talk to a running server.

```ruby
gem 'planisphere'
```

## Rails setup

```sh
bin/rails g planisphere:install
bin/rails db:migrate
```

This writes `config/planisphere.toml`, adds [fx](https://github.com/teoljungberg/fx) to
your Gemfile, and creates three migrations. Each one runs a script from the gem's `sql/`
directory, the same script a database gets without Rails:

- **auth**: `planisphere.tenant()` and friends, for row-level security policies.
- **changes**: `planisphere.notify_change`, which tells maps to repaint.
- **reload**: an event trigger that reloads layers when you change a tile function. It
  needs a superuser, so pass `--no-reload` where you don't have one.

The migrations only go forward. When a planisphere release changes a script, add a
migration that runs `execute Planisphere.sql(:auth)` again; the scripts are safe to re-run.

fx writes the functions into `schema.rb`, but only for schemas on the search path. Add
`planisphere`, and the schemas holding your tile and query functions, in
`config/database.yml`:

```yaml
schema_search_path: "public,planisphere,tiles"
```

The reload event trigger stays out of `schema.rb`, so a test database loaded from it doesn't
reload layers on DDL. Tests don't need that.

On Rails 8.1, `schema.rb` also picks up PostGIS's `spatial_ref_sys` table, and then fails to
load. [activerecord-postgis](https://github.com/seuros/activerecord-postgis) leaves it out,
or add `ActiveRecord::SchemaDumper.ignore_tables |= %w[spatial_ref_sys]`.

Run the server next to your app:

```sh
bundle exec planisphere -c config/planisphere.toml serve
```

`Planisphere.executable` returns the binary's path, for a Procfile.

## Tokens

Your app signs a short-lived token for each user. planisphere verifies it, and your
row-level security policies see the claims.

```ruby
# config/initializers/planisphere.rb
Planisphere.configure do |config|
  config.issuer = 'shop'   # matches [[auth.issuers]] iss in planisphere.toml
  config.signing_key = Rails.application.credentials.planisphere_key
end
```

```ruby
Planisphere.token(subject: current_user.id, tenant: current_account.slug, roles: %w[viewer])
```

The key can be Ed25519 (EdDSA), P-256 or P-384 (ES256/ES384), or RSA (RS256, or PS256 with
`Planisphere::Token.new(..., algorithm: 'PS256')`). Tokens last 10 minutes; change that with
`config.token_ttl`. Put the matching public key in `planisphere.toml`:

```sh
openssl genpkey -algorithm ed25519 -out planisphere.pem
openssl pkey -in planisphere.pem -pubout -out config/planisphere.pub.pem
```

Hand the token to MapLibre in `transformRequest`, as `Authorization: Bearer <token>`.

## Repainting maps

When data behind a layer changes, tell the maps showing it:

```ruby
Planisphere.changed(:depots, tenant: depot.account.slug)
Planisphere.changed(:depots, bbox: [4.3, 50.8, 4.5, 50.9])     # west, south, east, north
Planisphere.changed(:depots, bbox: depot.geom.envelope)       # an RGeo geometry works too
```

The notification goes out when the transaction commits, and not at all on rollback. A
model callback is a good place for it:

```ruby
class Depot < ApplicationRecord
  after_commit { Planisphere.changed(:depots, tenant: account.slug) }
end
```

A database trigger does the same without Ruby; see [live updates](auth.md#live-updates).

After you change a tile function without the reload trigger installed:

```ruby
Planisphere.reload!
```

Outside Rails, set `config.connection` to a `PG::Connection`, or to a lambda returning one.

## Talking to the server

```ruby
client = Planisphere.client                     # config.url, default http://127.0.0.1:8080
client.ready?                                   # => true
client.layers.map { _1['id'] }                  # => ["depots", "roads"]
client.query(:address_search, country: 'LU', street: 'boulevard royal', housenumber: 10)
client.query(:route, { from: '4.40,51.88', to: '4.54,51.95' }, via: :post)

Planisphere::Client.new(token: Planisphere.token(tenant: 'acme')).tile(:depots, 4, 8, 5)
```

Errors raise `Planisphere::Client::Error`, with the HTTP `status` and the server's `problem`.

The admin tools are under `client.admin`:

```ruby
admin = client.admin
admin.status
admin.layer_stats                                    # slowest layers first
admin.probe_tile(:depots, 4, 8, 5, claims: { tenant: 'acme' })
admin.reload                                         # and what changed
```

Off loopback the admin endpoint needs its token: set `config.mcp_token` or
`$PLANISPHERE_MCP_TOKEN`.

## Rake tasks

| Task | |
|---|---|
| `planisphere:check` | validate the config against the database and list layers |
| `planisphere:reload` | reload every running server |
| `planisphere:geocoder:sync` | load OpenStreetMap addresses |
