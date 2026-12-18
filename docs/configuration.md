# Configuration

`planisphere -c <file>` (or `$PLANISPHERE_CONFIG`, default `planisphere.toml`).
[`planisphere.example.toml`](../planisphere.example.toml) documents every option. The main ones:

| Key | Default | |
|---|---|---|
| `listen` | (required) | address to bind |
| `public_url` | from `Host` | base URL used in links; overridden by `$PLANISPHERE_PUBLIC_URL` |
| `database.url` | (required) | overridden by `$PLANISPHERE_DATABASE_URL` |
| `database.pool_size` | 8 | |
| `database.statement_timeout_ms` | 10000 | per connection; 0 disables |
| `database.connect_attempts` | 10 | `serve` retries startup with exponential backoff |
| `database.breaker.*` | 5 failures / 30 s, open 10 s | trips only on database-health errors |
| `tiles.queue_target_ms`, `queue_interval_ms` | 50, 500 | shed tile queries once waits stay above target for a whole interval |
| `tiles.queue_max_wait_ms` | 2000 | longest any tile query waits for a slot |
| `tiles.schemas` | `["public"]` | where tile functions are discovered |
| `rate_limit.requests_per_sec`, `burst` | 50, 100 | per client IP; 0 disables |
| `rate_limit.trust_x_forwarded_for` | false | enable only behind a proxy that sets it |
| `wms.style` | automatic | MapLibre style file, relative to the config file |
| `wms.max_size`, `max_tiles` | 4096, 64 | GetMap limits |
| `wms.font` | bundled Noto Sans | Label font (TrueType/OpenType), relative to the config file |
| `mcp.enabled`, `token_env` | true, `PLANISPHERE_MCP_TOKEN` | |
| `geocoder.countries` | (none) | ISO 3166-1 alpha-2 codes `geocoder sync` loads; overridden by `$PLANISPHERE_GEOCODER_COUNTRIES` (comma-separated); see [Geocoder](geocoder.md) |
| `geocoder.schema` | `planisphere_geocoder` | address table and lookup functions |
| `geocoder.data_dir` | `~/.cache/planisphere/geocoder` | extract downloads, relative to the config file |
| `geocoder.index_url` | Geofabrik `index-v1-nogeom.json` | extract index |
| `geocoder.extracts` | (none) | `CODE = "region-id"` for codes matching several extracts |
| `worker.database_url` | `database.url` | job queue database; overridden by `$PLANISPHERE_WORKER_DATABASE_URL`; required with `database.iam_auth`; see [Worker](geocoder.md#worker) |
| `worker.queue`, `owner` | `planisphere`, `planisphere` | queue claimed from; schedule owner |
| `worker.migrate`, `maintenance` | true, true | install the queue schema; run its scheduler, reaper, expiry and pruning |
| `worker.geocoder_sync.cron`, `timezone` | `20 4 * * *`, `UTC` | |
| `worker.geocoder_sync.job_timeout_secs`, `expire_seconds` | 21600, 28800 | expiry must exceed the timeout |
| `worker.vitals.min_free` | `2GiB` (section present) | pause claiming below it; every download must leave it free (1 GiB without the section); bytes, `"2GiB"`, `"500 MB"` or `"10%"`; see [Disk space and host vitals](geocoder.md#disk-space-and-host-vitals) |
| `worker.vitals.resume_free` | `min_free` | claim again only above it |
| `worker.vitals.thermal_pressure` | false | pause on OS thermal pressure (macOS, FreeBSD) |
| `worker.vitals.headroom_secs`, `probe_interval_secs` | 120, 15 | headroom held before resuming; probe interval |

`RUST_LOG` controls logging (default `info`).

## Database TLS

TLS is configured with libpq parameters in `database.url`, which mean what libpq says
they mean:

| `sslmode` | encrypted | server verified |
|---|---|---|
| `disable` | no | – |
| `prefer` (default) | if the server offers it | no |
| `require` | yes | no, unless `sslrootcert` is set (then like `verify-ca`) |
| `verify-ca` | yes | certificate chain |
| `verify-full` | yes | chain and host name |

`sslrootcert` names the CA file; without it, the system trust store is used.
`sslcert` and `sslkey` enable client certificates. For Amazon RDS, download the
[RDS CA bundle](https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/UsingWithRDS.SSL.html)
and use `?sslmode=verify-full&sslrootcert=/path/to/global-bundle.pem`. Every
certificate in the bundle is trusted. planisphere logs a warning whenever the server
certificate is not verified.

## RDS IAM authentication

With `database.iam_auth = true`, planisphere authenticates to RDS with IAM instead of a
stored password. It needs TLS (`sslmode=require` or stricter) and a database user granted
`rds_iam`:

```toml
[database]
url = "postgres://planisphere_reader@mydb.abc123.eu-west-1.rds.amazonaws.com/gis?sslmode=verify-full&sslrootcert=/etc/ssl/rds-global-bundle.pem"
iam_auth = true
region = "eu-west-1"      # else $AWS_REGION / $AWS_DEFAULT_REGION
```

```sql
CREATE ROLE planisphere_reader LOGIN;
GRANT rds_iam TO planisphere_reader;
```

- **Tokens:** each new connection, pooled or the `LISTEN` one, signs a 15-minute token
  (the same token `aws rds generate-db-auth-token` prints). A token is reused for up to
  10 minutes.
- **Credentials:** found the way the AWS SDKs find them:
  - `AWS_ACCESS_KEY_ID` / `AWS_SECRET_ACCESS_KEY` (/ `AWS_SESSION_TOKEN`);
  - EKS IRSA (`AWS_WEB_IDENTITY_TOKEN_FILE` + `AWS_ROLE_ARN`, exchanged with STS);
  - the ECS task role or EKS Pod Identity endpoint;
  - EC2 instance metadata (IMDSv2).
- **Caching and limits:** temporary credentials are cached until five minutes before
  they expire. Profiles and SSO aren't read, and no AWS SDK is linked.
- **The IAM policy** needs `rds-db:connect` on
  `arn:aws:rds-db:<region>:<account>:dbuser:<resource id>/planisphere_reader`.

