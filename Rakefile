# frozen_string_literal: true

require 'bundler/gem_tasks'
require 'fileutils'
require 'rake/testtask'
require 'rubygems/package'
require_relative 'lib/planisphere/platforms'

Rake::TestTask.new(:test) do |t|
  t.libs << 'test'
  t.test_files = FileList['test/**/*_test.rb']
  t.verbose = false
end

desc 'Run Rust tests'
task :rust_test do
  sh 'cargo test --locked'
end

task default: :test

GEMSPEC = Gem::Specification.load('planisphere.gemspec')
LIBEXEC = 'libexec/planisphere'

# The Rust target this machine builds by default, as a gem platform.
def host_platform
  host = `rustc -vV`[/^host: (\S+)/, 1]
  Planisphere::PLATFORMS.key(host) || abort("no gem platform for Rust host #{host.inspect}")
end

def rust_target(platform)
  Planisphere::PLATFORMS.fetch(platform) do
    abort "unknown platform #{platform.inspect}; one of #{Planisphere::PLATFORMS.keys.join(', ')}"
  end
end

namespace :native do
  desc 'Compile the server for PLATFORM (default: host) and package its platform gem'
  task :build, [:platform] do |_t, args|
    platform = args[:platform] || host_platform
    sh 'cargo', 'build', '--release', '--locked', '--target', rust_target(platform)
    Rake::Task['native:gem'].invoke(platform)
  end

  desc 'Package the platform gem for PLATFORM from BINARY (default: target/<rust target>/release)'
  task :gem, [:platform] do |_t, args|
    platform = args[:platform] || host_platform
    binary = ENV.fetch('BINARY') { "target/#{rust_target(platform)}/release/planisphere" }
    abort "#{binary} not found; build it first (rake native:build[#{platform}])" unless File.file?(binary)

    spec = GEMSPEC.dup
    spec.platform = Gem::Platform.new(platform)
    spec.files += [LIBEXEC]
    FileUtils.mkdir_p(['libexec', 'pkg'])
    FileUtils.install(binary, LIBEXEC, mode: 0o755)
    begin
      gem = Gem::Package.build(spec)
      FileUtils.mv(gem, 'pkg/')
      puts "pkg/#{gem}"
    ensure
      FileUtils.rm_rf('libexec')
    end
  end
end

GITHUB_REPO = 'seuros/planisphere'
RUBYGEMS_VERSIONS_URL = "https://rubygems.org/api/v1/versions/#{GEMSPEC.name}.json".freeze

# Every gem the release workflow attaches to a GitHub Release for a version,
# keyed by file name with the rubygems.org platform string as value.
def release_gems(version)
  { "#{GEMSPEC.name}-#{version}.gem" => 'ruby' }.merge(
    Planisphere::PLATFORMS.keys.to_h { |platform| ["#{GEMSPEC.name}-#{version}-#{platform}.gem", platform] }
  )
end

# Platforms already published on rubygems.org for a version.
def published_platforms(version)
  require 'json'
  require 'net/http'

  response = Net::HTTP.get_response(URI(RUBYGEMS_VERSIONS_URL))
  return [] if response.is_a?(Net::HTTPNotFound)

  abort "rubygems.org returned #{response.code} for #{RUBYGEMS_VERSIONS_URL}" unless response.is_a?(Net::HTTPSuccess)

  JSON.parse(response.body).select { |v| v['number'] == version }.map { |v| v['platform'] }
end

namespace :gems do
  desc 'Download every gem attached to the GitHub Release for VERSION (default: current) into pkg/ via gh'
  task :pull_all, [:version] do |_t, args|
    version = args[:version] || GEMSPEC.version.to_s
    tag = "#{GEMSPEC.name}-v#{version}"

    sh 'gh', 'release', 'download', tag, '--repo', GITHUB_REPO, '--pattern', '*.gem', '--dir', 'pkg', '--clobber'

    missing = release_gems(version).keys.reject { |name| File.exist?(File.join('pkg', name)) }
    abort "Release #{tag} is missing gems: #{missing.join(', ')}" unless missing.empty?

    release_gems(version).each_key { |name| puts "pkg/#{name} (#{File.size(File.join('pkg', name))} bytes)" }
  end

  desc 'Push gems in pkg/ for VERSION (default: current) to rubygems.org, skipping platforms already published'
  task :push_all, [:version] do |_t, args|
    version = args[:version] || GEMSPEC.version.to_s
    published = published_platforms(version)
    pending = release_gems(version).reject { |_name, platform| published.include?(platform) }

    if pending.empty?
      puts "#{GEMSPEC.name} #{version}: all #{release_gems(version).size} platforms already on rubygems.org"
      next
    end

    missing = pending.keys.reject { |name| File.exist?(File.join('pkg', name)) }
    abort "Missing in pkg/ (run rake gems:pull_all[#{version}] first): #{missing.join(', ')}" unless missing.empty?

    (release_gems(version).keys - pending.keys).each { |name| puts "skip #{name}: already on rubygems.org" }
    pending.each_key { |name| sh 'gem', 'push', File.join('pkg', name) }
  end
end
