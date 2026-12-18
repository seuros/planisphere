# frozen_string_literal: true

module Planisphere
  # The area a change covers, as SQL for planisphere.notify_change: nothing, a WGS84
  # `[west, south, east, north]`, or any geometry answering `as_text` and `srid`
  # (RGeo's do; no RGeo dependency here).
  module Bbox
    module_function

    # [sql, values], with placeholders numbered from `first`.
    def sql(bbox, first:)
      case bbox
      when nil then ['NULL', []]
      when Array then envelope(bbox, first)
      else
        raise ArgumentError, "bbox must be [w, s, e, n] or a geometry, not #{bbox.class}" unless bbox.respond_to?(:as_text)

        ["ST_GeomFromEWKT($#{first})", ["SRID=#{srid(bbox)};#{bbox.as_text}"]]
      end
    end

    def envelope(corners, first)
      unless corners.size == 4 && corners.all? { |c| c.is_a?(Numeric) && c.to_f.finite? }
        raise ArgumentError, "bbox must be four numbers [w, s, e, n], got #{corners.inspect}"
      end

      placeholders = (first...first + 4).map { |n| "$#{n}::float8" }.join(', ')
      ["ST_MakeEnvelope(#{placeholders}, 4326)", corners.map(&:to_f)]
    end

    def srid(geometry)
      srid = geometry.respond_to?(:srid) ? geometry.srid.to_i : 0
      raise ArgumentError, 'bbox geometry has no SRID; planisphere cannot place it on the map' unless srid.positive?

      srid
    end
  end
end
