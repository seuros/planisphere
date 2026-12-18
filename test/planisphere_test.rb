# frozen_string_literal: true

require 'test_helper'
require 'open3'
require 'rbconfig'
require 'tmpdir'

class PlanisphereTest < Minitest::Test
  ROOT = File.expand_path('..', __dir__)

  def teardown
    ENV.delete('PLANISPHERE_EXECUTABLE')
  end

  def test_version_matches_the_crate
    cargo = File.read(File.join(ROOT, 'Cargo.toml'))[/^version = "([^"]+)"/, 1]
    assert_equal cargo, Planisphere::VERSION
  end

  def test_every_platform_has_a_rust_target
    assert_includes Planisphere::PLATFORMS.keys, 'aarch64-linux'
    Planisphere::PLATFORMS.each do |platform, target|
      assert_equal platform, Gem::Platform.new(platform).to_s, 'canonical RubyGems spelling'
      assert_match(/\A[a-z0-9_]+-[a-z]+-[a-z0-9-]+\z/, target)
    end
  end

  def test_freebsd_gem_installs_on_freebsd_ruby
    # RUBY_PLATFORM on FreeBSD is amd64-freebsdNN; an x86_64 gem would never match.
    assert Gem::Platform.new('amd64-freebsd') === Gem::Platform.new('amd64-freebsd-14')
    refute Gem::Platform.new('x86_64-freebsd') === Gem::Platform.new('amd64-freebsd-14')
  end

  def test_executable_prefers_the_override
    ENV['PLANISPHERE_EXECUTABLE'] = '/opt/planisphere/bin/planisphere'
    assert_equal '/opt/planisphere/bin/planisphere', Planisphere.executable(bundled: '/nope')
  end

  def test_executable_finds_the_bundled_binary
    Dir.mktmpdir do |dir|
      binary = File.join(dir, 'planisphere')
      File.write(binary, "#!/bin/sh\n")
      File.chmod(0o755, binary)
      assert_equal binary, Planisphere.executable(bundled: binary)
    end
  end

  def test_stub_gem_explains_what_is_missing
    error = assert_raises(Planisphere::UnsupportedPlatform) { Planisphere.executable(bundled: '/nope') }
    assert_includes error.message, 'aarch64-linux'
    assert_includes error.message, 'PLANISPHERE_EXECUTABLE'
  end

  def test_exe_passes_arguments_and_exit_status_through
    Dir.mktmpdir do |dir|
      fake = File.join(dir, 'planisphere')
      File.write(fake, "#!/bin/sh\necho \"args: $*\"\nexit 3\n")
      File.chmod(0o755, fake)
      out, status = Open3.capture2e({ 'PLANISPHERE_EXECUTABLE' => fake },
                                    RbConfig.ruby, '-Ilib', 'exe/planisphere', 'serve', '--config', 'x.toml',
                                    chdir: ROOT)
      assert_equal "args: serve --config x.toml\n", out
      assert_equal 3, status.exitstatus
    end
  end

  def test_exe_reports_a_missing_binary
    skip 'a platform binary is staged in libexec/' if File.exist?(Planisphere::BUNDLED)
    out, status = Open3.capture2e(RbConfig.ruby, '-Ilib', 'exe/planisphere', chdir: ROOT)
    assert_equal 1, status.exitstatus
    assert_includes out, 'no precompiled binary'
  end

  def test_stub_gem_ships_ruby_and_the_install_sql
    spec = Gem::Specification.load(File.join(ROOT, 'planisphere.gemspec'))
    assert_includes spec.files, 'exe/planisphere'
    assert_includes spec.files, 'sql/planisphere-auth.sql'
    assert_includes spec.files, 'lib/planisphere/tasks/planisphere.rake'
    assert_empty spec.files.grep(%r{\A(src|test|dev|libexec)/|Cargo})
  end
  def test_sql_is_the_shipped_script
    assert_equal File.read(File.join(ROOT, %q(sql/planisphere-auth.sql))), Planisphere.sql(:auth)
    assert_raises(ArgumentError) { Planisphere.sql(:nope) }
  end
end
