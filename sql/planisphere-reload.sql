CREATE SCHEMA IF NOT EXISTS planisphere;

CREATE OR REPLACE FUNCTION planisphere.notify_reload() RETURNS event_trigger
LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_notify('planisphere_reload', tg_tag);
END
$$;

DROP EVENT TRIGGER IF EXISTS planisphere_reload;
CREATE EVENT TRIGGER planisphere_reload ON ddl_command_end
    WHEN TAG IN (
        'CREATE FUNCTION', 'ALTER FUNCTION', 'DROP FUNCTION', 'COMMENT',
        'CREATE EXTENSION', 'ALTER EXTENSION', 'DROP EXTENSION',
        'CREATE SCHEMA', 'DROP SCHEMA', 'GRANT', 'REVOKE'
    )
    EXECUTE FUNCTION planisphere.notify_reload();
