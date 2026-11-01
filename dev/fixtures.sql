-- Dev fixtures: sample data + tile functions in the `tiles` schema.
-- The dev superuser is named `planisphere`; without this its "$user" search_path entry
-- would put new objects (extensions included) into planisphere's helper schema.
ALTER ROLE planisphere SET search_path = public;
SET search_path = public;
CREATE EXTENSION IF NOT EXISTS postgis;
CREATE EXTENSION IF NOT EXISTS pg_stat_statements;
CREATE SCHEMA IF NOT EXISTS tiles;

DROP TABLE IF EXISTS public.cities;
CREATE TABLE public.cities (
    id   int PRIMARY KEY,
    name text NOT NULL,
    pop  int NOT NULL,
    geom geometry(Point, 3857) NOT NULL
);
INSERT INTO public.cities VALUES
    (1, 'Paris',    2100000, ST_Transform('SRID=4326;POINT(2.3522 48.8566)'::geometry, 3857)),
    (2, 'Tunis',     640000, ST_Transform('SRID=4326;POINT(10.1815 36.8065)'::geometry, 3857)),
    (3, 'Tokyo',   14000000, ST_Transform('SRID=4326;POINT(139.6917 35.6895)'::geometry, 3857)),
    (4, 'Montreal', 1760000, ST_Transform('SRID=4326;POINT(-73.5673 45.5017)'::geometry, 3857));
CREATE INDEX ON public.cities USING gist (geom);

CREATE OR REPLACE FUNCTION tiles.cities(z integer, x integer, y integer)
RETURNS bytea LANGUAGE sql STABLE PARALLEL SAFE AS $$
  SELECT ST_AsMVT(t, 'cities', 4096, 'geom', 'id') FROM (
    SELECT id, name, pop, ST_AsMVTGeom(geom, ST_TileEnvelope(z, x, y), 4096, 64) AS geom
    FROM public.cities
    WHERE geom && ST_TileEnvelope(z, x, y, margin => 64.0 / 4096)
  ) t WHERE geom IS NOT NULL
$$;
COMMENT ON FUNCTION tiles.cities(integer, integer, integer) IS
  '{"description": "Sample cities", "minzoom": 0, "maxzoom": 14,
    "vector_layers": [{"id": "cities", "fields": {"name": "String", "pop": "Number"}}]}';

-- Query-string params arrive as JSON: /tiles/big_cities/0/0/0.mvt?min_pop=2000000
CREATE OR REPLACE FUNCTION tiles.big_cities(z integer, x integer, y integer, query json)
RETURNS bytea LANGUAGE sql STABLE PARALLEL SAFE AS $$
  SELECT ST_AsMVT(t, 'big_cities', 4096, 'geom', 'id') FROM (
    SELECT id, name, pop, ST_AsMVTGeom(geom, ST_TileEnvelope(z, x, y), 4096, 64) AS geom
    FROM public.cities
    WHERE geom && ST_TileEnvelope(z, x, y, margin => 64.0 / 4096)
      AND pop >= coalesce((query ->> 'min_pop')::int, 0)
  ) t WHERE geom IS NOT NULL
$$;
COMMENT ON FUNCTION tiles.big_cities(integer, integer, integer, json) IS 'Cities filtered by ?min_pop=';

-- Not a tile function (wrong signature): must be skipped by discovery.
CREATE OR REPLACE FUNCTION tiles.helper(t text) RETURNS bytea LANGUAGE sql IMMUTABLE AS $$ SELECT t::bytea $$;

-- More cities so the demo map has something to look at.
INSERT INTO public.cities (id, name, pop, geom)
SELECT 100 + row_number() OVER (), name, pop,
       ST_Transform(ST_SetSRID(ST_MakePoint(lon, lat), 4326), 3857)
FROM (VALUES
    ('London', 8900000, -0.1276, 51.5072), ('New York', 8300000, -74.0060, 40.7128),
    ('Cairo', 10000000, 31.2357, 30.0444), ('Lagos', 15000000, 3.3792, 6.5244),
    ('Mumbai', 12500000, 72.8777, 19.0760), ('Sao Paulo', 12300000, -46.6333, -23.5505),
    ('Sydney', 5300000, 151.2093, -33.8688), ('Mexico City', 9200000, -99.1332, 19.4326),
    ('Moscow', 12600000, 37.6173, 55.7558), ('Beijing', 21500000, 116.4074, 39.9042),
    ('Buenos Aires', 3100000, -58.3816, -34.6037), ('Nairobi', 4400000, 36.8219, -1.2921),
    ('Jakarta', 10600000, 106.8456, -6.2088), ('Los Angeles', 3900000, -118.2437, 34.0522),
    ('Istanbul', 15500000, 28.9784, 41.0082), ('Lima', 10000000, -77.0428, -12.0464),
    ('Cape Town', 4600000, 18.4241, -33.9249), ('Reykjavik', 140000, -21.8174, 64.1265),
    ('Anchorage', 290000, -149.9003, 61.2181), ('Auckland', 1700000, 174.7633, -36.8485)
) AS v(name, pop, lon, lat)
ON CONFLICT (id) DO NOTHING;

