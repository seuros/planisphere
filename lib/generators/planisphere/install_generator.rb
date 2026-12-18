# frozen_string_literal: true

require 'rails/generators'
require 'rails/generators/active_record'

module Planisphere
  module Generators
    # rails g planisphere:install
    #
    # config/planisphere.toml, fx in the Gemfile, and migrations that run the SQL planisphere
    # builds on: the auth helpers for row-level security, the change trigger behind live
    # maps, and the event trigger that reloads layers on DDL.
    class InstallGenerator < Rails::Generators::Base
      include ActiveRecord::Generators::Migration

      source_root File.expand_path('templates', __dir__)

      class_option :reload, type: :boolean, default: true,
                            desc: 'Reload layers on DDL with an event trigger (its migration needs a superuser)'

      def create_config
        template 'planisphere.toml.tt', 'config/planisphere.toml'
      end

      # fx dumps the functions into schema.rb, so the app keeps the Ruby schema format.
      # activerecord-postgis gives models PostGIS columns as RGeo geometries, and keeps
      # PostGIS's own tables out of schema.rb. Both extend the stock postgresql adapter.
      def add_gems
        add_gem 'fx', already: /fx/
        add_gem 'activerecord-postgis', already: /activerecord-postgis(-adapter)?/
      end

      def create_migrations
        install 'auth'
        install 'changes'
        install 'reload' if options[:reload]
      end

      def explain
        say <<~TEXT

          fx dumps the functions of the schemas on the search path. Add planisphere, and the
          schemas holding your tile and query functions, in config/database.yml:

            schema_search_path: "public,planisphere,tiles"

          The reload event trigger is not part of schema.rb: databases loaded from it (test)
          don't reload layers on DDL, which they don't need.
        TEXT
      end

      private

      def add_gem(name, already:)
        gemfile = File.join(destination_root, 'Gemfile')
        return if File.exist?(gemfile) && File.read(gemfile).match?(/^\s*gem ['"]#{already}['"]/)

        gem name
      end

      def install(name)
        @name = name
        migration_template 'migration.rb.tt', File.join(db_migrate_path, "install_planisphere_#{name}.rb")
      end

      def migration_version
        "[#{ActiveRecord::VERSION::MAJOR}.#{ActiveRecord::VERSION::MINOR}]"
      end
    end
  end
end
