# frozen_string_literal: true

require 'test_helper'

class DatabaseTest < Minitest::Test
  # Records what a PG::Connection would be asked to run.
  class FakePG
    attr_reader :calls

    def initialize = @calls = []
    def exec_params(sql, params) = @calls << [sql, params]
  end

  # Quacks like an ActiveRecord connection: quote and execute.
  class FakeActiveRecord
    attr_reader :statements

    def initialize = @statements = []
    def execute(sql) = @statements << sql

    def quote(value)
      case value
      when nil then 'NULL'
      when Numeric then value.to_s
      else "'#{value.to_s.gsub("'", "''")}'"
      end
    end
  end

  Geometry = Struct.new(:as_text, :srid)

  def test_reload_notifies_with_the_reason
    pg = FakePG.new
    Planisphere::Database.new(pg).reload('deploy')
    assert_equal [['SELECT pg_notify($1, $2)', %w[planisphere_reload deploy]]], pg.calls
  end

  def test_changed_with_a_wgs84_bbox
    pg = FakePG.new
    Planisphere::Database.new(pg).changed(:depots, tenant: 42, bbox: [4.3, 50.8, 4.5, 50.9])
    sql, params = pg.calls.first
    assert_equal 'SELECT planisphere.notify_change($1, $2, ' \
                 'ST_MakeEnvelope($3::float8, $4::float8, $5::float8, $6::float8, 4326))', sql
    assert_equal ['depots', '42', 4.3, 50.8, 4.5, 50.9], params
  end

  def test_changed_with_a_geometry_keeps_its_srid
    pg = FakePG.new
    Planisphere::Database.new(pg).changed('roads', bbox: Geometry.new('POLYGON((0 0,1 0,1 1,0 0))', 3857))
    assert_equal ['SELECT planisphere.notify_change($1, $2, ST_GeomFromEWKT($3))',
                  ['roads', nil, 'SRID=3857;POLYGON((0 0,1 0,1 1,0 0))']], pg.calls.first
  end

  def test_activerecord_connections_get_quoted_sql
    ar = FakeActiveRecord.new
    Planisphere::Database.new(ar).changed('depots', tenant: "o'hara")
    assert_equal ["SELECT planisphere.notify_change('depots', 'o''hara', NULL)"], ar.statements
  end

  def test_rejects_bboxes_it_cannot_place
    db = Planisphere::Database.new(FakePG.new)
    assert_raises(ArgumentError) { db.changed('x', bbox: [1, 2, 3]) }
    assert_raises(ArgumentError) { db.changed('x', bbox: [1, 2, 3, Float::NAN]) }
    assert_raises(ArgumentError) { db.changed('x', bbox: 'POINT(0 0)') }
    assert_raises(ArgumentError) { db.changed('x', bbox: Geometry.new('POINT(0 0)', 0)) }
  end

  def test_rejects_unknown_connections
    assert_raises(Planisphere::Error) { Planisphere::Database.new(Object.new).reload('x') }
  end

  def test_module_helpers_use_the_configured_connection
    pg = FakePG.new
    Planisphere.config.connection = -> { pg }
    Planisphere.reload!
    Planisphere.changed(:depots, tenant: 'acme')
    assert_equal %w[planisphere_reload ruby], pg.calls[0][1]
    assert_equal ['depots', 'acme'], pg.calls[1][1]
  ensure
    Planisphere.config.connection = nil
  end
end
