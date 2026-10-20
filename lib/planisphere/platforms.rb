# frozen_string_literal: true

module Planisphere
  # Platform gems published for each release: RubyGems platform => Rust target.
  # FreeBSD's Ruby reports its CPU as amd64, and RubyGems does not treat that as x86_64.
  PLATFORMS = {
    'arm64-darwin' => 'aarch64-apple-darwin',
    'x86_64-darwin' => 'x86_64-apple-darwin',
    'x86_64-linux' => 'x86_64-unknown-linux-gnu',
    'x86_64-linux-musl' => 'x86_64-unknown-linux-musl',
    'aarch64-linux' => 'aarch64-unknown-linux-gnu',
    'amd64-freebsd' => 'x86_64-unknown-freebsd'
  }.freeze
end
