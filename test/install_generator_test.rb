# frozen_string_literal: true

require 'test_helper'
require 'rails'
require 'active_record'
require 'rails/generators/test_case'
require 'generators/planisphere/install_generator'

module Shop
  class Application < Rails::Application
    config.eager_load = false
    config.logger = Logger.new(nil)
  end
end

class InstallGeneratorTest < Rails::Generators::TestCase
  tests Planisphere::Generators::InstallGenerator
  destination File.expand_path('../tmp/generator', __dir__)
  setup :prepare_destination

  def test_writes_the_config_and_three_migrations
    run_generator

    assert_file 'config/planisphere.toml' do |toml|
      assert_includes toml, 'shop_development'
      assert_includes toml, '# iss = "shop"'
    end
    assert_migration 'db/migrate/install_planisphere_auth.rb' do |migration|
      assert_includes migration, "class InstallPlanisphereAuth < ActiveRecord::Migration[#{ActiveRecord::VERSION::MAJOR}."
      assert_includes migration, 'CREATE OR REPLACE FUNCTION planisphere.tenant()'
      assert_includes migration, 'DROP FUNCTION IF EXISTS planisphere.tenant()'
    end
    assert_migration 'db/migrate/install_planisphere_changes.rb', /planisphere\.notify_change\(layer text/
    assert_migration 'db/migrate/install_planisphere_reload.rb', /CREATE EVENT TRIGGER planisphere_reload/
  end

  def test_migrations_are_valid_ruby
    run_generator
    Dir[File.join(destination_root, 'db/migrate/*.rb')].each do |path|
      assert RubyVM::InstructionSequence.compile_file(path), path
    end
  end

  def test_skip_reload_leaves_out_the_event_trigger
    run_generator %w[--no-reload]
    assert_migration 'db/migrate/install_planisphere_auth.rb'
    assert_no_migration 'db/migrate/install_planisphere_reload.rb'
  end
end
