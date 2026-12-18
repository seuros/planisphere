# frozen_string_literal: true

require 'test_helper'
require 'jwt'

class TokenTest < Minitest::Test
  NOW = Time.at(1_800_000_000)

  def test_ed25519_keys_sign_eddsa
    key = OpenSSL::PKey.generate_key('ED25519')
    token = Planisphere::Token.new(key: key.private_to_pem, issuer: 'shop').mint(subject: 7, tenant: 'acme', now: NOW)
    header, payload, signature = token.split('.')

    assert_equal({ 'alg' => 'EdDSA', 'typ' => 'JWT' }, decode(header))
    assert key.verify(nil, base64url(signature), "#{header}.#{payload}")
    assert_equal({ 'sub' => '7', 'tenant' => 'acme', 'iss' => 'shop', 'aud' => 'planisphere',
                   'iat' => NOW.to_i, 'exp' => NOW.to_i + 600 }, decode(payload))
  end

  def test_ecdsa_and_rsa_tokens_verify_with_an_independent_implementation
    {
      'ES256' => OpenSSL::PKey::EC.generate('prime256v1'),
      'ES384' => OpenSSL::PKey::EC.generate('secp384r1'),
      'RS256' => OpenSSL::PKey::RSA.new(2048),
      'PS256' => OpenSSL::PKey::RSA.new(2048)
    }.each do |algorithm, key|
      signer = Planisphere::Token.new(key:, issuer: 'shop', algorithm: (algorithm if algorithm == 'PS256'))
      assert_equal algorithm, signer.algorithm
      payload, header = JWT.decode(signer.mint(roles: %w[viewer]), key, true,
                                   algorithm:, iss: 'shop', verify_iss: true, aud: 'planisphere', verify_aud: true)
      assert_equal algorithm, header['alg']
      assert_equal %w[viewer], payload['roles']
    end
  end

  def test_claims_cannot_override_issuer_audience_or_expiry
    signer = Planisphere::Token.new(key: OpenSSL::PKey.generate_key('ED25519'), issuer: 'shop', audience: 'maps', ttl: 60)
    payload = decode(signer.mint(iss: 'evil', aud: 'other', exp: 9_999_999_999, now: NOW).split('.')[1])
    assert_equal %w[shop maps], payload.values_at('iss', 'aud')
    assert_equal NOW.to_i + 60, payload['exp']
  end

  def test_kid_and_ttl
    signer = Planisphere::Token.new(key: OpenSSL::PKey.generate_key('ED25519'), issuer: 'shop', key_id: '2026-12')
    header, payload = signer.mint(ttl: 30, now: NOW).split('.').first(2).map { decode(_1) }
    assert_equal '2026-12', header['kid']
    assert_equal NOW.to_i + 30, payload['exp']
  end

  def test_refuses_what_the_server_would_reject
    ed = OpenSSL::PKey.generate_key('ED25519')
    assert_raises(ArgumentError) { Planisphere::Token.new(key: ed.public_to_pem, issuer: 'shop') }
    assert_raises(ArgumentError) { Planisphere::Token.new(key: ed, issuer: 'shop', algorithm: 'HS256') }
    assert_raises(ArgumentError) { Planisphere::Token.new(key: ed, issuer: 'shop', algorithm: 'ES256') }
    assert_raises(ArgumentError) { Planisphere::Token.new(key: ed, issuer: '') }
    assert_raises(ArgumentError) { Planisphere::Token.new(key: OpenSSL::PKey::EC.generate('secp521r1'), issuer: 'shop') }
  end

  def test_module_helper_uses_the_configuration
    config = Planisphere.config
    config.signing_key = OpenSSL::PKey.generate_key('ED25519')
    config.issuer = 'shop'
    assert_equal 'shop', decode(Planisphere.token(tenant: 'acme').split('.')[1])['iss']
  ensure
    config.signing_key = nil
    config.issuer = nil
  end

  def test_module_helper_explains_missing_settings
    error = assert_raises(Planisphere::Error) { Planisphere.token }
    assert_includes error.message, 'signing_key'
  end

  private

  def decode(segment) = JSON.parse(base64url(segment))
  def base64url(segment) = "#{segment.tr('-_', '+/')}#{'=' * (-segment.size % 4)}".unpack1('m0')
end
