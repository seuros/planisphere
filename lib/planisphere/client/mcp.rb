# frozen_string_literal: true

require 'json'
require 'net/http'

module Planisphere
  class Client
    # The admin MCP endpoint (`/mcp`), spoken directly: one session, opened on first use.
    # Each tool returns its structured result as a Hash.
    #
    #   admin = Planisphere.client.admin
    #   admin.status['circuit']
    #   admin.probe_tile(:depots, 4, 8, 5, claims: { tenant: 'acme' })
    #   admin.reload['changes']
    class MCP
      PROTOCOL_VERSION = '2025-06-18'

      # A tool or protocol error the server reported.
      class Error < Planisphere::Error; end

      def initialize(client, token: nil)
        @client = client
        @token = token
        @session = nil
        @protocol = nil
        @ids = 0
      end

      def status = call_tool('status')
      def list_layers = call_tool('list_layers')
      def describe_layer(layer) = call_tool('describe_layer', layer: layer.to_s)
      def layer_stats = call_tool('layer_stats')
      def hot_tiles(**options) = call_tool('hot_tiles', **options)
      def reload = call_tool('reload')

      # Render one tile through the circuit breaker; `claims` shows what a tenant would see.
      def probe_tile(layer, z, x, y, query: nil, claims: nil)
        arguments = { layer: layer.to_s, z:, x:, y: }
        arguments[:query] = query.to_h { |k, v| [k.to_s, v.to_s] } if query
        arguments[:claims] = claims if claims
        call_tool('probe_tile', **arguments)
      end

      def tools
        rpc('tools/list').fetch('tools')
      end

      def call_tool(name, **arguments)
        result = rpc('tools/call', name:, arguments:)
        raise Error, "#{name}: #{text(result)}" if result['isError']

        result['structuredContent'] || parse_text(result)
      end

      # End the session on the server.
      def close
        return unless @session

        @client.request(with_headers(Net::HTTP::Delete.new(@client.path('/mcp'))))
        @session = nil
      end

      private

      def rpc(method, retried: false, **params)
        open_session unless @session
        response = post(method:, params:, id: next_id)
        if response.code == '404' && !retried
          # The server forgot the session (restart or expiry): open a new one, once.
          @session = nil
          return rpc(method, retried: true, **params)
        end
        message = message(response)
        raise Error, "#{method}: #{message['error']['message']}" if message['error']

        message.fetch('result')
      end

      def open_session
      @protocol = nil
        response = post(method: 'initialize', id: next_id, params: {
                          protocolVersion: PROTOCOL_VERSION,
                          capabilities: {},
                          clientInfo: { name: 'planisphere-ruby', version: Planisphere::VERSION }
                        })
        result = message(response).fetch('result') { raise Error, "initialize: #{response.body}" }
        @session = response['Mcp-Session-Id']
        @protocol = result['protocolVersion'] || PROTOCOL_VERSION
        post(method: 'notifications/initialized')
      end

      def post(payload)
        request = with_headers(Net::HTTP::Post.new(@client.path('/mcp')))
        request['Content-Type'] = 'application/json'
        request['Accept'] = 'application/json, text/event-stream'
        request.body = JSON.generate({ jsonrpc: '2.0' }.merge(payload))
        @client.request(request)
      end

      def with_headers(request)
        request['Authorization'] = "Bearer #{@token}" if @token
        request['Mcp-Session-Id'] = @session if @session
        request['MCP-Protocol-Version'] = @protocol if @protocol
        request
      end

      # The JSON-RPC response, whether it came back as JSON or as a server-sent event.
      def message(response)
        unless response.is_a?(Net::HTTPSuccess)
          raise Error, "HTTP #{response.code} from /mcp: #{response.body.to_s.strip}"
        end

        body = response.body.to_s
        return JSON.parse(body) unless response['Content-Type'].to_s.start_with?('text/event-stream')

        events = body.split(/\r?\n\r?\n/).filter_map do |event|
          data = event.lines.grep(/\Adata:/).map { |line| line.sub(/\Adata: ?/, '').chomp }.join("\n")
          JSON.parse(data) unless data.empty?
        end
        events.find { |event| event.key?('result') || event.key?('error') } or
          raise Error, 'no JSON-RPC response in the event stream'
      end

      def parse_text(result)
        JSON.parse(text(result))
      rescue JSON::ParserError
        text(result)
      end

      def text(result)
        Array(result['content']).filter_map { |c| c['text'] }.join("\n")
      end

      def next_id
        @ids += 1
      end
    end
  end
end
