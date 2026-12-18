# Changelog

## [0.1.10](https://github.com/seuros/planisphere/compare/planisphere-v0.1.9...planisphere-v0.1.10) (2026-12-18)


### Features

* **ruby:** install generator adds activerecord-postgis; the dummy app runs on it ([c447fc6](https://github.com/seuros/planisphere/commit/c447fc60d95c96fb5c12d6fb54776a85244d1369))
* **ruby:** install migrations run the shipped SQL; fx keeps the functions in schema.rb ([d1af030](https://github.com/seuros/planisphere/commit/d1af03033e6736eacef054510013570b69e9460c))
* **ruby:** token signing, map repaints, a server client and a Rails install generator ([33f959e](https://github.com/seuros/planisphere/commit/33f959e4215c5ea49b74920c62c3495fafeb8b6a))


### Bug Fixes

* **deps:** upgrade to Rust 1.100 and rama 0.5 (h2-negotiated fetches, system resolver via rama-dns) ([a80d84b](https://github.com/seuros/planisphere/commit/a80d84b53f4ca9be066ca962c54e9e2dc59e67d9))

## [0.1.9](https://github.com/seuros/planisphere/compare/planisphere-v0.1.8...planisphere-v0.1.9) (2026-11-22)


### Bug Fixes

* **geocoder:** retry source-side transient errors hourly instead of burning attempts ([acf6bd5](https://github.com/seuros/planisphere/commit/acf6bd5663851be1f8aa92bf3b6122cd6afb0405))

## [0.1.8](https://github.com/seuros/planisphere/compare/planisphere-v0.1.7...planisphere-v0.1.8) (2026-11-21)


### Features

* **worker:** host-vitals admission on the geocoder data_dir and a pre-download space check ([a3bd7c0](https://github.com/seuros/planisphere/commit/a3bd7c02897e44dc4c80795ca511f9fa175c8275))

## [0.1.7](https://github.com/seuros/planisphere/compare/planisphere-v0.1.6...planisphere-v0.1.7) (2026-11-21)


### Bug Fixes

* **geocoder:** narrow address_search by postcode, then city, before matching street names country-wide ([f04950c](https://github.com/seuros/planisphere/commit/f04950c9f9548df7a86451b61fd31adf4356d6ec))
* **geocoder:** notify planisphere_reload after installing the functions so a running serve picks them up ([2153964](https://github.com/seuros/planisphere/commit/2153964768898cbd675d45aeba73f6d225c27c80))

## [0.1.6](https://github.com/seuros/planisphere/compare/planisphere-v0.1.5...planisphere-v0.1.6) (2026-11-21)


### Features

* **worker:** planisphere worker schedules and runs the geocoder sync through stampeded ([89c4b06](https://github.com/seuros/planisphere/commit/89c4b06591c2098b0be8dabad30db2810a951796))


### Bug Fixes

* **geocoder:** release the schema lock and any open transaction when a sync ends ([96a6d37](https://github.com/seuros/planisphere/commit/96a6d3739605ec3673814a39eabfff7a01e5ea6e))

## [0.1.5](https://github.com/seuros/planisphere/compare/planisphere-v0.1.4...planisphere-v0.1.5) (2026-11-21)


### Features

* **geocoder:** $PLANISPHERE_GEOCODER_COUNTRIES overrides geocoder.countries ([4d1464a](https://github.com/seuros/planisphere/commit/4d1464a1f84d7d8eebff44444c1b962536828788))

## [0.1.4](https://github.com/seuros/planisphere/compare/planisphere-v0.1.3...planisphere-v0.1.4) (2026-11-21)


### Features

* **fetch:** stream large downloads and follow redirects ([db1d5b3](https://github.com/seuros/planisphere/commit/db1d5b37ef6cd67c53bcd993372de5993e6cb039))
* **geocoder:** add the [geocoder] config section ([94b11ae](https://github.com/seuros/planisphere/commit/94b11ae215ac7eaead60e99cb93935a06bca9cd6))
* **geocoder:** sync OpenStreetMap address nodes and serve address lookups ([7e2180b](https://github.com/seuros/planisphere/commit/7e2180b3bdbabd331ce87babd88745945f048790))


### Bug Fixes

* **deps:** breaker-machines 0.27 ([ecbb1a6](https://github.com/seuros/planisphere/commit/ecbb1a6f29c2a47f581ac6b3efe4dca048c3ae64))
* **deps:** chrono-machines 0.13 ([d8781d1](https://github.com/seuros/planisphere/commit/d8781d1421d6854b76b4fb00c22552fe61d00d64))
* **deps:** mcp-host 0.28.1 ([ad9b2d4](https://github.com/seuros/planisphere/commit/ad9b2d4a5915724ec853ab88e47b310ef736fe8a))
* **deps:** probabilistic-machines 0.6 ([fc8fb4d](https://github.com/seuros/planisphere/commit/fc8fb4d3d2e5503c434648277883c38ecf56cdc4))
* **deps:** rogue-machines 0.5 ([c7da53a](https://github.com/seuros/planisphere/commit/c7da53a61b97589cf5e25fd24bfaecbcd11f3362))
* **deps:** shed-machines 0.5 ([433477c](https://github.com/seuros/planisphere/commit/433477c70276aafd5632a620bdf16b441d5ebb8a))
* **deps:** throttle-machines 0.6 ([84a558a](https://github.com/seuros/planisphere/commit/84a558a8343a13e4ae33678ea23255aac455ec2f))

## [0.1.3](https://github.com/seuros/planisphere/compare/planisphere-v0.1.2...planisphere-v0.1.3) (2026-11-08)


### Features

* PLANISPHERE_PUBLIC_URL overrides public_url ([e5af2e9](https://github.com/seuros/planisphere/commit/e5af2e957ac5e6ea36daa45bd4d658abe130b36e))

## [0.1.2](https://github.com/seuros/planisphere/compare/planisphere-v0.1.1...planisphere-v0.1.2) (2026-11-06)


### Features

* adaptive tile concurrency with CoDel queue shedding ([701e6f7](https://github.com/seuros/planisphere/commit/701e6f77cd8ea83da7e58aa746d9568558305dc7))
* chaos feature for fault-injection drills (debug builds only) ([ea1bbb3](https://github.com/seuros/planisphere/commit/ea1bbb320ce57d7db47484a318fcf126b7ecfa31))
* **db:** RDS IAM database authentication ([464a607](https://github.com/seuros/planisphere/commit/464a60711c9b7fc7a77750d88b80996f0c1df7eb))
* **dev:** tile load generator and indicative numbers ([420968d](https://github.com/seuros/planisphere/commit/420968dbe1b09ff557e8fbcf2d64d54d80aba3d4))
* MapLibre glyph ranges from the label font ([7ed2d66](https://github.com/seuros/planisphere/commit/7ed2d6666926433a8d1e08c474d6fc58d07d7e03))
* **mcp:** layer_stats, tile timings beside pg_stat_statements ([1f717bb](https://github.com/seuros/planisphere/commit/1f717bb09e7ec149fddf9ee5f7b6e613982634c0))
* **mcp:** t-digest layer quantiles and hot_tiles ([e4b0101](https://github.com/seuros/planisphere/commit/e4b0101d63a719e1bb99617496f0ae48f6f41db6))
* report whether the LISTEN connection is up ([ebfb5c8](https://github.com/seuros/planisphere/commit/ebfb5c86eb9e852a7961721812a25df2cdb461d9))
* **wms:** GetLegendGraphic with data-driven legend classes ([8c9f69c](https://github.com/seuros/planisphere/commit/8c9f69cdc576e0fea9fb05f3883baa3a5b8f1517))
* **wms:** labels along lines ([320d3b0](https://github.com/seuros/planisphere/commit/320d3b098a7583446db4bdac61f18e9192178a7b))
* **wms:** sprite icons for symbol layers ([eb50a41](https://github.com/seuros/planisphere/commit/eb50a4114063bc49794b0ff8a4f4fe0cb6e1ad01))


### Bug Fixes

* **admission:** serve waiting tile queries first come, first served ([8276408](https://github.com/seuros/planisphere/commit/8276408b8f47734fbdcca2436d44a4fff5e27cfe))
* **dev:** cite-wms.sh stops when planisphere is not the one answering ([44af5d8](https://github.com/seuros/planisphere/commit/44af5d80f0cc919e8dda8884e8e2121fe46dceb8))
* **gem:** ship arm64-darwin and aarch64-linux platform gems only for now ([38e4410](https://github.com/seuros/planisphere/commit/38e4410548d3bd3a6679b58b41601c98915842ef))
* **mcp:** satisfy clippy in layer_stats ordering ([0b37d48](https://github.com/seuros/planisphere/commit/0b37d484e930cb4350cbb7978adeb15f576ab731))
* **server:** unreachable database answers 503 through the tile cache ([b14f0cb](https://github.com/seuros/planisphere/commit/b14f0cb60da2a04b5317f02ba4ad1017dd149edc))

## [0.1.1](https://github.com/seuros/planisphere/compare/planisphere-v0.1.0...planisphere-v0.1.1) (2026-10-20)


### Features

* planisphere, a headless PostGIS map server ([d2e5136](https://github.com/seuros/planisphere/commit/d2e5136994e2da52c36ebce6ba0da5540148f46b))
