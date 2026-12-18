# frozen_string_literal: true

# A table behind a tile layer, with a PostGIS column through activerecord-postgis.
class Depot < ApplicationRecord
  after_commit { Planisphere.changed(:depots, tenant:, bbox: area.envelope) }
end
