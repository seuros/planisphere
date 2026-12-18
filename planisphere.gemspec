# frozen_string_literal: true

require_relative 'lib/planisphere/version'

Gem::Specification.new do |spec|
  spec.name = 'planisphere'
  spec.version = Planisphere::VERSION
  spec.authors = ['Abdelkader Boudih']
  spec.email = ['terminale@gmail.com']
  spec.homepage = 'https://github.com/seuros/planisphere'
  spec.summary = 'Headless PostGIS map server: vector tiles, OGC API Tiles and WMS'
  spec.description = 'Ships the precompiled planisphere server for use from Ruby and Rails apps.'
  spec.license = 'MIT'

  spec.metadata['homepage_uri'] = spec.homepage
  spec.metadata['source_code_uri'] = spec.homepage
  spec.metadata['changelog_uri'] = "#{spec.homepage}/blob/master/CHANGELOG.md"
  spec.metadata['rubygems_mfa_required'] = 'true'

  # The generic `ruby` gem is the stub; platform gems (rake native:gem) add libexec/planisphere.
  # sql/ feeds the install generator's migrations.
  spec.files = Dir['lib/**/*.{rb,rake,tt}', 'sql/*.sql'] + %w[exe/planisphere LICENSE README.md]
  spec.bindir = 'exe'
  spec.executables = ['planisphere']
  spec.require_paths = ['lib']

  spec.required_ruby_version = '>= 4.0.0'

  spec.add_dependency 'zeitwerk', '~> 2.7'
end
