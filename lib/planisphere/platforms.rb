# frozen_string_literal: true

module Planisphere
  # Platform gems published for each release: RubyGems platform => Rust target.
  # Trimmed to the fleet's hosts while the gem is proven out; the full list
  # (x86_64 darwin/linux, musl, amd64-freebsd) returns afterwards.
  PLATFORMS = {
    'arm64-darwin' => 'aarch64-apple-darwin',
    'aarch64-linux' => 'aarch64-unknown-linux-gnu'
  }.freeze
end
