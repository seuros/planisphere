#!/usr/bin/env bash
# Run the OGC API - Tiles 1.0 conformance suite (TEAM Engine) against a local planisphere.
# Prereqs: `docker compose up -d`, dev/fixtures.sql loaded, planisphere serving on 0.0.0.0:8080
# (a non-loopback listener needs PLANISPHERE_MCP_TOKEN set, or `[mcp] enabled = false`).
# Usage: dev/cite-tiles.sh [collection] [tileMatrix] [minRow] [maxRow] [minCol] [maxCol]
# The tile range must contain data: the suite expects 200 (not 204) for every tile in it.
set -euo pipefail

collection=${1:-cities}
tm=${2:-1}; min_row=${3:-0}; max_row=${4:-0}; min_col=${5:-0}; max_col=${6:-1}
host=http://host.docker.internal:8080
te=http://127.0.0.1:8081/teamengine
out=${OUT:-target/cite}

enc() { python3 -I -c 'import sys, urllib.parse; print(urllib.parse.quote(sys.argv[1], safe=""))' "$1"; }

if ! docker ps --format '{{.Names}}' | grep -qx ets-tiles; then
  docker run -d --rm --name ets-tiles --platform linux/amd64 -p 8081:8080 \
    --add-host=host.docker.internal:host-gateway ogccite/ets-ogcapi-tiles10:latest >/dev/null
fi
for _ in $(seq 1 90); do curl -sf -u ogctest:ogctest "$te/rest/suites" >/dev/null && break; sleep 2; done

template="$host/collections/$collection/tiles/WebMercatorQuad/{tileMatrix}/{tileRow}/{tileCol}"
query="iut=$(enc "$host/")"
query+="&tilematrixsetdefinitionuri=$(enc http://www.opengis.net/def/tilematrixset/OGC/1.0/WebMercatorQuad)"
query+="&urltemplatefortiles=$(enc "$template")&tilematrix=$tm"
query+="&mintilerow=$min_row&maxtilerow=$max_row&mintilecol=$min_col&maxtilecol=$max_col"

mkdir -p "$out"
curl -sf -u ogctest:ogctest -H 'Accept: application/xml' \
  "$te/rest/suites/ogcapi-tiles-1.0/run?$query" -o "$out/ogcapi-tiles-results.xml"

python3 -I - "$out/ogcapi-tiles-results.xml" <<'PY'
import sys, xml.etree.ElementTree as ET
root = ET.parse(sys.argv[1]).getroot()
print({k: root.get(k) for k in ("total", "passed", "failed", "skipped")})
for m in root.iter("test-method"):
    if m.get("is-config") == "true" or m.get("status") == "PASS":
        continue
    msg = m.find(".//message")
    print(m.get("status"), m.get("name"), "->", (msg.text or "").strip()[:300] if msg is not None else "")
sys.exit(1 if root.get("failed") != "0" else 0)
PY
