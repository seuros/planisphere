# frozen_string_literal: true

namespace :planisphere do
  run = lambda do |*args|
    system(Planisphere.executable, '-c', Planisphere.config.config_path, *args, exception: true)
  end

  desc 'Validate config/planisphere.toml against the database and list the layers'
  task(:check) { run.call('check') }

  desc 'Tell running planisphere servers to rediscover their layers'
  task reload: :environment do
    Planisphere.reload!('rake planisphere:reload')
  end

  namespace :geocoder do
    desc 'Load OpenStreetMap addresses for the configured countries'
    task(:sync) { run.call('geocoder', 'sync') }
  end
end
