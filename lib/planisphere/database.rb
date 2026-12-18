# frozen_string_literal: true

module Planisphere
  # Reload and change notifications, sent over the app's own database connection.
  # Inside a transaction they go out at COMMIT, and not at all on rollback.
  class Database
    def initialize(connection)
      @connection = connection
    end

    def reload(reason)
      run('SELECT pg_notify($1, $2)', ['planisphere_reload', reason.to_s])
    end

    # Needs sql/planisphere-changes.sql (installed by `rails g planisphere:install`).
    def changed(layer, tenant: nil, bbox: nil)
      geometry, values = Bbox.sql(bbox, first: 3)
      run("SELECT planisphere.notify_change($1, $2, #{geometry})", [layer.to_s, tenant&.to_s, *values])
    end

    private

    # PG::Connection binds natively; an ActiveRecord connection goes through `quote` and
    # `execute`, so it joins the transaction ActiveRecord has open.
    def run(sql, params)
      if @connection.respond_to?(:exec_params)
        @connection.exec_params(sql, params)
      elsif @connection.respond_to?(:execute) && @connection.respond_to?(:quote)
        @connection.execute(sql.gsub(/\$(\d+)/) { @connection.quote(params.fetch(Regexp.last_match(1).to_i - 1)) })
      else
        raise Error, "#{@connection.class} is neither a PG::Connection nor an ActiveRecord connection"
      end
      nil
    end
  end
end
