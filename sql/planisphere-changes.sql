CREATE SCHEMA IF NOT EXISTS planisphere;

CREATE OR REPLACE FUNCTION planisphere.notify_change(layer text, tenant text DEFAULT NULL, bbox geometry DEFAULT NULL)
RETURNS void LANGUAGE sql VOLATILE AS $$
  SELECT pg_notify('planisphere_changes', json_build_object(
    'layer', layer,
    'tenant', tenant,
    'bbox', CASE WHEN bbox IS NULL THEN NULL ELSE (
      SELECT json_build_array(ST_XMin(b), ST_YMin(b), ST_XMax(b), ST_YMax(b))
      FROM (SELECT ST_Transform(bbox, 4326)::box2d AS b) e) END
  )::text)
$$;

CREATE OR REPLACE FUNCTION planisphere.notify_layer_change() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    layer text := TG_ARGV[0];
    tenant_column text := TG_ARGV[1];
    tenant text;
BEGIN
    IF tenant_column IS NULL THEN
        PERFORM planisphere.notify_change(layer);
        RETURN NULL;
    END IF;
    IF TG_OP IN ('UPDATE', 'DELETE') THEN
        tenant := to_jsonb(OLD) ->> tenant_column;
        PERFORM planisphere.notify_change(layer, tenant);
    END IF;
    IF TG_OP IN ('INSERT', 'UPDATE') THEN
        tenant := to_jsonb(NEW) ->> tenant_column;
        PERFORM planisphere.notify_change(layer, tenant);
    END IF;
    RETURN NULL;
END
$$;

GRANT USAGE ON SCHEMA planisphere TO PUBLIC;
GRANT EXECUTE ON FUNCTION planisphere.notify_change(text, text, geometry) TO PUBLIC;
