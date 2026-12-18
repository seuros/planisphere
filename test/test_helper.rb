# frozen_string_literal: true

ENV['RAILS_ENV'] = 'test'

require_relative 'dummy/config/environment'
require 'planisphere'
require 'minitest/autorun'

module DatabaseHelper
  def database_url
    ENV['PLANISPHERE_TEST_DATABASE_URL'] or skip 'needs $PLANISPHERE_TEST_DATABASE_URL (PostgreSQL 18 + PostGIS)'
  end
end
