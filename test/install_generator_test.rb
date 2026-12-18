# frozen_string_literal: true

require 'test_helper'
require 'rails/generators/test_case'
require 'generators/planisphere/install_generator'

class InstallGeneratorTest < Rails::Generators::TestCase
  tests Planisphere::Generators::InstallGenerator
  destination File.expand_path('../tmp/generator', __dir__)

  setup do
    prepare_destination
    File.write(File.join(destination_root, 'Gemfile'), "source 'https://rubygems.org'\n")
  end

  def test_writes_the_config_and_forward_only_migrations
    run_generator

    assert_file 'config/planisphere.toml' do |toml|
      assert_includes toml, 'dummy_development'
      assert_includes toml, '# iss = "dummy"'
    end
    { 'auth' => 'Auth', 'changes' => 'Changes', 'reload' => 'Reload' }.each do |script, name|
      assert_migration "db/migrate/install_planisphere_#{script}.rb" do |migration|
        assert_includes migration, "class InstallPlanisphere#{name} < ActiveRecord::Migration[#{ActiveRecord::VERSION::MAJOR}."
        assert_includes migration, "execute Planisphere.sql(:#{script})"
        refute_includes migration, 'def down'
      end
    end
  end

  def test_migrations_are_valid_ruby
    run_generator
    Dir[File.join(destination_root, 'db/migrate/*.rb')].each do |path|
      assert RubyVM::InstructionSequence.compile_file(path), path
    end
  end

  def test_adds_fx_and_activerecord_postgis_once
    run_generator
    run_generator
    assert_file 'Gemfile' do |gemfile|
      assert_equal 1, gemfile.scan(/^gem ['"]fx['"]/).size
      assert_equal 1, gemfile.scan(/^gem ['"]activerecord-postgis['"]/).size
    end
  end

  def test_leaves_the_legacy_postgis_adapter_alone
    File.write(File.join(destination_root, 'Gemfile'), "gem 'activerecord-postgis-adapter'\n")
    run_generator
    assert_file 'Gemfile' do |gemfile|
      refute_match(/^gem ['"]activerecord-postgis['"]/, gemfile)
    end
  end

  def test_skip_reload_leaves_out_the_event_trigger
    run_generator %w[--no-reload]
    assert_migration 'db/migrate/install_planisphere_auth.rb'
    assert_no_migration 'db/migrate/install_planisphere_reload.rb'
  end
end
