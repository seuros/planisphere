# frozen_string_literal: true

require 'test_helper'
require 'openssl'
require 'socket'
require 'tmpdir'
require 'uri'

# The Ruby side against a real server: tokens it accepts, the MCP handshake, and
# notifications through PostGIS. Needs $PLANISPHERE_TEST_DATABASE_URL (a superuser on
# PostgreSQL 18 + PostGIS) and a built binary (cargo build, or $PLANISPHERE_EXECUTABLE).
class ServerTest < Minitest::Test
  ROOT = File.expand_path('..', __dir__)
  SCHEMA = 'planisphere_rb_test'
  ROLE = 'planisphere_rb_test'

  class << self
    attr_accessor :server
  end

  def setup
    skip 'needs $PLANISPHERE_TEST_DATABASE_URL' unless ENV['PLANISPHERE_TEST_DATABASE_URL']
    require 'pg'
    self.class.server ||= start_server
    @url, @key = self.class.server
  end

  def test_ready_and_layers
    client = Planisphere::Client.new(url: @url)
    assert client.ready?
    assert_equal %w[open_tiles secret_tiles], client.layers.map { _1['id'] }.sort
    assert_match %r{/tiles/open_tiles/\{z\}/\{x\}/\{y\}\.mvt\z}, client.tilejson(:open_tiles).fetch('tiles').first
  end

  def test_the_server_accepts_ruby_minted_tokens
    error = assert_raises(Planisphere::Client::Error) { Planisphere::Client.new(url: @url).tile(:secret_tiles, 0, 0, 0) }
    assert_equal 401, error.status

    token = Planisphere::Token.new(key: @key, issuer: 'rbtest').mint(tenant: 'acme')
    assert_nil Planisphere::Client.new(url: @url, token:).tile(:secret_tiles, 0, 0, 0)

    forged = Planisphere::Token.new(key: OpenSSL::PKey.generate_key('ED25519'), issuer: 'rbtest').mint
    error = assert_raises(Planisphere::Client::Error) { Planisphere::Client.new(url: @url, token: forged).tile(:secret_tiles, 0, 0, 0) }
    assert_equal 401, error.status
  end

  def test_admin_tools_over_mcp
    admin = Planisphere::Client.new(url: @url).admin
    assert_includes admin.tools.map { _1['name'] }, 'probe_tile'
    assert_equal %w[open_tiles secret_tiles], admin.list_layers['layers'].map { _1['id'] }.sort
    assert_equal 'open_tiles', admin.probe_tile(:open_tiles, 0, 0, 0)['layer']
    assert admin.reload.key?('generation')
    assert admin.status
  ensure
    admin&.close
  end

  def test_reload_and_change_notifications_reach_postgres
    listener = PG.connect(ENV.fetch('PLANISPHERE_TEST_DATABASE_URL'))
    listener.exec('LISTEN planisphere_reload; LISTEN planisphere_changes')
    sender = PG.connect(ENV.fetch('PLANISPHERE_TEST_DATABASE_URL'))
    database = Planisphere::Database.new(sender)

    database.reload('ruby test')
    assert_equal %w[planisphere_reload ruby\ test], next_notification(listener)

    database.changed(:open_tiles, tenant: 'acme', bbox: [4.3, 50.8, 4.5, 50.9])
    channel, payload = next_notification(listener)
    assert_equal 'planisphere_changes', channel
    change = JSON.parse(payload)
    assert_equal %w[open_tiles acme], change.values_at('layer', 'tenant')
    assert_equal [4.3, 50.8, 4.5, 50.9], change['bbox'].map { _1.round(6) }

    projected = Struct.new(:as_text, :srid).new('POLYGON((0 0, 111319.49 0, 111319.49 111325.14, 0 111325.14, 0 0))', 3857)
    database.changed(:open_tiles, bbox: projected)
    bbox = JSON.parse(next_notification(listener)[1])['bbox']
    assert_in_delta 1.0, bbox[2], 1e-4, 'transformed from Web Mercator to WGS84'
  ensure
    listener&.close
    sender&.close
  end

  def test_activerecord_notifications_follow_the_transaction
    require 'active_record'
    ActiveRecord::Base.establish_connection(ENV.fetch('PLANISPHERE_TEST_DATABASE_URL'))
    listener = PG.connect(ENV.fetch('PLANISPHERE_TEST_DATABASE_URL'))
    listener.exec('LISTEN planisphere_changes')
    Planisphere.config.connection = -> { ActiveRecord::Base.connection }

    ActiveRecord::Base.transaction do
      Planisphere.changed(:open_tiles, tenant: 'rolled-back')
      raise ActiveRecord::Rollback
    end
    ActiveRecord::Base.transaction { Planisphere.changed(:open_tiles, tenant: 'committed') }

    assert_equal 'committed', JSON.parse(next_notification(listener)[1])['tenant']
  ensure
    Planisphere.config.connection = nil
    ActiveRecord::Base.remove_connection
    listener&.close
  end

  private

  def next_notification(connection)
    channel = payload = nil
    connection.wait_for_notify(5) { |c, _pid, p| channel, payload = c, p }
    flunk 'no notification within 5 s' unless channel
    # The DDL in setup fires the reload trigger too; skip those.
    payload&.start_with?('CREATE', 'DROP', 'COMMENT', 'GRANT') ? next_notification(connection) : [channel, payload]
  end

  def start_server
    binary = ENV['PLANISPHERE_EXECUTABLE'] || File.join(ROOT, 'target/debug/planisphere')
    skip "no server binary at #{binary} (cargo build)" unless File.executable?(binary)

    prepare_database
    dir = Dir.mktmpdir('planisphere-rb')
    key = OpenSSL::PKey.generate_key('ED25519')
    File.write(File.join(dir, 'rbtest.pub.pem'), key.public_to_pem)
    port = TCPServer.open('127.0.0.1', 0) { _1.addr[1] }
    File.write(File.join(dir, 'planisphere.toml'), <<~TOML)
      listen = "127.0.0.1:#{port}"
      [database]
      url = "#{role_url}"
      [tiles]
      schemas = ["#{SCHEMA}"]
      [rate_limit]
      requests_per_sec = 0
      [auth]
      [[auth.issuers]]
      iss = "rbtest"
      public_key = "rbtest.pub.pem"
      algorithm = "EdDSA"
    TOML
    log = File.join(dir, 'server.log')
    pid = Process.spawn(binary, '-c', File.join(dir, 'planisphere.toml'), 'serve', out: log, err: log)
    Minitest.after_run do
      Process.kill('TERM', pid)
      Process.wait(pid)
    end

    url = "http://127.0.0.1:#{port}"
    client = Planisphere::Client.new(url:)
    100.times do
      break if client.ready?

      sleep 0.1
    end
    flunk "server did not become ready:\n#{File.read(log)}" unless client.ready?
    [url, key]
  end

  # Auth refuses superuser roles, so the server connects as a plain one.
  def prepare_database
    admin = PG.connect(ENV.fetch('PLANISPHERE_TEST_DATABASE_URL'))
    admin.exec('SET client_min_messages = warning')
    admin.exec('CREATE EXTENSION IF NOT EXISTS postgis')
    %w[planisphere-auth planisphere-changes].each { admin.exec(File.read(File.join(ROOT, "sql/#{_1}.sql"))) }
    admin.exec(<<~SQL)
      DROP SCHEMA IF EXISTS #{SCHEMA} CASCADE;
      CREATE SCHEMA #{SCHEMA};
      CREATE FUNCTION #{SCHEMA}.open_tiles(z integer, x integer, y integer) RETURNS bytea
        LANGUAGE sql STABLE PARALLEL SAFE AS $$ SELECT ''::bytea $$;
      COMMENT ON FUNCTION #{SCHEMA}.open_tiles(integer, integer, integer) IS '{"public": true}';
      CREATE FUNCTION #{SCHEMA}.secret_tiles(z integer, x integer, y integer) RETURNS bytea
        LANGUAGE sql STABLE PARALLEL SAFE AS $$ SELECT ''::bytea $$;
      DO $$ BEGIN
        IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = '#{ROLE}') THEN
          CREATE ROLE #{ROLE} LOGIN PASSWORD '#{ROLE}';
        END IF;
      END $$;
      GRANT USAGE ON SCHEMA #{SCHEMA}, planisphere TO #{ROLE};
      GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA #{SCHEMA} TO #{ROLE};
    SQL
  ensure
    admin&.close
  end

  def role_url
    uri = URI(ENV.fetch('PLANISPHERE_TEST_DATABASE_URL'))
    uri.user = ROLE
    uri.password = ROLE
    uri.to_s
  end
end
