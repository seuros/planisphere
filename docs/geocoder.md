# Geocoder

Street-level address lookups from OpenStreetMap, for the countries you opt into:

```toml
[functions]
schemas = ["api", "planisphere_geocoder"]

[geocoder]
countries = ["LU"]
```

```sh
planisphere worker          # schedules the sync and runs it, daily by default
planisphere geocoder sync   # or one-shot, by hand or from an external scheduler
```

For each country the sync resolves the whole-country extract in
[Geofabrik's index](https://download.geofabrik.de/), streams the `.osm.pbf` to `data_dir`
and checks it against the published `.md5` (an unchanged file is not downloaded again).
It keeps the nodes tagged `addr:housenumber` or `addr:postcode`, `COPY`s them into a
staging table, and replaces that country's rows in `<schema>.addresses` in one
transaction, so readers never see a half-loaded country. Countries dropped from the list
lose their rows. `<schema>.sources` records each country's extract, md5, OSM data date
and row count. Luxembourg (a 48 MB extract) loads about 55,000 addresses in a few
seconds once downloaded.

The sync (re)installs two [query functions](layers.md#query-functions) in the schema, both
`"public": true`, then sends `NOTIFY planisphere_reload` so a running `serve` picks them up
without a restart:

| Function | Parameters | Returns |
|---|---|---|
| `address_search` | `country` (required), `street`, `housenumber`, `postcode`, `city` | best match: `lat`, `lng`, `precision` (`address`, `street` or `postcode`), `score`, `matched` fields; `{}` when nothing matches |
| `address_reverse` | `lat`, `lng` | nearest address with a house number within 100 m, with `distance_m`; `{}` when none |

```sh
curl 'http://127.0.0.1:8080/functions/address_search?country=LU&street=boulevard+royal&housenumber=10'
curl 'http://127.0.0.1:8080/functions/address_reverse?lat=49.6139&lng=6.1274'
```

The street decides the match (similarity, an exact postcode and city); the house number
then picks among that street's addresses, and without one the answer is the address
nearest the street's centre (`precision: "street"`). The search looks inside the given
postcode first, then the given city, and across the whole country only when those cannot
already hold the best answer; street names are matched in `<schema>.streets`, one row per
distinct name, so a country-wide lookup stays fast on a France-sized load. With
[`pg_trgm`](https://www.postgresql.org/docs/current/pgtrgm.html) installed, street names
match fuzzily through a trigram index; without it they match exactly, ignoring case, and
the sync says so. Invalid parameters raise errors that planisphere returns as `400`.

The functions run with the caller's privileges: if `serve` connects as a different role
than the sync, grant it `USAGE` on the schema and `SELECT` on its tables.

Not yet: addresses on building outlines (ways and relations), which most countries map
more than address nodes; geocoder state on `/status`.

## Worker

`planisphere worker` keeps the addresses fresh on its own, through a job queue on
Postgres 18:

```toml
[worker]
database_url = "postgres://planisphere@jobs.internal/jobs"   # unset: database.url

[worker.geocoder_sync]
cron = "20 4 * * *"   # UTC unless timezone says otherwise
```

On start it installs the queue schema, or upgrades it (safe on every start;
`migrate = false` when another program owns the schema of a shared database). It then
declares its schedules as `worker.owner`: the geocoder sync when `[geocoder]` has
countries, nothing otherwise, which removes a schedule it declared before. Schedules of
other owners in the same database are never changed, and a key another owner holds is an
error. Then it claims jobs from `worker.queue` one at a time and runs the sync in-process.

- The process also runs the queue's maintenance (`maintenance = true`): the scheduler that
  turns a due schedule into a job, the reaper that reclaims jobs of a dead worker, expiry
  and pruning. Turn it off when another process already maintains the queue; it is safe
  either way.
- A run is stopped after `job_timeout_secs` (6 h) and retried with backoff, up to
  `max_attempts` (3). `expire_seconds` (8 h) lets another worker claim a run nobody has
  heard from, so it must exceed the timeout. The defaults fit a France-sized extract
  (about 4.5 GB).
- A sync already running on the schema (a manual `geocoder sync`) holds its lock; the job
  then waits 15 minutes and tries again. Two syncs never run at once.
- Geofabrik can redirect `-latest` to a dated file that is not published yet, and that
  file answers 404 for hours (a morning release seen published at 09:41 UTC). Schedule the
  sync after Geofabrik publishes, around midday UTC (`cron = "30 12 * * *"`). Source errors
  that pass are retried hourly instead of burning the attempts on quick backoff: a 404 on
  the extract or its `.md5` (their URLs come from Geofabrik's index), HTTP 408, 429 and
  5xx, a stalled or timed-out transfer, a refused or reset connection, a name that does
  not resolve. When every country that failed failed that way (or for disk space), the job
  waits 1 hour and tries again; `geocoder sync` exits non-zero with "Geofabrik has not
  published the extract yet or is temporarily unavailable ... try again later". A country
  the index cannot resolve, an ambiguous extract, a checksum that still mismatches after a
  completed download, an unreadable PBF and database errors are real failures.
- On SIGTERM or SIGINT a running sync gets `shutdown_grace_secs` (20) to finish. After
  that it is stopped (the country being loaded rolls back, finished countries stay) and the
  job goes back to the queue with its attempt refunded.
- Each cron occurrence runs once. To run the sync now, insert a job:
  `INSERT INTO stampeded_jobs (queue, task) VALUES ('planisphere', 'planisphere.geocoder.sync')`.

### Disk space and host vitals

Extracts are large (France is about 5 GB) and land in `geocoder.data_dir`. Before any
download, by the worker or by `geocoder sync`, the sync asks Geofabrik for the file's size
(`HEAD`, `Content-Length`) and refuses to start when the download would leave less than
`worker.vitals.min_free` free on that filesystem (1 GiB without `[worker.vitals]`). An
extract already on disk with the published md5 needs no room and is not checked. A size
the server does not give counts as zero (the reserve still applies); free space that
cannot be read lets the download go ahead. Both are logged.

- The worker reports a refused download as a deferred run: the job fails with a retry in
  1 hour, the way it waits out a sync that holds the schema lock. Countries that fit still
  load; only when every failure was for space is the run deferred rather than failed.
- `geocoder sync` exits non-zero with `not enough free space in <data_dir>: the <size>
  extract would leave <left> of <free> free, under the <reserve> reserve`.

`[worker.vitals]` also stops the worker claiming jobs while the disk is short:

```toml
[worker.vitals]
min_free = "2GiB"        # the default; or "10%" of the filesystem, or a byte count
resume_free = "4GiB"     # claim again only above this (unset: above min_free)
headroom_secs = 120      # and only once that has held this long
```

- On start the worker creates `data_dir` (made absolute against its working directory) and
  watches the filesystem it is on, so a `data_dir` that is a symlink or a mount point is
  followed to the volume the downloads use rather than an ancestor's.
- Below `min_free` it stops claiming; a sync already running carries on. Claiming resumes
  once free space is back above `resume_free` and has stayed there for `headroom_secs`.
  The first probe runs before the first claim, so a worker started on a full disk claims
  nothing.
- `thermal_pressure = true` also pauses on OS thermal pressure (macOS and FreeBSD report
  it; on Linux it is unknown and never pauses). Off by default: servers have their own
  cooling policy.
- Where to see it: the worker has no HTTP surface of its own. It logs every pause
  and resume (`host vitals: claiming paused; ...`, `host vitals: headroom held, claiming
  resumed`) and records the
  phase (`healthy`, `warning`, `stabilizing`, `recovered`, `unavailable`, `blocked`), the
  holding vital and the reason in the worker row,
  `SELECT metadata->'vitals' FROM stampeded_workers`. The worker logs what it watches on
  start.
