CREATE SCHEMA IF NOT EXISTS planisphere;

CREATE OR REPLACE FUNCTION planisphere.claims() RETURNS jsonb
LANGUAGE sql STABLE PARALLEL SAFE
AS $$ SELECT nullif(current_setting('request.jwt.claims', true), '')::jsonb $$;

CREATE OR REPLACE FUNCTION planisphere.claim(name text) RETURNS text
LANGUAGE sql STABLE PARALLEL SAFE
AS $$ SELECT planisphere.claims() ->> name $$;

CREATE OR REPLACE FUNCTION planisphere.tenant() RETURNS text
LANGUAGE sql STABLE PARALLEL SAFE
AS $$ SELECT planisphere.claim('tenant') $$;

GRANT USAGE ON SCHEMA planisphere TO PUBLIC;
GRANT EXECUTE ON FUNCTION planisphere.claims(), planisphere.claim(text), planisphere.tenant() TO PUBLIC;
