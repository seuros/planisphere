# frozen_string_literal: true

require 'bundler/gem_tasks'
require 'fileutils'
require 'rake/testtask'
require 'rubygems/package'
require_relative 'lib/planisphere/platforms'

Rake::TestTask.new(:test) do |t|
  t.libs << 'test'
  t.test_files = FileList['test/**/*_test.rb'].exclude('test/dummy/**/*')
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

# Every version/platform rubygems.org has for this gem, with its sha256.
def published_versions
  require 'json'
  require 'net/http'

  response = Net::HTTP.get_response(URI(RUBYGEMS_VERSIONS_URL))
  return [] if response.is_a?(Net::HTTPNotFound)

  abort "rubygems.org returned #{response.code} for #{RUBYGEMS_VERSIONS_URL}" unless response.is_a?(Net::HTTPSuccess)

  JSON.parse(response.body)
end

# Downloads the release's gems and SHA256SUMS into pkg/ and checks every gem
# against it. Returns { file name => [platform, sha256] }.
def fetch_release(version)
  require 'digest'

  tag = "#{GEMSPEC.name}-v#{version}"
  FileUtils.mkdir_p('pkg')
  FileUtils.rm_f(File.join('pkg', 'SHA256SUMS'))
  sh 'gh', 'release', 'download', tag, '--repo', GITHUB_REPO, '--pattern', '*.gem', '--pattern', 'SHA256SUMS',
     '--dir', 'pkg', '--clobber'

  sums = File.readlines(File.join('pkg', 'SHA256SUMS'), chomp: true).to_h { |line| line.split(/\s+\*?/, 2).reverse }
  release_gems(version).to_h do |name, platform|
    path = File.join('pkg', name)
    abort "Release #{tag} is missing #{name}" unless File.exist?(path)
    expected = sums.fetch(name) { abort "SHA256SUMS of #{tag} does not list #{name}" }
    actual = Digest::SHA256.file(path).hexdigest
    abort "#{name}: sha256 #{actual} does not match SHA256SUMS" unless actual == expected

    [name, [platform, actual]]
  end
end

namespace :gems do
  desc 'Download and checksum-verify the GitHub Release gems for VERSION (default: current) into pkg/'
  task :fetch, [:version] do |_t, args|
    fetch_release(args[:version] || GEMSPEC.version.to_s).each_key do |name|
      puts "pkg/#{name} verified"
    end
  end

  task :pull_all, [:version] => :fetch

  desc 'Fetch the verified release gems for VERSION (default: current) and push every platform to rubygems.org (resumable)'
  task :push_all, [:version] do |_t, args|
    version = args[:version] || GEMSPEC.version.to_s
    gems = fetch_release(version)
    published = published_versions.select { |v| v['number'] == version }.to_h { |v| [v['platform'], v['sha']] }

    pending = gems.reject do |name, (platform, sha)|
      next false unless published.key?(platform)
      abort "rubygems.org already has different bytes for #{name}" unless published[platform] == sha

      puts "skip #{name}: already on rubygems.org"
      true
    end
    pending.each_key { |name| sh 'gem', 'push', File.join('pkg', name) }
    puts "#{GEMSPEC.name} #{version}: every platform published"
  end
end