-- Computed per tile: a hexagon grid (~32 across a tile) coloured by distance to the nearest
-- city. Nothing is stored; PostGIS builds it on request. Distances are Web Mercator metres.
CREATE OR REPLACE FUNCTION tiles.hexbins(z integer, x integer, y integer)
RETURNS bytea LANGUAGE sql STABLE PARALLEL SAFE AS $$
  WITH env AS (SELECT ST_TileEnvelope(z, x, y) AS e),
  hex AS (
    SELECT h.geom FROM env, ST_HexagonGrid((ST_XMax(env.e) - ST_XMin(env.e)) / 32, env.e) h
  )
  SELECT ST_AsMVT(t, 'hexbins', 4096, 'geom') FROM (
    SELECT ST_AsMVTGeom(hex.geom, env.e, 4096, 0) AS geom,
           (SELECT (min(ST_Distance(hex.geom, c.geom)) / 1000)::int FROM public.cities c) AS km
    FROM hex, env
  ) t WHERE geom IS NOT NULL
$$;
COMMENT ON FUNCTION tiles.hexbins(integer, integer, integer) IS
  '{"description": "Hex grid computed per tile, coloured by distance to the nearest city",
    "minzoom": 0, "maxzoom": 10,
    "vector_layers": [{"id": "hexbins", "fields": {"km": "Number"}}]}';

-- ---------------------------------------------------------------------------------------
-- Auth demo: a tenant-scoped layer protected by row-level security.
-- Requires sql/planisphere-auth.sql (planisphere.tenant()).
-- planisphere connects as planisphere_reader: not superuser, not BYPASSRLS, owns nothing,
-- so the policies below always apply to it.
-- ---------------------------------------------------------------------------------------
DO $$ BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'planisphere_reader') THEN
        CREATE ROLE planisphere_reader LOGIN PASSWORD 'planisphere' NOSUPERUSER NOBYPASSRLS;  -- dev-only password
    END IF;
END $$;
GRANT CONNECT ON DATABASE gis TO planisphere_reader;
GRANT USAGE ON SCHEMA public, tiles, planisphere TO planisphere_reader;
GRANT SELECT ON ALL TABLES IN SCHEMA public TO planisphere_reader;

DROP TABLE IF EXISTS public.depots;
CREATE TABLE public.depots (
    id     int PRIMARY KEY,
    tenant text NOT NULL,
    name   text NOT NULL,
    geom   geometry(Point, 3857) NOT NULL
);
INSERT INTO public.depots VALUES
    (1, 'acme',   'Acme Rotterdam', ST_Transform('SRID=4326;POINT(4.48 51.92)'::geometry, 3857)),
    (2, 'acme',   'Acme Singapore', ST_Transform('SRID=4326;POINT(103.82 1.35)'::geometry, 3857)),
    (3, 'globex', 'Globex Houston', ST_Transform('SRID=4326;POINT(-95.37 29.76)'::geometry, 3857));
CREATE INDEX ON public.depots USING gist (geom);
ALTER TABLE public.depots ENABLE ROW LEVEL SECURITY;
CREATE POLICY depots_tenant ON public.depots FOR SELECT USING (tenant = planisphere.tenant());
GRANT SELECT ON public.depots TO planisphere_reader;

CREATE OR REPLACE FUNCTION tiles.depots(z integer, x integer, y integer)
RETURNS bytea LANGUAGE sql STABLE PARALLEL SAFE AS $$
  SELECT ST_AsMVT(t, 'depots', 4096, 'geom', 'id') FROM (
    SELECT id, name, tenant, ST_AsMVTGeom(geom, ST_TileEnvelope(z, x, y), 4096, 64) AS geom
    FROM public.depots
    WHERE geom && ST_TileEnvelope(z, x, y, margin => 64.0 / 4096)
  ) t WHERE geom IS NOT NULL
