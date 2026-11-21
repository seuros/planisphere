-- Geocoder lookups, installed by `planisphere geocoder sync` (CREATE OR REPLACE on every run).
-- Placeholders filled by src/geocoder/sql.rs, named here without their delimiters
-- (a placeholder in a comment would be filled too):
--   schema         quoted geocoder schema
--   search_path    geocoder, PostGIS and pg_trgm schemas, then pg_temp
--   name_ok        street name d.street matches v_street (pg_trgm `%`, else case-insensitive equality)
--   name_sim       0..1 similarity of d.street to v_street
--   street_names   country-wide (street, sim) matches from the streets table, index-backed
--   scored         best row of candidates c on names n INTO cand (src/geocoder/sql.rs)

CREATE OR REPLACE FUNCTION @schema@.address_search(params jsonb) RETURNS jsonb
LANGUAGE plpgsql STABLE
SET search_path = @search_path@
AS $function$
DECLARE
  unknown text;
  v_country text;
  v_street text;
  v_number text;
  v_postcode text;
  v_city text;
  best record;
  cand record;
  have boolean := false;
  -- best.place once best is set; PL/pgSQL does not short-circuit, so best is never read
  -- before then.
  best_place double precision := -1;
  point geometry;
  v_precision text;
BEGIN
  IF params IS NULL OR jsonb_typeof(params) <> 'object' THEN
    RAISE EXCEPTION 'address_search expects a JSON object';
  END IF;
  SELECT string_agg(k, ', ' ORDER BY k) INTO unknown
    FROM jsonb_object_keys(params) AS k
   WHERE k <> ALL (ARRAY['country', 'street', 'housenumber', 'postcode', 'city']);
  IF unknown IS NOT NULL THEN
    RAISE EXCEPTION 'unknown parameter(s) %: use country, street, housenumber, postcode, city', unknown;
  END IF;

  v_country := upper(btrim(params->>'country'));
  v_street := nullif(btrim(params->>'street'), '');
  v_number := nullif(regexp_replace(lower(params->>'housenumber'), '\s+', '', 'g'), '');
  v_postcode := nullif(upper(btrim(params->>'postcode')), '');
  v_city := nullif(lower(btrim(params->>'city')), '');

  IF v_country IS NULL OR v_country !~ '^[A-Z]{2}$' THEN
    RAISE EXCEPTION 'country is required: an ISO 3166-1 alpha-2 code such as LU';
  END IF;
  IF NOT EXISTS (SELECT 1 FROM @schema@.sources s WHERE s.country = v_country) THEN
    RAISE EXCEPTION 'country % is not loaded in this geocoder', v_country;
  END IF;
  IF v_street IS NULL AND v_postcode IS NULL THEN
    RAISE EXCEPTION 'street or postcode is required';
  END IF;

  -- The street decides (similarity, plus an exact postcode and city); the house number only
  -- picks among rows of that street, so a wrong street never wins on its house number.
  --
  -- The best row is searched narrowest first: the given postcode, then the given city,
  -- then the whole country. A row outside the postcode can score at most 1 (a perfect
  -- street) plus 0.25 for the city; outside both, at most 1. A wider pass runs only when
  -- the best so far is below that, so the answer is the one a full scan would give.
  IF v_street IS NOT NULL THEN
    IF v_postcode IS NOT NULL THEN
      WITH c AS MATERIALIZED (
        SELECT a.* FROM @schema@.addresses a
         WHERE a.country = v_country AND a.postcode = v_postcode AND a.street IS NOT NULL
      ), n AS (
        SELECT d.street, @name_sim@ AS sim
          FROM (SELECT DISTINCT c.street FROM c) d
         WHERE @name_ok@
      )
      @scored@
      IF FOUND THEN
        best := cand;
        best_place := cand.place;
        have := true;
      END IF;
    END IF;

    IF v_city IS NOT NULL AND best_place < 1.25 THEN
      WITH c AS MATERIALIZED (
        SELECT a.* FROM @schema@.addresses a
         WHERE a.country = v_country AND lower(a.city) = v_city AND a.street IS NOT NULL
      ), n AS (
        SELECT d.street, @name_sim@ AS sim
          FROM (SELECT DISTINCT c.street FROM c) d
         WHERE @name_ok@
      )
      @scored@
      IF FOUND THEN
        IF NOT have THEN
          best := cand;
          have := true;
        ELSIF (cand.place, cand.number, -cand.osm_id) > (best.place, best.number, -best.osm_id) THEN
          best := cand;
        END IF;
        best_place := best.place;
      END IF;
    END IF;

    IF best_place < 1 THEN
      WITH n AS MATERIALIZED (
        @street_names@
      ), c AS (
        SELECT a.* FROM @schema@.addresses a JOIN n ON a.street = n.street
         WHERE a.country = v_country
      )
      @scored@
      IF FOUND THEN
        IF NOT have THEN
          best := cand;
          have := true;
        ELSIF (cand.place, cand.number, -cand.osm_id) > (best.place, best.number, -best.osm_id) THEN
          best := cand;
        END IF;
        best_place := best.place;
      END IF;
    END IF;
  ELSE
    SELECT s.*, s.place + s.number AS score INTO best
      FROM (SELECT a.*,
                   (CASE WHEN lower(a.city) = v_city THEN 0.25 ELSE 0 END)::double precision AS place,
                   CASE WHEN regexp_replace(lower(a.housenumber), '\s+', '', 'g') = v_number
                        THEN 1 ELSE 0 END AS number
              FROM @schema@.addresses a
             WHERE a.country = v_country AND a.postcode = v_postcode) s
     ORDER BY s.place DESC, s.number DESC, s.osm_id
     LIMIT 1;
    have := FOUND;
  END IF;
  IF NOT have THEN
    RETURN '{}'::jsonb;
  END IF;

  IF v_number IS NOT NULL
     AND regexp_replace(lower(best.housenumber), '\s+', '', 'g') = v_number THEN
    RETURN jsonb_strip_nulls(jsonb_build_object(
      'lat', round(ST_Y(best.geom::geometry)::numeric, 7),
      'lng', round(ST_X(best.geom::geometry)::numeric, 7),
      'precision', 'address',
      'score', round(best.score::numeric, 3),
      'matched', jsonb_build_object(
        'country', v_country, 'housenumber', best.housenumber, 'street', best.street,
        'postcode', best.postcode, 'city', best.city, 'osm_id', best.osm_id)));
  END IF;

  -- No house number match: the address point nearest the centre of the street (within the
  -- matched postcode) or of the postcode, so the answer always lies on a real address.
  -- centre is MATERIALIZED: inlined, the aggregate would be recomputed for every point.
  IF v_street IS NOT NULL THEN
    v_precision := 'street';
    WITH pts AS (
      SELECT a.geom::geometry AS g FROM @schema@.addresses a
       WHERE a.country = v_country AND a.street = best.street
         AND (best.postcode IS NULL OR a.postcode = best.postcode)
    ), centre AS MATERIALIZED (SELECT ST_Centroid(ST_Collect(g)) AS g FROM pts)
    SELECT pts.g INTO point FROM pts, centre ORDER BY pts.g <-> centre.g LIMIT 1;
  ELSE
    v_precision := 'postcode';
    WITH pts AS (
      SELECT a.geom::geometry AS g FROM @schema@.addresses a
       WHERE a.country = v_country AND a.postcode = v_postcode
    ), centre AS MATERIALIZED (SELECT ST_Centroid(ST_Collect(g)) AS g FROM pts)
    SELECT pts.g INTO point FROM pts, centre ORDER BY pts.g <-> centre.g LIMIT 1;
  END IF;
  RETURN jsonb_strip_nulls(jsonb_build_object(
    'lat', round(ST_Y(point)::numeric, 7),
    'lng', round(ST_X(point)::numeric, 7),
    'precision', v_precision,
    'score', round(best.score::numeric, 3),
    'matched', jsonb_build_object(
      'country', v_country,
      'street', CASE WHEN v_precision = 'street' THEN best.street END,
      'postcode', CASE WHEN v_precision = 'postcode' THEN v_postcode ELSE best.postcode END,
      'city', best.city)));
