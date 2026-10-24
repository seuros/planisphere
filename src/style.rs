//! `MapLibre` style (v8) subset for server-side `GetMap`.
//!
//! Sources are planisphere layer ids (the key in `sources`); `source-layer` is the MVT layer
//! name inside that function's tiles. Layer types: `background`, `fill`, `line`, `circle`.
//! Anything else is rejected at load time with the layer id, so a style never half-renders.

pub mod color;
pub mod expr;
pub mod sprite;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Map, Value as Json, json};

pub use color::Color;
pub use expr::{Context, Expr, Value};
pub use sprite::{Sprite, SpriteError};

use crate::layers::Layer;

#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    pub background: Option<Expr>,
    pub layers: Vec<StyleLayer>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StyleLayer {
    pub id: String,
    pub source: String,
    pub source_layer: String,
    pub minzoom: f64,
    pub maxzoom: f64,
    pub filter: Option<Expr>,
    pub paint: Paint,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Paint {
    Fill {
        color: Expr,
        opacity: Expr,
        outline: Option<Expr>,
    },
    Line {
        color: Expr,
        width: Expr,
        opacity: Expr,
    },
    Circle {
        color: Expr,
        radius: Expr,
        opacity: Expr,
        stroke_color: Expr,
        stroke_width: Expr,
    },
    /// Text labels; boxed because it is several times larger than the other variants.
    Symbol(Box<Symbol>),
}

/// A `symbol` layer: text, an icon, or both. `text-font` is ignored (one font, `[wms] font`).
#[derive(Debug, Clone, PartialEq)]
pub struct Symbol {
    /// `None` for an icon without text.
    pub field: Option<Expr>,
    pub icon: Option<IconLayout>,
    /// Pixels.
    pub size: Expr,
    pub color: Expr,
    pub opacity: Expr,
    pub halo_color: Expr,
    /// Pixels the halo extends beyond the glyph outline.
    pub halo_width: Expr,
    /// Ems, `[right, down]`.
    pub offset: [f64; 2],
    pub anchor: Anchor,
    pub transform: TextTransform,
    /// Ems; longer labels wrap at spaces.
    pub max_width: f64,
    pub allow_overlap: bool,
    pub placement: Placement,
    /// Pixels between repeated labels along a line.
    pub spacing: f64,
    /// Largest bend, in degrees, between neighbouring glyphs of a line label.
    pub max_angle: f64,
}

/// A symbol's `icon-*` properties and the sprite its `icon-image` names come from.
#[derive(Debug, Clone, PartialEq)]
pub struct IconLayout {
    pub image: Expr,
    /// Scale factor on the sprite's own size.
    pub size: Expr,
    pub anchor: Anchor,
    /// Pixels at `icon-size` 1, `[right, down]`.
    pub offset: [f64; 2],
    pub opacity: Expr,
    /// Fill of SDF icons; plain icons draw as they are.
    pub color: Expr,
    pub allow_overlap: bool,
    pub sprite: Arc<Sprite>,
}

/// `symbol-placement`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Points at the point, lines at their midpoint, polygons at their centroid.
    Point,
    /// Along lines (and polygon outlines), repeated every `symbol-spacing` px.
    Line,
    /// Along lines, once, centred.
    LineCenter,
}

