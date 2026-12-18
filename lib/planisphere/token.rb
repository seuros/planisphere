# frozen_string_literal: true

require 'json'
require 'openssl'

module Planisphere
  # Signs the short-lived JWTs planisphere verifies. Asymmetric keys only: the server
  # refuses HS* tokens, so holding its verification key never lets anyone mint one.
  #
  #   signer = Planisphere::Token.new(key: File.read('config/planisphere.pem'), issuer: 'shop')
  #   signer.mint(subject: user.id, tenant: account.slug)
  class Token
    # Digest and signature size (bytes per ECDSA coordinate) for each algorithm.
    ALGORITHMS = {
      'EdDSA' => [nil, nil],
      'ES256' => ['SHA256', 32], 'ES384' => ['SHA384', 48],
      'RS256' => ['SHA256', nil], 'RS384' => ['SHA384', nil], 'RS512' => ['SHA512', nil],
      'PS256' => ['SHA256', nil], 'PS384' => ['SHA384', nil], 'PS512' => ['SHA512', nil]
    }.freeze

    CURVES = { 'prime256v1' => 'ES256', 'secp384r1' => 'ES384' }.freeze

    attr_reader :algorithm, :issuer, :audience

    # `algorithm` defaults to the one the key implies: EdDSA for Ed25519, ES256/ES384 for
    # P-256/P-384, RS256 for RSA (pass `algorithm: 'PS256'` for RSA-PSS).
    def initialize(key:, issuer:, audience: 'planisphere', algorithm: nil, key_id: nil, ttl: 600)
      @key = key.is_a?(OpenSSL::PKey::PKey) ? key : OpenSSL::PKey.read(key)
      raise ArgumentError, 'a private key is needed to sign tokens' unless private_key?
      raise ArgumentError, 'issuer is required' if issuer.to_s.empty?

      @algorithm = (algorithm || implied_algorithm).to_s
      check_algorithm
      @issuer = issuer.to_s
      @audience = audience.to_s
      @key_id = key_id
      @ttl = ttl.to_i
    end

    # A signed token with `iss`, `aud`, `iat` and `exp` set; `subject` and `tenant` become
    # `sub` and `tenant`, and any other keyword becomes a claim of the same name.
    def mint(subject: nil, tenant: nil, ttl: @ttl, now: Time.now, **claims)
      issued = now.to_i
      payload = claims.transform_keys(&:to_s)
      payload['sub'] = subject.to_s unless subject.nil?
      payload['tenant'] = tenant.to_s unless tenant.nil?
      payload.merge!('iss' => issuer, 'aud' => audience, 'iat' => issued, 'exp' => issued + ttl.to_i)

      header = { 'alg' => algorithm, 'typ' => 'JWT' }
      header['kid'] = @key_id if @key_id
      input = "#{encode(JSON.generate(header))}.#{encode(JSON.generate(payload))}"
      "#{input}.#{encode(sign(input))}"
    end

    private

    def sign(input)
      digest, size = ALGORITHMS.fetch(algorithm)
      case algorithm
      when 'EdDSA' then @key.sign(nil, input)
      when /\AES/ then raw_ecdsa(@key.sign(digest, input), size)
      when /\APS/ then @key.sign_pss(digest, input, salt_length: :digest, mgf1_hash: digest)
      else @key.sign(digest, input)
      end
    end

    # JWS wants ECDSA signatures as fixed-width r || s, not OpenSSL's DER sequence.
    def raw_ecdsa(der, size)
      OpenSSL::ASN1.decode(der).value.map { |n| n.value.to_s(2).rjust(size, "\0") }.join
    end

    def implied_algorithm
      case @key.oid
      when 'ED25519' then 'EdDSA'
      when 'id-ecPublicKey'
        CURVES.fetch(@key.group.curve_name) { raise ArgumentError, "unsupported curve #{@key.group.curve_name}" }
      when 'rsaEncryption' then 'RS256'
      else raise ArgumentError, "unsupported key type #{@key.oid}"
      end
    end

    def check_algorithm
      raise ArgumentError, "unsupported algorithm #{algorithm.inspect}" unless ALGORITHMS.key?(algorithm)
      return if algorithm == implied_algorithm
      return if algorithm.match?(/\A[RP]S/) && @key.oid == 'rsaEncryption'

      raise ArgumentError, "a #{@key.oid} key cannot sign #{algorithm}"
    end

    def private_key?
      @key.private_to_der
      true
    rescue OpenSSL::PKey::PKeyError
      false
    end

    def encode(bytes)
      [bytes].pack('m0').tr('+/', '-_').delete('=')
    end
  end
end
