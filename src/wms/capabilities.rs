//! Capabilities documents. Element order follows `capabilities_1_3_0.xsd` and the 1.1.1 DTD.

use std::fmt::Write as _;

use super::Version;
use super::feature_info::InfoFormat;
use crate::layers::Layer;
use crate::markup::escape;
use crate::render::{Crs, HALF_WORLD, ImageFormat};
use crate::server::App;

/// OGC standardized rendering pixel (06-042 §7.2.4.6.9).
const PIXEL_METRES: f64 = 0.000_28;

pub fn document(app: &App, version: Version, base: &str) -> String {
    let title = escape(&app.wms.title);
    let href = escape(&format!("{base}/wms?"));
    let max = app.wms.max_size;
    let mut layers = String::new();
    let catalog = app.catalog.snapshot();
    for layer in catalog.earth_layers() {
        let legend = super::legend::legend_url(app, layer, base, version);
        layer_xml(&mut layers, layer, version, &legend);
    }
    let union = catalog
        .earth_layers()
        .map(|l| l.meta.bounds)
        .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]);
    let root_bounds = union.map(|b| bounds_xml(b, version)).unwrap_or_default();
    let map_formats: String = ImageFormat::ALL.iter().fold(String::new(), |mut out, f| {
        write!(out, "<Format>{}</Format>", escape(f.mime())).expect("writing to a String");
        out
    });
    let info_formats = InfoFormat::ALL.iter().fold(String::new(), |mut out, f| {
        write!(out, "<Format>{}</Format>", f.mime()).expect("writing to a String");
        out
    });
    let dcp = format!(
        r#"<DCPType><HTTP><Get><OnlineResource xmlns:xlink="http://www.w3.org/1999/xlink" xlink:type="simple" xlink:href="{href}"/></Get></HTTP></DCPType>"#
    );
    match version {
        Version::V130 => format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<WMS_Capabilities version="1.3.0" xmlns="http://www.opengis.net/wms" xmlns:xlink="http://www.w3.org/1999/xlink" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:schemaLocation="http://www.opengis.net/wms http://schemas.opengis.net/wms/1.3.0/capabilities_1_3_0.xsd">
<Service>
  <Name>WMS</Name>
  <Title>{title}</Title>
  <OnlineResource xlink:type="simple" xlink:href="{href}"/>
  <MaxWidth>{max}</MaxWidth>
  <MaxHeight>{max}</MaxHeight>
</Service>
<Capability>
  <Request>
    <GetCapabilities><Format>text/xml</Format>{dcp}</GetCapabilities>
    <GetMap>{map_formats}{dcp}</GetMap>
    <GetFeatureInfo>{info_formats}{dcp}</GetFeatureInfo>
  </Request>
  <Exception><Format>XML</Format></Exception>
  <Layer>
    <Title>{title}</Title>
    <CRS>EPSG:3857</CRS>
    <CRS>EPSG:4326</CRS>
    <CRS>CRS:84</CRS>
{root_bounds}{layers}  </Layer>
</Capability>
</WMS_Capabilities>
"#
        ),
        Version::V111 => format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE WMT_MS_Capabilities SYSTEM "http://schemas.opengis.net/wms/1.1.1/WMS_MS_Capabilities.dtd">
<WMT_MS_Capabilities version="1.1.1">
<Service>
  <Name>OGC:WMS</Name>
  <Title>{title}</Title>
  <OnlineResource xmlns:xlink="http://www.w3.org/1999/xlink" xlink:type="simple" xlink:href="{href}"/>
</Service>
<Capability>
  <Request>
    <GetCapabilities><Format>application/vnd.ogc.wms_xml</Format>{dcp}</GetCapabilities>
    <GetMap>{map_formats}{dcp}</GetMap>
    <GetFeatureInfo>{info_formats}{dcp}</GetFeatureInfo>
  </Request>
  <Exception><Format>application/vnd.ogc.se_xml</Format></Exception>
  <Layer>
    <Title>{title}</Title>
    <SRS>EPSG:3857</SRS>
    <SRS>EPSG:4326</SRS>
{root_bounds}{layers}  </Layer>
</Capability>
</WMT_MS_Capabilities>
"#
        ),
    }
}

fn layer_xml(out: &mut String, layer: &Layer, version: Version, legend: &str) {
    let name = escape(&layer.id);
    let title = escape(layer.meta.title(&layer.id));
    let abstract_ = layer
        .meta
        .description
        .as_deref()
        .map(|d| format!("<Abstract>{}</Abstract>", escape(d)))
        .unwrap_or_default();
    let bounds = bounds_xml(layer.meta.bounds, version);
    // Shown from `minzoom` up; overzoomed indefinitely past `maxzoom`.
    let scale = if version == Version::V130 && layer.meta.minzoom > 0 {
        {
            format!(
                "<MaxScaleDenominator>{}</MaxScaleDenominator>",
                max_scale_denominator(layer.meta.minzoom)
            )
        }
    } else {
        String::new()
    };
    writeln!(
        out,
        r#"    <Layer queryable="1"><Name>{name}</Name><Title>{title}</Title>{abstract_}
{bounds}      <Style><Name>default</Name><Title>default</Title>{legend}</Style>{scale}
    </Layer>"#
    )
    .expect("writing to a String cannot fail");
}

/// `[west, south, east, north]` (WGS84) as the version's geographic and per-CRS boxes.
fn bounds_xml([w, s, e, n]: [f64; 4], version: Version) -> String {
    let (mx0, my0) = Crs::LonLat.crs_to_mercator(w, s);
    let (mx1, my1) = Crs::LonLat.crs_to_mercator(e, n);
    let clamp = |v: f64| v.clamp(-HALF_WORLD, HALF_WORLD);
    let (mx0, my0, mx1, my1) = (clamp(mx0), clamp(my0), clamp(mx1), clamp(my1));
    match version {
        Version::V130 => format!(
            r#"      <EX_GeographicBoundingBox><westBoundLongitude>{w}</westBoundLongitude><eastBoundLongitude>{e}</eastBoundLongitude><southBoundLatitude>{s}</southBoundLatitude><northBoundLatitude>{n}</northBoundLatitude></EX_GeographicBoundingBox>
      <BoundingBox CRS="CRS:84" minx="{w}" miny="{s}" maxx="{e}" maxy="{n}"/>
      <BoundingBox CRS="EPSG:4326" minx="{s}" miny="{w}" maxx="{n}" maxy="{e}"/>
      <BoundingBox CRS="EPSG:3857" minx="{mx0}" miny="{my0}" maxx="{mx1}" maxy="{my1}"/>
"#
        ),
        Version::V111 => format!(
            r#"      <LatLonBoundingBox minx="{w}" miny="{s}" maxx="{e}" maxy="{n}"/>
      <BoundingBox SRS="EPSG:4326" minx="{w}" miny="{s}" maxx="{e}" maxy="{n}"/>
      <BoundingBox SRS="EPSG:3857" minx="{mx0}" miny="{my0}" maxx="{mx1}" maxy="{my1}"/>
"#
        ),
    }
}

/// Scale denominator at `MapLibre` zoom `z` with the 0.28 mm pixel; exclusive upper bound.
fn max_scale_denominator(z: u8) -> f64 {
    let resolution = 2.0 * HALF_WORLD / (512.0 * f64::from(1u32 << z));
    resolution / PIXEL_METRES
}

#[cfg(test)]
mod tests;
