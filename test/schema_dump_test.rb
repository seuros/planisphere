# frozen_string_literal: true

require 'test_helper'
require 'stringio'

# The install SQL survives schema.rb: fx dumps the functions (planisphere is on the dummy's
# schema_search_path), and a database loaded from that dump has them.
class SchemaDumpTest < Minitest::Test
  include DatabaseHelper

  FRESH = 'planisphere_schema_load'

  def setup
    database_url
    connection.execute('SET client_min_messages = warning')
    connection.execute('CREATE EXTENSION IF NOT EXISTS postgis')
    connection.execute(Planisphere.sql(:auth))
    connection.execute(Planisphere.sql(:changes))
  end

  def test_fx_dumps_the_planisphere_functions
    schema = dump
    assert_includes schema, 'create_schema "planisphere"'
    assert_includes schema, 'enable_extension "postgis"'
    %w[claims claim tenant notify_change notify_layer_change].each do |function|
      assert_includes schema, "create_function :#{function}", function
    end
  end

  def test_a_database_loaded_from_schema_rb_has_them
    schema = dump
    connection.execute("DROP DATABASE IF EXISTS #{FRESH} WITH (FORCE)")
    connection.execute("CREATE DATABASE #{FRESH}")
    ActiveRecord::Base.establish_connection(ActiveRecord::Base.connection_db_config.configuration_hash
                                              .merge(url: fresh_url))
    ActiveRecord::Schema.verbose = false
    eval(schema) # rubocop:disable Security/Eval -- loading a schema.rb, as db:schema:load does

    %w[planisphere.tenant() planisphere.notify_change(text,text,geometry)].each do |signature|
      assert ActiveRecord::Base.connection.select_value("SELECT to_regprocedure('#{signature}')::text"), signature
    end
  ensure
    ActiveRecord::Base.establish_connection(:test)
    connection.execute("DROP DATABASE IF EXISTS #{FRESH} WITH (FORCE)")
  end

  private

  def connection = ActiveRecord::Base.connection

  def dump
    io = StringIO.new
    ActiveRecord::SchemaDumper.dump(ActiveRecord::Base.connection_pool, io)
    io.string
  end

  def fresh_url
    URI(database_url).tap { _1.path = "/#{FRESH}" }.to_s
  end
end
