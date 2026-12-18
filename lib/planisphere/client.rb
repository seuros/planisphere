# frozen_string_literal: true

require 'json'
require 'net/http'
require 'uri'

module Planisphere
  # A running planisphere server, over HTTP.
  #
  #   client = Planisphere::Client.new(url: 'http://maps.internal:8080', token: Planisphere.token(tenant: 'acme'))
  #   client.ready?                                       # => true
  #   client.layers.map { _1['id'] }                      # => ["depots", "roads"]
  #   client.query(:address_search, country: 'LU', street: 'boulevard royal')
  #   client.admin.reload                                 # MCP tools, see Client::MCP
  class Client
    # A response planisphere answered with an error; `problem` is its problem+json body.
    class Error < Planisphere::Error
      attr_reader :status, :problem

      def initialize(status, problem)
        @status = status
        @problem = problem
        detail = problem.is_a?(Hash) ? problem['detail'] || problem['title'] : problem
        super("HTTP #{status}#{": #{detail}" if detail && !detail.to_s.empty?}")
      end
    end

    attr_reader :url

    # `token` is a JWT for protected layers and functions; `mcp_token` the admin
    # endpoint's bearer token.
    def initialize(url: Planisphere.config.url, token: nil, mcp_token: Planisphere.config.mcp_token, timeout: 10)
      @url = URI(url.to_s.chomp('/'))
      @token = token
      @mcp_token = mcp_token
      @timeout = timeout
    end

    # Whether the server is up and its database circuit is closed.
    def ready?
      request(Net::HTTP::Get.new(path('/ready'))).is_a?(Net::HTTPSuccess)
    rescue SystemCallError, IOError, Net::OpenTimeout, Net::ReadTimeout
      false
    end

    def health = json(:get, '/health')
    def layers = json(:get, '/tiles').fetch('layers')
    def tilejson(layer) = json(:get, "/tiles/#{escape(layer)}.json")
    def functions = json(:get, '/functions').fetch('functions')
    def metrics = body(:get, '/metrics')

    # One vector tile as MVT bytes; nil when the tile is empty. `params` reach the
    # layer function's `query` argument.
    def tile(layer, z, x, y, **params)
      bytes = body(:get, "/tiles/#{escape(layer)}/#{Integer(z)}/#{Integer(x)}/#{Integer(y)}.mvt", query: params)
      bytes.empty? ? nil : bytes.b
    end

    # Call a query function: GET with `params` as the query string, or POST them as JSON.
    def query(name, params = {}, via: :get)
      case via
      when :get then json(:get, "/functions/#{escape(name)}", query: params)
      when :post then json(:post, "/functions/#{escape(name)}", body: params)
      else raise ArgumentError, "via: :get or :post, not #{via.inspect}"
      end
    end

    # The admin MCP endpoint: status, layer stats, tile probes, reload.
    def admin
      @admin ||= MCP.new(self, token: @mcp_token)
    end

    # @api private
    def request(http_request)
      Net::HTTP.start(@url.host, @url.port, use_ssl: @url.scheme == 'https',
                                            open_timeout: @timeout, read_timeout: @timeout) do |http|
        http.request(http_request)
      end
    end

    # @api private
    def path(suffix, query = nil)
      full = "#{@url.path}#{suffix}"
      query && !query.empty? ? "#{full}?#{URI.encode_www_form(query)}" : full
    end

    private

    def json(method, suffix, query: nil, body: nil)
      text = body(method, suffix, query:, body:)
      text.empty? ? nil : JSON.parse(text)
    end

    def body(method, suffix, query: nil, body: nil)
      http_request = (method == :post ? Net::HTTP::Post : Net::HTTP::Get).new(path(suffix, query))
      http_request['Authorization'] = "Bearer #{@token}" if @token
      if body
        http_request['Content-Type'] = 'application/json'
        http_request.body = JSON.generate(body)
      end
      response = request(http_request)
      return response.body.to_s if response.is_a?(Net::HTTPSuccess)

      raise Error.new(response.code.to_i, problem(response))
    end

    def problem(response)
      JSON.parse(response.body.to_s)
    rescue JSON::ParserError
      response.body.to_s
    end

    def escape(segment)
      URI.encode_www_form_component(segment.to_s)
    end
  end
end