$$;
COMMENT ON FUNCTION tiles.depots(integer, integer, integer) IS
  '{"description": "Depots, visible only to their tenant (row-level security)", "maxzoom": 14,
    "vector_layers": [{"id": "depots", "fields": {"name": "String", "tenant": "String"}}]}';

-- The other demo layers stay readable without a token.
COMMENT ON FUNCTION tiles.cities(integer, integer, integer) IS
  '{"description": "Sample cities", "minzoom": 0, "maxzoom": 14, "public": true,
    "vector_layers": [{"id": "cities", "fields": {"name": "String", "pop": "Number"}}]}';
COMMENT ON FUNCTION tiles.big_cities(integer, integer, integer, json) IS
  '{"description": "Cities filtered by ?min_pop=", "public": true}';
COMMENT ON FUNCTION tiles.hexbins(integer, integer, integer) IS
  '{"description": "Hex grid computed per tile, coloured by distance to the nearest city",
    "minzoom": 0, "maxzoom": 10, "public": true,
    "vector_layers": [{"id": "hexbins", "fields": {"km": "Number"}}]}';

-- Live events demo (requires sql/planisphere-changes.sql).
CREATE TRIGGER depots_changed AFTER INSERT OR UPDATE OR DELETE ON public.depots
    FOR EACH ROW EXECUTE FUNCTION planisphere.notify_layer_change('depots', 'tenant');
CREATE TRIGGER cities_changed AFTER INSERT OR UPDATE OR DELETE ON public.cities
    FOR EACH STATEMENT EXECUTE FUNCTION planisphere.notify_layer_change('cities');

-- ---------------------------------------------------------------------------------------
-- Query functions demo (fn(params jsonb) RETURNS jsonb, served at /functions/{name}).
-- pgRouting calls stay within functions present in both 3.8 (Amazon RDS) and 4.0.
-- ---------------------------------------------------------------------------------------
CREATE EXTENSION IF NOT EXISTS pgrouting SCHEMA public;
CREATE SCHEMA IF NOT EXISTS api;

-- A synthetic 12 x 8 street grid over Rotterdam; every third street is a fast avenue.
DROP TABLE IF EXISTS public.roads CASCADE;
CREATE TABLE public.roads (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source       bigint,
    target       bigint,
    kmh          double precision NOT NULL,
    geom         geometry(LineString, 4326) NOT NULL
);
INSERT INTO public.roads (kmh, geom)
SELECT CASE WHEN j % 3 = 0 THEN 70 ELSE 30 END,
       ST_MakeLine(ST_MakePoint(4.40 + i * 0.014, 51.88 + j * 0.011), ST_MakePoint(4.40 + (i + 1) * 0.014, 51.88 + j * 0.011))
FROM generate_series(0, 10) i, generate_series(0, 7) j
UNION ALL
SELECT CASE WHEN i % 3 = 0 THEN 70 ELSE 30 END,
       ST_MakeLine(ST_MakePoint(4.40 + i * 0.014, 51.88 + j * 0.011), ST_MakePoint(4.40 + i * 0.014, 51.88 + (j + 1) * 0.011))
FROM generate_series(0, 11) i, generate_series(0, 6) j;

DROP TABLE IF EXISTS public.road_vertices;
CREATE TABLE public.road_vertices AS
SELECT id, geom FROM pgr_extractVertices('SELECT id, geom FROM public.roads ORDER BY id');
CREATE INDEX ON public.road_vertices USING gist (geom);
UPDATE public.roads r SET source = v.id FROM public.road_vertices v WHERE ST_StartPoint(r.geom) = v.geom;
UPDATE public.roads r SET target = v.id FROM public.road_vertices v WHERE ST_EndPoint(r.geom) = v.geom;

