# frozen_string_literal: true

require 'test_helper'

# reload! and changed against PostgreSQL + PostGIS, through a PG connection and through
# the dummy app's ActiveRecord connection.
class NotificationsTest < Minitest::Test
  include DatabaseHelper

  ROOT = File.expand_path('..', __dir__)

  def setup
    url = database_url
    @listener = PG.connect(url)
    @listener.exec('SET client_min_messages = warning')
    @listener.exec('CREATE EXTENSION IF NOT EXISTS postgis')
    @listener.exec(File.read(File.join(ROOT, 'sql/planisphere-changes.sql')))
    @listener.exec('LISTEN planisphere_reload; LISTEN planisphere_changes')
    @sender = PG.connect(url)
  end

  def teardown
    @listener&.close
    @sender&.close
    Planisphere.config.connection = nil
  end

  def test_reload_carries_the_reason
    Planisphere::Database.new(@sender).reload('ruby test')
    assert_equal ['planisphere_reload', 'ruby test'], next_notification
  end

  def test_changed_with_a_wgs84_bbox
    Planisphere::Database.new(@sender).changed(:depots, tenant: 'acme', bbox: [4.3, 50.8, 4.5, 50.9])
    channel, payload = next_notification
    change = JSON.parse(payload)
    assert_equal 'planisphere_changes', channel
    assert_equal %w[depots acme], change.values_at('layer', 'tenant')
    assert_equal [4.3, 50.8, 4.5, 50.9], change['bbox'].map { _1.round(6) }
  end

  def test_changed_with_a_projected_geometry
    square = Struct.new(:as_text, :srid).new('POLYGON((0 0, 111319.49 0, 111319.49 111325.14, 0 111325.14, 0 0))', 3857)
    Planisphere::Database.new(@sender).changed(:depots, bbox: square)
    assert_in_delta 1.0, JSON.parse(next_notification[1])['bbox'][2], 1e-4, 'transformed from Web Mercator to WGS84'
  end

  def test_activerecord_notifications_follow_the_transaction
    ApplicationRecord.transaction do
      Planisphere.changed(:depots, tenant: 'rolled-back')
      raise ActiveRecord::Rollback
    end
    ApplicationRecord.transaction { Planisphere.changed(:depots, tenant: 'committed') }

    assert_equal 'committed', JSON.parse(next_notification[1])['tenant']
  end

  def test_a_model_repaints_with_its_rgeo_geometry
    ApplicationRecord.connection.create_table(:depots, force: true) do |t|
      t.string :tenant
      t.st_polygon :area, srid: 4326
    end
    Depot.reset_column_information
    Planisphere.config.connection = -> { ApplicationRecord.connection }

    Depot.create!(tenant: 'acme', area: 'SRID=4326;POLYGON((4.3 50.8, 4.5 50.8, 4.5 50.9, 4.3 50.9, 4.3 50.8))')

    change = JSON.parse(next_notification[1])
    assert_equal %w[depots acme], change.values_at('layer', 'tenant')
    assert_equal [4.3, 50.8, 4.5, 50.9], change['bbox'].map { _1.round(6) }
  ensure
    ApplicationRecord.connection.drop_table(:depots, if_exists: true)
  end

  private

  def next_notification
    channel = payload = nil
    @listener.wait_for_notify(5) { |c, _pid, p| channel, payload = c, p }
    flunk 'no notification within 5 s' unless channel
    [channel, payload]
  end
end