END
$function$;

COMMENT ON FUNCTION @schema@.address_search(jsonb) IS '{"public": true, "description": "Street-level geocoding from OpenStreetMap addresses. Parameters: country (ISO 3166-1 alpha-2, required), street, housenumber, postcode, city. Returns the best match as lat, lng, precision (address, street or postcode), score and the matched fields, or {} when nothing matches."}';

CREATE OR REPLACE FUNCTION @schema@.address_reverse(params jsonb) RETURNS jsonb
LANGUAGE plpgsql STABLE
SET search_path = @search_path@
AS $function$
DECLARE
  unknown text;
  v_lat double precision;
  v_lng double precision;
  here geography;
  best record;
BEGIN
  IF params IS NULL OR jsonb_typeof(params) <> 'object' THEN
    RAISE EXCEPTION 'address_reverse expects a JSON object';
  END IF;
  SELECT string_agg(k, ', ' ORDER BY k) INTO unknown
    FROM jsonb_object_keys(params) AS k
   WHERE k <> ALL (ARRAY['lat', 'lng']);
  IF unknown IS NOT NULL THEN
    RAISE EXCEPTION 'unknown parameter(s) %: use lat, lng', unknown;
  END IF;
  IF params->>'lat' IS NULL OR params->>'lng' IS NULL THEN
    RAISE EXCEPTION 'lat and lng are required';
  END IF;
  BEGIN
    v_lat := (params->>'lat')::double precision;
    v_lng := (params->>'lng')::double precision;
  EXCEPTION WHEN invalid_text_representation OR numeric_value_out_of_range THEN
    RAISE EXCEPTION 'lat and lng must be numbers';
  END;
  -- NaN compares above every number, so it fails these ranges too.
  IF NOT (v_lat BETWEEN -90 AND 90) OR NOT (v_lng BETWEEN -180 AND 180) THEN
    RAISE EXCEPTION 'lat must be within -90..90 and lng within -180..180';
  END IF;

  here := ST_SetSRID(ST_MakePoint(v_lng, v_lat), 4326)::geography;
  SELECT a.*, ST_Distance(a.geom, here) AS distance
    INTO best
    FROM @schema@.addresses a
   WHERE a.housenumber IS NOT NULL AND ST_DWithin(a.geom, here, 100)
   ORDER BY distance, a.osm_id
   LIMIT 1;
  IF NOT FOUND THEN
    RETURN '{}'::jsonb;
  END IF;
  RETURN jsonb_strip_nulls(jsonb_build_object(
    'lat', round(ST_Y(best.geom::geometry)::numeric, 7),
    'lng', round(ST_X(best.geom::geometry)::numeric, 7),
    'distance_m', round(best.distance::numeric, 1),
    'precision', 'address',
    'address', jsonb_build_object(
      'country', best.country, 'housenumber', best.housenumber, 'street', best.street,
      'postcode', best.postcode, 'city', best.city, 'osm_id', best.osm_id)));
END
$function$;

COMMENT ON FUNCTION @schema@.address_reverse(jsonb) IS '{"public": true, "description": "Reverse geocoding from OpenStreetMap addresses. Parameters: lat, lng (WGS 84). Returns the nearest address with a house number within 100 m, with lat, lng, distance_m and its fields, or {} when there is none."}';
