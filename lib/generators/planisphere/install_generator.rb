# frozen_string_literal: true

require 'rails/generators'
require 'rails/generators/active_record'

module Planisphere
  module Generators
    # rails g planisphere:install
    #
    # config/planisphere.toml, plus migrations for the SQL planisphere builds on: the auth
    # helpers for row-level security, the change trigger behind live maps, and the event
    # trigger that reloads layers on DDL.
    class InstallGenerator < Rails::Generators::Base
      include ActiveRecord::Generators::Migration

      SQL = File.expand_path('../../../sql', __dir__)

      source_root File.expand_path('templates', __dir__)

      class_option :reload, type: :boolean, default: true,
                            desc: 'Reload layers on DDL with an event trigger (its migration needs a superuser)'

      def create_config
        template 'planisphere.toml.tt', 'config/planisphere.toml'
      end

      def create_migrations
        migration_template 'migration.rb.tt', File.join(db_migrate_path, 'install_planisphere_auth.rb'),
                           script: 'planisphere-auth.sql', down: <<~SQL
                             DROP FUNCTION IF EXISTS planisphere.tenant(), planisphere.claim(text), planisphere.claims();
                           SQL
        migration_template 'migration.rb.tt', File.join(db_migrate_path, 'install_planisphere_changes.rb'),
                           script: 'planisphere-changes.sql', down: <<~SQL
                             DROP FUNCTION IF EXISTS planisphere.notify_layer_change(), planisphere.notify_change(text, text, geometry);
                           SQL
        return unless options[:reload]

        migration_template 'migration.rb.tt', File.join(db_migrate_path, 'install_planisphere_reload.rb'),
                           script: 'planisphere-reload.sql', down: <<~SQL
                             DROP EVENT TRIGGER IF EXISTS planisphere_reload;
                             DROP FUNCTION IF EXISTS planisphere.notify_reload();
                           SQL
      end

      def explain
        say <<~TEXT

          schema.rb cannot hold SQL functions or triggers: set
            config.active_record.schema_format = :sql
          so the test database gets them too.
        TEXT
      end

      private

      def migration_template(source, destination, script:, down:)
        @script = script
        @sql = File.read(File.join(SQL, script))
        @down = down
        super(source, destination)
      end

      def indent_sql(sql)
        sql.strip.gsub(/^(?=.)/, '      ')
      end

      def migration_version
        "[#{ActiveRecord::VERSION::MAJOR}.#{ActiveRecord::VERSION::MINOR}]"
      end
    end
  end
end