-- Named streets for line labels: grid blocks merged into whole streets, plus a ring road.
CREATE OR REPLACE FUNCTION tiles.streets(z integer, x integer, y integer)
RETURNS bytea LANGUAGE sql STABLE PARALLEL SAFE AS $$
  WITH blocks AS (
    SELECT kmh, geom,
           ST_Y(ST_StartPoint(geom)) = ST_Y(ST_EndPoint(geom)) AS horizontal,
           CASE WHEN ST_Y(ST_StartPoint(geom)) = ST_Y(ST_EndPoint(geom))
                THEN round((ST_Y(ST_StartPoint(geom)) - 51.88) / 0.011)::int + 1
                ELSE round((ST_X(ST_StartPoint(geom)) - 4.40) / 0.014)::int + 101 END AS n
    FROM public.roads
  ),
  streets AS (
    SELECT CASE WHEN max(kmh) > 50 THEN 'Avenue ' ELSE 'Street ' END || n AS name,
           max(kmh) AS kmh,
           ST_LineMerge(ST_Collect(geom)) AS geom
    FROM blocks
    GROUP BY horizontal, n
    UNION ALL
    SELECT 'Ringweg', 80,
           ST_ExteriorRing(ST_Transform(ST_Buffer(ST_Transform(ST_SetSRID(ST_MakePoint(4.477, 51.918), 4326), 3857), 2600, 48), 4326))
  )
  SELECT ST_AsMVT(t, 'streets', 4096, 'geom') FROM (
    SELECT name, kmh, ST_AsMVTGeom(ST_Transform(geom, 3857), ST_TileEnvelope(z, x, y), 4096, 64) AS geom
    FROM streets
    WHERE geom && ST_Transform(ST_TileEnvelope(z, x, y), 4326)
  ) t WHERE geom IS NOT NULL
$$;
COMMENT ON FUNCTION tiles.streets(integer, integer, integer) IS
  '{"description": "Named streets (line label demo)", "public": true, "minzoom": 10,
    "bounds": [4.38, 51.86, 4.58, 51.98],
    "vector_layers": [{"id": "streets", "fields": {"name": "String", "kmh": "Number"}}]}';

-- {"from": "lon,lat", "to": "lon,lat"} -> GeoJSON route with travel time.
CREATE OR REPLACE FUNCTION api.route(params jsonb) RETURNS jsonb
LANGUAGE plpgsql STABLE AS $$
DECLARE
    a geometry := ST_SetSRID(ST_MakePoint(split_part(params ->> 'from', ',', 1)::float8, split_part(params ->> 'from', ',', 2)::float8), 4326);
    b geometry := ST_SetSRID(ST_MakePoint(split_part(params ->> 'to', ',', 1)::float8, split_part(params ->> 'to', ',', 2)::float8), 4326);
    start_v bigint := (SELECT id FROM public.road_vertices ORDER BY geom <-> a LIMIT 1);
    end_v bigint := (SELECT id FROM public.road_vertices ORDER BY geom <-> b LIMIT 1);
    route jsonb;
BEGIN
    IF params ->> 'from' IS NULL OR params ->> 'to' IS NULL THEN
        RAISE EXCEPTION 'from and to are required, as "lon,lat"';
    END IF;
    SELECT jsonb_build_object(
        'type', 'FeatureCollection',
        'features', jsonb_build_array(jsonb_build_object(
            'type', 'Feature',
            'geometry', ST_AsGeoJSON(ST_LineMerge(ST_Collect(r.geom ORDER BY d.seq)))::jsonb,
            'properties', jsonb_build_object('minutes', round((max(d.agg_cost) / 60)::numeric, 1), 'segments', count(*)))))
    INTO route
    FROM pgr_dijkstra(
        'SELECT id, source, target,
                ST_Length(geom::geography) / (kmh / 3.6) AS cost,
                ST_Length(geom::geography) / (kmh / 3.6) AS reverse_cost
         FROM public.roads',
        start_v, end_v, directed := false) d
    JOIN public.roads r ON r.id = d.edge;
    IF route -> 'features' -> 0 -> 'geometry' = 'null'::jsonb OR start_v = end_v THEN
        RAISE EXCEPTION 'no route between those points';
    END IF;
    RETURN route;
END
$$;
COMMENT ON FUNCTION api.route(jsonb) IS
  '{"description": "Fastest route over the demo street grid: ?from=lon,lat&to=lon,lat", "public": true}';

-- Row-level security applies to query functions too: only the caller's tenant's depots.
CREATE OR REPLACE FUNCTION api.my_depots(params jsonb) RETURNS jsonb
LANGUAGE sql STABLE AS $$
  SELECT jsonb_build_object('tenant', planisphere.tenant(),
                            'depots', coalesce(jsonb_agg(name ORDER BY name), '[]'::jsonb))
  FROM public.depots
$$;
COMMENT ON FUNCTION api.my_depots(jsonb) IS 'Depots visible to the caller (row-level security)';

GRANT USAGE ON SCHEMA api TO planisphere_reader;
GRANT SELECT ON public.roads, public.road_vertices TO planisphere_reader;