/// Which part of the label sits on the anchor point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    Center,
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Anchor {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "center" => Self::Center,
            "left" => Self::Left,
            "right" => Self::Right,
            "top" => Self::Top,
            "bottom" => Self::Bottom,
            "top-left" => Self::TopLeft,
            "top-right" => Self::TopRight,
            "bottom-left" => Self::BottomLeft,
            "bottom-right" => Self::BottomRight,
            _ => return None,
        })
    }

    /// Fraction of the label box `(width, height)` left of and above the anchor.
    pub const fn fraction(self) -> (f32, f32) {
        match self {
            Self::Center => (0.5, 0.5),
            Self::Left => (0.0, 0.5),
            Self::Right => (1.0, 0.5),
            Self::Top => (0.5, 0.0),
            Self::Bottom => (0.5, 1.0),
            Self::TopLeft => (0.0, 0.0),
            Self::TopRight => (1.0, 0.0),
            Self::BottomLeft => (0.0, 1.0),
            Self::BottomRight => (1.0, 1.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextTransform {
    None,
    Uppercase,
    Lowercase,
}

#[derive(Debug, thiserror::Error)]
pub enum StyleError {
    #[error("reading style {path}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("style is not valid JSON")]
    Json(#[from] serde_json::Error),
    #[error("style version must be 8")]
    Version,
    #[error("style layer {layer:?}: {message}")]
    Layer { layer: String, message: String },
    #[error("style sprite: {0}")]
    SpriteRef(String),
    #[error(transparent)]
    Sprite(#[from] SpriteError),
}

#[derive(Deserialize)]
struct RawStyle {
    version: u8,
    sprite: Option<Json>,
    #[serde(default)]
    layers: Vec<RawLayer>,
}

#[derive(Deserialize)]
struct RawLayer {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    source: Option<String>,
    #[serde(rename = "source-layer")]
    source_layer: Option<String>,
    minzoom: Option<f64>,
    maxzoom: Option<f64>,
    filter: Option<Json>,
    #[serde(default)]
    paint: Map<String, Json>,
    #[serde(default)]
    layout: Map<String, Json>,
}

/// `text-field` as an expression, or a `"{name} ({pop})"` token template.
fn text_field(value: &Json) -> Result<Expr, expr::ExprError> {
    let Json::String(template) = value else { return Expr::parse(value) };
    if !template.contains('{') {
        return Expr::parse(value);
    }
    let mut parts = Vec::new();
    let mut rest = template.as_str();
    while let Some(open) = rest.find('{') {
        let Some(close) = rest[open..].find('}') else { break };
        if open > 0 {
            parts.push(json!(&rest[..open]));
        }
        parts.push(json!(["to-string", ["get", &rest[open + 1..open + close]]]));
        rest = &rest[open + close + 1..];
    }
    if !rest.is_empty() {
        parts.push(json!(rest));
    }
    Expr::parse(&Json::Array(std::iter::once(json!("concat")).chain(parts).collect()))
}

fn symbol(
    layer: &RawLayer,
    sprite: Option<&Arc<Sprite>>,
    fail: &impl Fn(String) -> StyleError,
) -> Result<Symbol, StyleError> {
    let layout = &layer.layout;
    let field = layout.get("text-field");
    if field.is_none() && !layout.contains_key("icon-image") {
        return Err(fail("needs `text-field` or `icon-image`".into()));
    }
    let expr = |section: &Map<String, Json>, name: &str, default: Json| {
        Expr::parse(section.get(name).unwrap_or(&default)).map_err(|e| fail(format!("{name}: {e}")))
    };
    let number = |name: &str, default: f64| {
        layout.get(name).map_or(Ok(default), |v| {
            v.as_f64().ok_or_else(|| fail(format!("{name} must be a number")))
        })
    };
    let offset = match layout.get("text-offset") {
        None => [0.0, 0.0],
        Some(v) => match v.as_array().map(Vec::as_slice) {
            Some([Json::Number(x), Json::Number(y)]) => {
                [x.as_f64().unwrap_or(0.0), y.as_f64().unwrap_or(0.0)]
            }
            _ => return Err(fail("text-offset must be [x, y]".into())),
        },
    };
    let name = |key: &str, default: &str| {
        layout.get(key).map_or_else(
            || Ok(default.to_owned()),
            |v| {
                v.as_str().map(str::to_owned).ok_or_else(|| fail(format!("{key} must be a string")))
            },
        )
    };
    let anchor = name("text-anchor", "center")?;
    Ok(Symbol {
        field: field
            .map(|f| text_field(f).map_err(|e| fail(format!("text-field: {e}"))))
            .transpose()?,
        icon: icon(layer, sprite, fail)?,
        size: expr(layout, "text-size", json!(16))?,
        color: expr(&layer.paint, "text-color", json!("#000000"))?,
        opacity: expr(&layer.paint, "text-opacity", json!(1))?,
        halo_color: expr(&layer.paint, "text-halo-color", json!("rgba(0,0,0,0)"))?,
        halo_width: expr(&layer.paint, "text-halo-width", json!(0))?,
        offset,
        anchor: Anchor::parse(&anchor).ok_or_else(|| fail(format!("text-anchor {anchor:?}")))?,
        transform: match name("text-transform", "none")?.as_str() {
            "none" => TextTransform::None,
            "uppercase" => TextTransform::Uppercase,
            "lowercase" => TextTransform::Lowercase,
            other => return Err(fail(format!("text-transform {other:?}"))),
        },
        max_width: number("text-max-width", 10.0)?,
        placement: match name("symbol-placement", "point")?.as_str() {
            "point" => Placement::Point,
            "line" => Placement::Line,
            "line-center" => Placement::LineCenter,
            other => return Err(fail(format!("symbol-placement {other:?}"))),
        },
        spacing: number("symbol-spacing", 250.0)?.max(1.0),
        max_angle: number("text-max-angle", 45.0)?,
        allow_overlap: match layout.get("text-allow-overlap") {
            None => false,
            Some(v) => {
                v.as_bool().ok_or_else(|| fail("text-allow-overlap must be a boolean".into()))?
            }
        },
    })
}

fn icon(
    layer: &RawLayer,
    sprite: Option<&Arc<Sprite>>,
    fail: &impl Fn(String) -> StyleError,
) -> Result<Option<IconLayout>, StyleError> {
    let layout = &layer.layout;
    let Some(image) = layout.get("icon-image") else { return Ok(None) };
    let sprite = sprite.ok_or_else(|| fail("`icon-image` needs a `sprite` in the style".into()))?;
    if layout.get("symbol-placement").and_then(Json::as_str).is_some_and(|p| p != "point") {
        return Err(fail("icons are only supported with `symbol-placement: point`".into()));
    }
    let expr = |section: &Map<String, Json>, name: &str, default: Json| {
        Expr::parse(section.get(name).unwrap_or(&default)).map_err(|e| fail(format!("{name}: {e}")))
    };
    let anchor = layout.get("icon-anchor").map_or(Ok("center"), |v| {
        v.as_str().ok_or_else(|| fail("icon-anchor must be a string".into()))
    })?;
    let offset = match layout.get("icon-offset").and_then(Json::as_array).map(Vec::as_slice) {
        None if !layout.contains_key("icon-offset") => [0.0, 0.0],
        Some([Json::Number(x), Json::Number(y)]) => {
            [x.as_f64().unwrap_or(0.0), y.as_f64().unwrap_or(0.0)]
        }
        _ => return Err(fail("icon-offset must be [x, y]".into())),
    };
    Ok(Some(IconLayout {
        image: Expr::parse(image).map_err(|e| fail(format!("icon-image: {e}")))?,
        size: expr(layout, "icon-size", json!(1))?,
        anchor: Anchor::parse(anchor).ok_or_else(|| fail(format!("icon-anchor {anchor:?}")))?,
        offset,
        opacity: expr(&layer.paint, "icon-opacity", json!(1))?,
        color: expr(&layer.paint, "icon-color", json!("#000000"))?,
        allow_overlap: match layout.get("icon-allow-overlap") {
            None => false,
            Some(v) => {
                v.as_bool().ok_or_else(|| fail("icon-allow-overlap must be a boolean".into()))?
            }
        },
        sprite: sprite.clone(),
    }))
}

/// The style's `sprite`: a local path (relative to the style file), without extension.
fn load_sprite(value: &Json, base: Option<&Path>) -> Result<Arc<Sprite>, StyleError> {
    let reference = value.as_str().ok_or_else(|| {
        StyleError::SpriteRef("only a single sprite path is supported (not an array)".into())
    })?;
    if reference.contains("://") {
        return Err(StyleError::SpriteRef(format!(
            "{reference}: remote sprites are not fetched; point `sprite` at local files"
        )));
    }
    let path = Path::new(reference);
    let path = match base {
        _ if path.is_absolute() => path.to_owned(),
        Some(dir) => dir.join(path),
        None => {
            return Err(StyleError::SpriteRef(format!(
                "{reference} is relative but the style was not loaded from a file"
            )));
        }
    };
    Ok(Arc::new(Sprite::load(&path)?))
}

impl Style {
    pub fn load(path: &Path) -> Result<Self, StyleError> {
        let text = std::fs::read_to_string(path)
            .map_err(|source| StyleError::Read { path: path.display().to_string(), source })?;
        Self::parse_at(&text, path.parent())
    }

    #[cfg(test)]
    pub fn parse(text: &str) -> Result<Self, StyleError> {
        Self::parse_at(text, None)
    }

    /// Parse a style whose relative `sprite` path resolves against `base`.
    pub fn parse_at(text: &str, base: Option<&Path>) -> Result<Self, StyleError> {
        let raw: RawStyle = serde_json::from_str(text)?;
        (raw.version == 8).ok_or(StyleError::Version)?;
        let sprite = raw.sprite.as_ref().map(|s| load_sprite(s, base)).transpose()?;
        let mut background = None;
        let mut layers = Vec::new();
        for layer in raw.layers {
            let id = layer.id.clone();
            let fail = |message: String| StyleError::Layer { layer: id.clone(), message };
            if layer.layout.get("visibility").and_then(Json::as_str) == Some("none") {
                continue;
            }
            let prop = |name: &str, default: Json| {
                Expr::parse(layer.paint.get(name).unwrap_or(&default))
                    .map_err(|e| fail(format!("{name}: {e}")))
            };
            let paint = match layer.kind.as_str() {
                "background" => {
                    background = Some(prop("background-color", json!("#000000"))?);
                    continue;
                }
                "fill" => Paint::Fill {
                    color: prop("fill-color", json!("#000000"))?,
                    opacity: prop("fill-opacity", json!(1))?,
                    outline: layer
                        .paint
                        .get("fill-outline-color")
                        .map(|v| {
                            Expr::parse(v).map_err(|e| fail(format!("fill-outline-color: {e}")))
                        })
                        .transpose()?,
                },
                "line" => Paint::Line {
                    color: prop("line-color", json!("#000000"))?,
                    width: prop("line-width", json!(1))?,
                    opacity: prop("line-opacity", json!(1))?,
                },
                "circle" => Paint::Circle {
                    color: prop("circle-color", json!("#000000"))?,
                    radius: prop("circle-radius", json!(5))?,
                    opacity: prop("circle-opacity", json!(1))?,
                    stroke_color: prop("circle-stroke-color", json!("#000000"))?,
                    stroke_width: prop("circle-stroke-width", json!(0))?,
                },
                "symbol" => Paint::Symbol(Box::new(symbol(&layer, sprite.as_ref(), &fail)?)),
                other => return Err(fail(format!("layer type `{other}` is not supported"))),
            };
            let source = layer.source.ok_or_else(|| fail("missing `source`".into()))?;
            let source_layer =
                layer.source_layer.ok_or_else(|| fail("missing `source-layer`".into()))?;
            let filter = layer
                .filter
                .as_ref()
                .map(Expr::parse)
                .transpose()
                .map_err(|e| fail(format!("filter: {e}")))?;
            layers.push(StyleLayer {
                id: layer.id,
                source,
                source_layer,
                minzoom: layer.minzoom.unwrap_or(0.0),
                maxzoom: layer.maxzoom.unwrap_or(24.0),
                filter,
                paint,
            });
        }
        Ok(Self { background, layers })
    }

    /// One fill/line/circle trio per planisphere layer and MVT layer, so every layer renders
    /// without a style file. MVT layer names come from `vector_layers`, else the layer id.
    pub fn default_for(layers: &BTreeMap<String, Layer>) -> Self {
        const PALETTE: [&str; 6] =
            ["#e4572e", "#2e86ab", "#76b041", "#a23b72", "#f1a208", "#3d405b"];
        let mut out = Vec::new();
        for (i, layer) in layers.values().enumerate() {
            let colour = json!(PALETTE[i % PALETTE.len()]);
            let names: Vec<String> = match layer.meta.vector_layers.as_slice() {
                [] => vec![layer.id.clone()],
                vls => vls.iter().filter_map(|v| v["id"].as_str().map(str::to_owned)).collect(),
            };
            for name in names {
                let geom = |t: &str| {
                    Some(Expr::parse(&json!(["==", ["geometry-type"], t])).expect("static filter"))
                };
                let lit = |v: Json| Expr::parse(&v).expect("static literal");
                let base = |suffix: &str, filter, paint| StyleLayer {
                    id: format!("{}:{name}:{suffix}", layer.id),
                    source: layer.id.clone(),
                    source_layer: name.clone(),
                    minzoom: 0.0,
                    maxzoom: 24.0,
                    filter,
                    paint,
                };
                out.push(base(
                    "fill",
                    geom("Polygon"),
                    Paint::Fill {
                        color: lit(colour.clone()),
                        opacity: lit(json!(0.5)),
                        outline: Some(lit(colour.clone())),
                    },
                ));
                out.push(base(
                    "line",
                    geom("LineString"),
                    Paint::Line {
                        color: lit(colour.clone()),
                        width: lit(json!(1.5)),
                        opacity: lit(json!(1)),
                    },
                ));
                out.push(base(
                    "circle",
                    geom("Point"),
                    Paint::Circle {
                        color: lit(colour.clone()),
                        radius: lit(json!(4)),
                        opacity: lit(json!(1)),
                        stroke_color: lit(json!("#ffffff")),
                        stroke_width: lit(json!(1)),
                    },
                ));
            }
        }
        Self { background: None, layers: out }
    }

    /// `(style layer id, source)` for sources that are not planisphere layers (logged, not fatal).
    pub fn unknown_sources<'a>(
        &'a self,
        layers: &BTreeMap<String, Layer>,
    ) -> Vec<(&'a str, &'a str)> {
        self.layers
            .iter()
            .filter(|l| !layers.contains_key(&l.source))
            .map(|l| (l.id.as_str(), l.source.as_str()))
            .collect()
    }
}

#[cfg(test)]
mod tests;
