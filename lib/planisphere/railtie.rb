# frozen_string_literal: true

module Planisphere
  # Rails defaults: the server config lives in config/planisphere.toml, and reload and change
  # notifications ride ActiveRecord's connection (Configuration's default).
  class Railtie < Rails::Railtie
    initializer 'planisphere.config_path' do |app|
      Planisphere.config.config_path = app.root.join('config/planisphere.toml').to_s unless ENV['PLANISPHERE_CONFIG']
    end

    rake_tasks do
      load File.expand_path('tasks/planisphere.rake', __dir__)
    end
  end
end
