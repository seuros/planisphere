# frozen_string_literal: true

module Planisphere
  # Where the server is and how to talk to it. The server's own settings stay in its
  # TOML file; this only holds what Ruby needs to reach it.
  class Configuration
    # Base URL of the running server, for Client.
    attr_accessor :url
    # Bearer token for the admin MCP endpoint; not needed on a loopback listener.
    attr_accessor :mcp_token
    # The server's config file, for the rake tasks.
    attr_accessor :config_path
    # `iss` of the tokens this app signs; must match an `[[auth.issuers]]` entry.
    attr_accessor :issuer
    # `aud` the server expects (its `auth.audience`).
    attr_accessor :audience
    # Private key (PEM string or OpenSSL::PKey) that signs tokens.
    attr_accessor :signing_key
    # `kid` header, when the server picks keys from a JWKS.
    attr_accessor :key_id
    # Token lifetime in seconds.
    attr_accessor :token_ttl
    # The database connection that carries reload and change notifications: a PG::Connection,
    # an ActiveRecord connection, or something callable returning one. Default: ActiveRecord's.
    attr_writer :connection

    def initialize
      @url = ENV.fetch('PLANISPHERE_URL', 'http://127.0.0.1:8080')
      @mcp_token = ENV.fetch('PLANISPHERE_MCP_TOKEN', nil)
      @config_path = ENV.fetch('PLANISPHERE_CONFIG', 'planisphere.toml')
      @audience = 'planisphere'
      @token_ttl = 600
    end

    def signer
      raise Error, 'Planisphere.config.signing_key is not set' unless signing_key
      raise Error, 'Planisphere.config.issuer is not set' unless issuer

      Token.new(key: signing_key, issuer:, audience:, key_id:, ttl: token_ttl)
    end

    def database_connection
      connection = @connection
      connection ||= -> { ActiveRecord::Base.connection } if defined?(ActiveRecord::Base)
      raise Error, 'Planisphere.config.connection is not set' unless connection

      connection.respond_to?(:call) ? connection.call : connection
    end
  end
end
