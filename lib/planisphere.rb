# frozen_string_literal: true

require 'zeitwerk'
require_relative 'planisphere/version'
require_relative 'planisphere/platforms'

loader = Zeitwerk::Loader.for_gem
loader.ignore("#{__dir__}/planisphere/version.rb", "#{__dir__}/planisphere/platforms.rb",
              "#{__dir__}/planisphere/railtie.rb", "#{__dir__}/planisphere/tasks",
              "#{__dir__}/generators")
loader.inflector.inflect('mcp' => 'MCP')
loader.setup

# The planisphere map server, from Ruby: the precompiled binary, tokens it accepts,
# reload and change notifications through the database, and a client for a running server.
module Planisphere
  class Error < StandardError; end
  class UnsupportedPlatform < Error; end

  BUNDLED = File.expand_path('../libexec/planisphere', __dir__)

  class << self
    def config
      @config ||= Configuration.new
    end

    def configure
      yield config
    end

    # Path of the server binary: $PLANISPHERE_EXECUTABLE if set, else the one bundled
    # in this platform gem.
    def executable(bundled: BUNDLED)
      override = ENV.fetch('PLANISPHERE_EXECUTABLE', nil)
      return override if override && !override.empty?
      return bundled if File.executable?(bundled)

      raise UnsupportedPlatform, <<~MESSAGE.chomp
        planisphere #{VERSION} has no precompiled binary for #{Gem::Platform.local}.
        Supported: #{PLATFORMS.keys.join(', ')}.
        Otherwise install the server with `cargo install planisphere` and set PLANISPHERE_EXECUTABLE.
      MESSAGE
    end

    # A token the server accepts, signed with the configured key.
    #
    #   Planisphere.token(subject: user.id, tenant: account.slug, roles: %w[viewer])
    def token(**claims)
      config.signer.mint(**claims)
    end

    # Tell every running server to rediscover its layers now.
    def reload!(reason = 'ruby')
      database.reload(reason)
    end

    # Tell clients showing `layer` to repaint: everyone, or only `tenant`'s users.
    # `bbox` narrows the repaint: `[west, south, east, north]` in WGS84, or a geometry
    # that answers `as_text` and `srid` (RGeo's do). Sent when the transaction commits.
    def changed(layer, tenant: nil, bbox: nil)
      database.changed(layer, tenant:, bbox:)
    end

    SQL_SCRIPTS = %i[auth changes reload].freeze

    # The gem's sql/planisphere-<name>.sql (:auth, :changes or :reload), as shipped: what the
    # install migrations run, and what `psql -f` runs without Rails.
    def sql(name)
      raise ArgumentError, "unknown script #{name.inspect}; one of #{SQL_SCRIPTS.inspect}" unless SQL_SCRIPTS.include?(name.to_sym)

      File.read(File.expand_path("../sql/planisphere-#{name}.sql", __dir__))
    end

    # A client for the running server at the configured URL.
    def client
      Client.new
    end

    private

    def database
      Database.new(config.database_connection)
    end
  end
end

require_relative 'planisphere/railtie' if defined?(Rails::Railtie)
