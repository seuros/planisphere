#!/usr/bin/env bash
# Run the OGC WMS 1.3.0 conformance suite (TEAM Engine ets-wms13: data-independent, basic
# and queryable) against a local planisphere.
# Prereqs: `docker compose up -d` with dev/fixtures.sql loaded, and `cargo build`.
# Loads the CITE test dataset (GeoServer's copy, pinned) into schema `cite`, starts planisphere
# on 0.0.0.0:$PORT serving only that schema, runs the suite and prints the failures.
set -euo pipefail
cd "$(dirname "$0")/.."

commit=3ae3f69c486d453dcdd15bdf7b4a98e855d4e44e
layers=(BasicPolygons Bridges Buildings DividedRoutes Forests Lakes MapNeatline NamedPlaces Ponds
  RoadSegments Streams)
out=${OUT:-target/cite}
data=$out/wms13-data
port=${PORT:-18090}
host=http://host.docker.internal:$port
te=http://127.0.0.1:8082/teamengine

mkdir -p "$data"
for layer in "${layers[@]}"; do
  for ext in shp shx dbf prj; do
    [[ -s $data/$layer.$ext ]] && continue
    curl -sfL -o "$data/$layer.$ext" \
      "https://raw.githubusercontent.com/geoserver/geoserver/$commit/build/cite/wms13/citewms-1.3/data/$layer.$ext"
  done
done

# GDAL's own image converts the shapefiles: no GIS tools needed on the host.
docker run --rm -v "$PWD/$data:/data" ghcr.io/osgeo/gdal:alpine-small-latest sh -c '
  for shp in /data/*.shp; do
    name=$(basename "$shp" .shp)
    ogr2ogr -f PGDump "/data/$name.sql" "$shp" -nln "$(echo "$name" | tr A-Z a-z)" \
      -lco SCHEMA=cite -lco CREATE_SCHEMA=OFF -lco GEOMETRY_NAME=geom -lco FID=gid \
      -lco DROP_TABLE=IF_EXISTS -nlt PROMOTE_TO_MULTI -t_srs EPSG:4326
  done'
{
  echo 'CREATE SCHEMA IF NOT EXISTS cite;'
  cat "$data"/*.sql
  cat dev/cite-wms.sql
} | docker compose exec -T postgis psql -q -U planisphere -d gis -v ON_ERROR_STOP=1 >/dev/null

cat > "$out/planisphere-wms.toml" <<EOF
listen = "0.0.0.0:$port"
public_url = "$host"
[database]
url = "postgres://planisphere_reader:planisphere@localhost/gis"
[tiles]
schemas = ["cite"]
[rate_limit]
requests_per_sec = 0
[mcp]
enabled = false
[functions]
schemas = []
[wms]
title = "planisphere CITE"
EOF
./target/debug/planisphere -c "$out/planisphere-wms.toml" serve >"$out/planisphere-wms.log" 2>&1 &
server=$!
trap 'kill $server 2>/dev/null || true' EXIT
for _ in $(seq 1 30); do curl -sf "http://127.0.0.1:$port/ready" >/dev/null && break; sleep 1; done
if ! curl -sf "http://127.0.0.1:$port/ready" | grep -q database_circuit; then
  echo "planisphere is not answering on port $port (is something else using it?); see $out/planisphere-wms.log" >&2
  exit 1
fi

if ! docker ps --format '{{.Names}}' | grep -qx ets-wms13; then
  docker run -d --rm --name ets-wms13 --platform linux/amd64 -p 8082:8080 \
    --add-host=host.docker.internal:host-gateway ogccite/ets-wms13:latest >/dev/null
fi
for _ in $(seq 1 90); do curl -sf -u ogctest:ogctest "$te/rest/suites" >/dev/null && break; sleep 2; done

enc() { python3 -I -c 'import sys, urllib.parse; print(urllib.parse.quote(sys.argv[1], safe=""))' "$1"; }
caps="$host/wms?SERVICE=WMS&REQUEST=GetCapabilities&VERSION=1.3.0"
curl -sf -u ogctest:ogctest -H 'Accept: application/xml' --max-time 1800 \
  "$te/rest/suites/wms13/run?capabilities-url=$(enc "$caps")&updatesequence=auto&basic=basic&queryable=queryable" \
  -o "$out/wms13-results.xml"

python3 -I dev/cite-report.py "$out/wms13-results.xml"
