-- OGC WMS 1.3.0 conformance dataset (TEAM Engine ets-wms13) as planisphere tile functions.
-- Run by dev/cite-wms.sh after ogr2ogr has loaded the shapefiles into schema `cite`
-- (lower-case tables). Each table becomes cite."<LayerName>"(z, x, y): the suite looks
-- layers up by their exact CamelCase names. Development and CI only.
SET search_path = public;

DO $do$
DECLARE
    names text[] := ARRAY['BasicPolygons', 'Bridges', 'Buildings', 'DividedRoutes', 'Forests',
                          'Lakes', 'MapNeatline', 'NamedPlaces', 'Ponds', 'RoadSegments', 'Streams'];
    layer text;
    tbl text;
    columns text;
    extent box2d;
BEGIN
    FOREACH layer IN ARRAY names LOOP
        tbl := lower(layer);
        SELECT string_agg(format('%I', column_name), ', ' ORDER BY ordinal_position)
          INTO columns
          FROM information_schema.columns
         WHERE table_schema = 'cite' AND table_name = tbl AND column_name <> 'geom';
        EXECUTE format('SELECT ST_Extent(geom) FROM cite.%I', tbl) INTO extent;
        EXECUTE format('CREATE INDEX IF NOT EXISTS %I ON cite.%I USING gist (geom)', tbl || '_geom', tbl);

        EXECUTE format($fn$
            CREATE OR REPLACE FUNCTION cite.%1$I(z integer, x integer, y integer)
            RETURNS bytea LANGUAGE sql STABLE PARALLEL SAFE AS $body$
                SELECT ST_AsMVT(t, %2$L, 4096, 'geom')
                FROM (
                    SELECT %3$s,
                           ST_AsMVTGeom(ST_Transform(geom, 3857), ST_TileEnvelope(z, x, y),
                                        4096, 64) AS geom
                    FROM cite.%4$I
                    WHERE geom && ST_Transform(ST_TileEnvelope(z, x, y, margin => 0.02), 4326)
                ) t
            $body$
        $fn$, layer, layer, columns, tbl);

        EXECUTE format('COMMENT ON FUNCTION cite.%I(integer, integer, integer) IS %L', layer,
            jsonb_build_object(
                -- The suite finds dataset layers by this title.
                'title', 'cite:' || layer,
                'description', 'OGC WMS 1.3.0 conformance test dataset',
                'public', true,
                'minzoom', 0,
                'maxzoom', 22,
                'bounds', jsonb_build_array(ST_XMin(extent), ST_YMin(extent),
                                            ST_XMax(extent), ST_YMax(extent))
            )::text);
    END LOOP;
END
$do$;

GRANT USAGE ON SCHEMA cite TO planisphere_reader;
GRANT SELECT ON ALL TABLES IN SCHEMA cite TO planisphere_reader;
GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA cite TO planisphere_reader;
