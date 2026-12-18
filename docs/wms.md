# WMS

`GetMap` renders from the same tile functions: it fetches the tiles a MapLibre client would
load for the requested view, then draws them with [tiny-skia](https://github.com/linebender/tiny-skia).
Supported CRSs are `EPSG:3857`, `EPSG:4326` and `CRS:84`. For `EPSG:4326` the BBOX is lat,lon
in 1.3.0 and lon,lat in 1.1.1, as the specs require. `FORMAT` is `image/png`,
`image/png; mode=8bit` (palette PNG, also `image/png8`; usually a third of the size) or
`image/jpeg` (opaque: `TRANSPARENT` is ignored).

`GetFeatureInfo` fetches the one tile under the clicked pixel for each `QUERY_LAYERS`
entry, at the zoom `GetMap` used, so it's normally a cache hit. It reports the features
drawn there, topmost first:

- polygons that contain the pixel;
- lines and circles within their styled width plus 3 px.

Style filters apply, so hidden features are never reported. `INFO_FORMAT` is
`text/plain`, `text/html`, `text/xml`, `application/json` or `application/geo+json`;
the JSON forms include lon/lat geometry at tile resolution. `FEATURE_COUNT` is capped
at 50.

Styling uses a [MapLibre style](https://maplibre.org/maplibre-style-spec/) (`[wms] style`).
Each source name is a planisphere layer id, and `source-layer` is the MVT layer inside it.
Without a style file every layer gets an automatic one. The supported subset:

- **Layer types:** `background`, `fill`, `line`, `circle`, `symbol` (text and icons)
- **Expressions:** `get`, `has`, `geometry-type`, `zoom`, comparisons, `all`, `any`, `!`, `case`,
  `match`, `coalesce`, `to-number`, `to-string`, `concat`, `upcase`, `downcase`, `step`,
  `interpolate` (`linear`, `exponential`)

**Labels** come from `symbol` layers:

- **Text:** `text-field`, as an expression or a `"{name}"` template.
- **Layout:** `text-size`, `text-anchor`, `text-offset`, `text-transform`,
  `text-max-width` (wraps at spaces), `text-allow-overlap`, `symbol-placement`,
  `symbol-spacing` and `text-max-angle`.
- **Paint:** `text-color`, `text-opacity`, `text-halo-color` and `text-halo-width`.

Placement:

- Labels are placed after all geometry, topmost layer first, and a label that would
  collide with one already placed is dropped.
- A label cut by the image edge is dropped too, so tiled WMS clients never show half
  a label.
- With `symbol-placement: point` (the default), points are labelled at the point, lines
  at their midpoint, polygons at the centroid of their largest part.
- With `symbol-placement: line`, labels follow lines and polygon outlines glyph by glyph,
  repeating every `symbol-spacing` px (default 250). They always read left to right, and
  vertical lines read bottom to top. A label is dropped where the line bends more than
  `text-max-angle` (default 45°) between two glyphs, or where it's longer than the line.
  `line-center` places one label at the middle of each line.

`text-font` is ignored. The bundled font is Noto Sans (Latin, Greek, Cyrillic; SIL OFL);
point `[wms] font` at another TrueType/OpenType file for other scripts. There is no text
shaping, so scripts that need it (Arabic, Indic) render unjoined.

**Icons** come from the style's `sprite`: a local path without extension, resolved
relative to the style file, naming `<path>.json` and `<path>.png` (MapLibre's sprite
format). Remote sprite URLs aren't fetched.

- **Properties:** `icon-image` (an expression, so `match` or `step` can pick an icon
  per feature), `icon-size`, `icon-anchor`, `icon-offset`, `icon-opacity` and
  `icon-allow-overlap`. SDF icons are tinted with `icon-color`.
- **With text:** a symbol can have an icon, text, or both. With both, they're placed
  together, so both fit or neither is drawn.
- **Limits:** icons need `symbol-placement: point`.
- **Legends:** legends show icons, one row per class when `icon-image` depends on a
  property.

**Glyphs for MapLibre clients:** planisphere serves the label font as MapLibre glyph
ranges, so client-side styles can draw text without a font CDN:

```json
"glyphs": "https://maps.example.com/fonts/{fontstack}/{range}.pbf"
```

Every fontstack name gets the same font: `[wms] font`, else the bundled Noto Sans.
The glyphs are signed distance fields made the way MapLibre's TinySDF makes them.
Each range is rendered once and cached for the life of the process.

Unsupported style syntax is rejected at startup, naming the layer. See
[`dev/style.json`](../dev/style.json) for an example.

`GetLegendGraphic` draws one row per style layer of `LAYER`, with a swatch in its own
paint. A colour driven by a property (`interpolate`, `step` or `match` over `get`) becomes
one row per stop or category, such as `< 5,000,000` or `motorway, trunk`. `SCALE` picks
the zoom; otherwise the legend is drawn at zoom 10. `WIDTH`/`HEIGHT` size the swatches,
and `TRANSPARENT` and `BGCOLOR` work as in `GetMap`. Each layer's style advertises its
legend through `LegendURL`, which QGIS and web clients pick up.

