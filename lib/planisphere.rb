# frozen_string_literal: true

require_relative 'planisphere/version'
require_relative 'planisphere/platforms'

# Ruby packaging of the planisphere map server. Platform gems carry the compiled
# server in libexec/; this module only finds it.
module Planisphere
  class UnsupportedPlatform < StandardError; end

  BUNDLED = File.expand_path('../libexec/planisphere', __dir__)

  # Path of the server binary: $PLANISPHERE_EXECUTABLE if set, else the one bundled
  # in this platform gem.
  def self.executable(bundled: BUNDLED)
    override = ENV.fetch('PLANISPHERE_EXECUTABLE', nil)
    return override if override && !override.empty?
    return bundled if File.executable?(bundled)

    raise UnsupportedPlatform, <<~MESSAGE.chomp
      planisphere #{VERSION} has no precompiled binary for #{Gem::Platform.local}.
      Supported: #{PLATFORMS.keys.join(', ')}.
      Otherwise install the server with `cargo install planisphere` and set PLANISPHERE_EXECUTABLE.
    MESSAGE
  end
end
