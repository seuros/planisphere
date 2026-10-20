//! `MapLibre` expression subset, parsed once at style load so unsupported syntax fails fast.
//!
//! Supported: literals, `literal`, `get`, `has`, `geometry-type`, `zoom`, `==` `!=` `<` `<=`
//! `>` `>=`, `all`, `any`, `!`, `case`, `match`, `coalesce`, `to-number`, `to-string`,
//! `step`, and `interpolate` (`linear` / `exponential`) over numbers and colours.
//! `geometry-type` reports the base type (`Point`, `LineString`, `Polygon`), like legacy `$type`.

use std::collections::HashMap;

use serde_json::Value as Json;

use super::color::Color;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Color(Color),
}

impl Value {
    /// `to-string` semantics: null is empty, numbers print without a trailing `.0`.
    pub fn into_text(self) -> String {
        match self {
            Self::Null => String::new(),
            Self::Bool(b) => b.to_string(),
            Self::Num(n) => n.to_string(),
            Self::Str(s) => s,
            Self::Color(c) => {
                format!("rgba({},{},{},{})", c.r * 255.0, c.g * 255.0, c.b * 255.0, c.a)
            }
        }
    }

    pub const fn as_num(&self) -> Option<f64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_color(&self) -> Option<Color> {
        match self {
            Self::Color(c) => Some(*c),
            Self::Str(s) => Color::parse(s),
            _ => None,
        }
    }

    const fn truthy(&self) -> bool {
        matches!(self, Self::Bool(true))
    }
}

impl From<&mvt_reader::feature::Value> for Value {
    fn from(value: &mvt_reader::feature::Value) -> Self {
        use mvt_reader::feature::Value as M;
        #[expect(clippy::cast_precision_loss, reason = "MapLibre numbers are f64")]
        match value {
            M::String(s) => Self::Str(s.clone()),
            M::Float(f) => Self::Num(f64::from(*f)),
            M::Double(d) => Self::Num(*d),
            M::Int(i) | M::SInt(i) => Self::Num(*i as f64),
            M::UInt(u) => Self::Num(*u as f64),
            M::Bool(b) => Self::Bool(*b),
            M::Null => Self::Null,
        }
    }
}

/// What an expression can see while evaluating one feature.
pub struct Context<'a> {
    pub properties: Option<&'a HashMap<String, mvt_reader::feature::Value>>,
    pub geometry_type: &'static str,
    pub zoom: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Lit(Value),
    Get(String),
    Has(String),
    GeometryType,
    Zoom,
    Compare(Cmp, Box<Self>, Box<Self>),
    All(Vec<Self>),
    Any(Vec<Self>),
    Not(Box<Self>),
    Case(Vec<(Self, Self)>, Box<Self>),
    Match(Box<Self>, Vec<(Vec<Value>, Self)>, Box<Self>),
    Coalesce(Vec<Self>),
    ToNumber(Vec<Self>),
    ToString(Box<Self>),
    Concat(Vec<Self>),
    Upcase(Box<Self>),
    Downcase(Box<Self>),
    Step(Box<Self>, Box<Self>, Vec<(f64, Self)>),
    /// `base` 1.0 is linear.
    Interpolate {
        base: f64,
        input: Box<Self>,
        stops: Vec<(f64, Self)>,
    },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("{0}")]
pub struct ExprError(pub String);

fn err<T>(msg: impl Into<String>) -> Result<T, ExprError> {
    Err(ExprError(msg.into()))
}

impl Expr {
    pub fn parse(json: &Json) -> Result<Self, ExprError> {
        match json {
            Json::Null => Ok(Self::Lit(Value::Null)),
            Json::Bool(b) => Ok(Self::Lit(Value::Bool(*b))),
            Json::Number(n) => Ok(Self::Lit(Value::Num(n.as_f64().unwrap_or(0.0)))),
            Json::String(s) => Ok(Self::Lit(Value::Str(s.clone()))),
            Json::Object(_) => err("objects are not supported as expressions"),
            Json::Array(items) => Self::parse_call(items),
        }
    }

    fn parse_call(items: &[Json]) -> Result<Self, ExprError> {
        let Some((Json::String(op), args)) = items.split_first() else {
            return err("expression arrays must start with an operator name");
        };
        let all = |args: &[Json]| args.iter().map(Self::parse).collect::<Result<Vec<_>, _>>();
        let one = |args: &[Json]| match args {
            [a] => Self::parse(a).map(Box::new),
            _ => err(format!("`{op}` takes one argument")),
        };
        let name = |args: &[Json]| match args {
            [Json::String(key)] => Ok(key.clone()),
            _ => err(format!("`{op}` takes one string (object lookups are not supported)")),
        };
        let cmp = |c: Cmp| match args {
            [a, b] => Ok(Self::Compare(c, Box::new(Self::parse(a)?), Box::new(Self::parse(b)?))),
            _ => err(format!("`{op}` takes two arguments")),
        };
        match op.as_str() {
            "literal" => match args {
                [v] => Self::parse(v).and_then(|e| match e {
                    Self::Lit(_) => Ok(e),
                    _ => err("`literal` arrays are not supported"),
                }),
                _ => err("`literal` takes one argument"),
            },
            "get" => name(args).map(Self::Get),
            "has" => name(args).map(Self::Has),
            "geometry-type" => Ok(Self::GeometryType),
            "zoom" => Ok(Self::Zoom),
            "==" => cmp(Cmp::Eq),
            "!=" => cmp(Cmp::Ne),
            "<" => cmp(Cmp::Lt),
            "<=" => cmp(Cmp::Le),
            ">" => cmp(Cmp::Gt),
            ">=" => cmp(Cmp::Ge),
            "all" => all(args).map(Self::All),
            "any" => all(args).map(Self::Any),
            "!" => one(args).map(Self::Not),
            "coalesce" => all(args).map(Self::Coalesce),
            "to-number" => all(args).map(Self::ToNumber),
            "to-string" => one(args).map(Self::ToString),
            "concat" => all(args).map(Self::Concat),
            "upcase" => one(args).map(Self::Upcase),
            "downcase" => one(args).map(Self::Downcase),
            "case" => parse_case(args),
            "match" => parse_match(args),
            "step" => {
                let [input, default, rest @ ..] = args else {
                    return err("`step` needs input and default");
                };
                Ok(Self::Step(
                    Box::new(Self::parse(input)?),
                    Box::new(Self::parse(default)?),
                    stops(rest)?,
                ))
            }
            "interpolate" => {
                let [kind, input, rest @ ..] = args else {
                    return err("`interpolate` needs type and input");
                };
                let base = match kind.as_array().map(Vec::as_slice) {
                    Some([Json::String(k)]) if k == "linear" => 1.0,
                    Some([Json::String(k), Json::Number(b)]) if k == "exponential" => {
                        b.as_f64().unwrap_or(1.0)
                    }
                    _ => {
                        return err(
                            "`interpolate` supports [\"linear\"] and [\"exponential\", base]",
                        );
                    }
                };
                let stops = stops(rest)?;
                (!stops.is_empty())
                    .ok_or_else(|| ExprError("`interpolate` needs at least one stop".into()))?;
                Ok(Self::Interpolate { base, input: Box::new(Self::parse(input)?), stops })
            }
            other => err(format!("unsupported expression operator `{other}`")),
        }
    }

    pub fn eval(&self, ctx: &Context<'_>) -> Value {
        match self {
            Self::Lit(v) => v.clone(),
            Self::Get(key) => {
                ctx.properties.and_then(|p| p.get(key)).map_or(Value::Null, Value::from)
            }
            Self::Has(key) => Value::Bool(ctx.properties.is_some_and(|p| p.contains_key(key))),
            Self::GeometryType => Value::Str(ctx.geometry_type.to_owned()),
            Self::Zoom => Value::Num(ctx.zoom),
            Self::Compare(op, a, b) => Value::Bool(compare(*op, &a.eval(ctx), &b.eval(ctx))),
            Self::All(items) => Value::Bool(items.iter().all(|e| e.eval(ctx).truthy())),
            Self::Any(items) => Value::Bool(items.iter().any(|e| e.eval(ctx).truthy())),
            Self::Not(e) => Value::Bool(!e.eval(ctx).truthy()),
            Self::Case(branches, fallback) => branches
                .iter()
                .find(|(cond, _)| cond.eval(ctx).truthy())
                .map_or_else(|| fallback.eval(ctx), |(_, out)| out.eval(ctx)),
            Self::Match(input, cases, fallback) => {
                let v = input.eval(ctx);
                cases
                    .iter()
                    .find(|(labels, _)| labels.contains(&v))
                    .map_or_else(|| fallback.eval(ctx), |(_, out)| out.eval(ctx))
            }
            Self::Coalesce(items) => {
                items.iter().map(|e| e.eval(ctx)).find(|v| *v != Value::Null).unwrap_or(Value::Null)
            }
            Self::ToNumber(items) => items
                .iter()
                .find_map(|e| match e.eval(ctx) {
                    Value::Num(n) => Some(n),
                    Value::Bool(b) => Some(f64::from(u8::from(b))),
                    Value::Str(s) => s.trim().parse().ok(),
                    Value::Null | Value::Color(_) => None,
                })
                .map_or(Value::Null, Value::Num),
            Self::ToString(e) => Value::Str(e.eval(ctx).into_text()),
            Self::Concat(parts) => {
                Value::Str(parts.iter().map(|p| p.eval(ctx).into_text()).collect())
            }
            Self::Upcase(e) => Value::Str(e.eval(ctx).into_text().to_uppercase()),
            Self::Downcase(e) => Value::Str(e.eval(ctx).into_text().to_lowercase()),
            Self::Step(input, default, stops) => {
                let Some(x) = input.eval(ctx).as_num() else { return default.eval(ctx) };
                stops
                    .iter()
                    .rev()
                    .find(|(at, _)| x >= *at)
                    .map_or_else(|| default.eval(ctx), |(_, out)| out.eval(ctx))
            }
            Self::Interpolate { base, input, stops } => {
                interpolate(*base, input.eval(ctx).as_num(), stops, ctx)
            }
        }
    }
}

fn parse_case(args: &[Json]) -> Result<Expr, ExprError> {
    let (fallback, pairs) = args.split_last().map_or_else(|| err("`case` needs a fallback"), Ok)?;
    pairs
        .len()
        .is_multiple_of(2)
        .ok_or_else(|| ExprError("`case` needs condition/output pairs".into()))?;
    let branches = pairs
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[cond, out]| Ok((Expr::parse(cond)?, Expr::parse(out)?)))
        .collect::<Result<_, ExprError>>()?;
    Ok(Expr::Case(branches, Box::new(Expr::parse(fallback)?)))
}

fn parse_match(args: &[Json]) -> Result<Expr, ExprError> {
    let [input, rest @ ..] = args else { return err("`match` needs an input") };
    let (fallback, pairs) =
        rest.split_last().map_or_else(|| err("`match` needs a fallback"), Ok)?;
    pairs
        .len()
        .is_multiple_of(2)
        .ok_or_else(|| ExprError("`match` needs label/output pairs".into()))?;
    let cases = pairs
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[labels, out]| {
            let labels = match labels {
                Json::Array(labels) => labels.iter().map(label).collect::<Result<_, _>>()?,
                single => vec![label(single)?],
            };
            Ok((labels, Expr::parse(out)?))
        })
        .collect::<Result<_, ExprError>>()?;
    Ok(Expr::Match(Box::new(Expr::parse(input)?), cases, Box::new(Expr::parse(fallback)?)))
}

fn label(json: &Json) -> Result<Value, ExprError> {
    match json {
        Json::String(s) => Ok(Value::Str(s.clone())),
        Json::Number(n) => Ok(Value::Num(n.as_f64().unwrap_or(0.0))),
        Json::Bool(b) => Ok(Value::Bool(*b)),
        _ => err("`match` labels must be strings, numbers or booleans"),
    }
}

fn stops(args: &[Json]) -> Result<Vec<(f64, Expr)>, ExprError> {
    args.len()
        .is_multiple_of(2)
        .ok_or_else(|| ExprError("stops must be input/output pairs".into()))?;
    let stops: Vec<(f64, Expr)> = args
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| match p[0].as_f64() {
            Some(at) => Ok((at, Expr::parse(&p[1])?)),
            None => err("stop inputs must be numeric literals"),
        })
        .collect::<Result<_, _>>()?;
    stops
        .windows(2)
        .all(|w| w[0].0 < w[1].0)
        .ok_or_else(|| ExprError("stop inputs must be strictly ascending".into()))?;
    Ok(stops)
}

fn compare(op: Cmp, a: &Value, b: &Value) -> bool {
    let ord = match (a, b) {
        (Value::Num(x), Value::Num(y)) => x.partial_cmp(y),
        (Value::Str(x), Value::Str(y)) => Some(x.cmp(y)),
        (Value::Bool(x), Value::Bool(y)) => Some(x.cmp(y)),
        (Value::Null, Value::Null) => Some(std::cmp::Ordering::Equal),
        _ => None,
    };
    match (op, ord) {
        (Cmp::Eq, Some(o)) => o.is_eq(),
        (Cmp::Ne, o) => o.is_none_or(std::cmp::Ordering::is_ne),
        (Cmp::Lt, Some(o)) => o.is_lt(),
        (Cmp::Le, Some(o)) => o.is_le(),
        (Cmp::Gt, Some(o)) => o.is_gt(),
        (Cmp::Ge, Some(o)) => o.is_ge(),
        (_, None) => false,
    }
}

fn interpolate(base: f64, input: Option<f64>, stops: &[(f64, Expr)], ctx: &Context<'_>) -> Value {
    let (first, last) = (&stops[0], &stops[stops.len() - 1]);
    let Some(input) = input else { return first.1.eval(ctx) };
    if input <= first.0 {
        return first.1.eval(ctx);
    }
    if input >= last.0 {
        return last.1.eval(ctx);
    }
    let upper = stops.iter().position(|(at, _)| *at > input).unwrap_or(stops.len() - 1);
    let ((lo_at, lo), (hi_at, hi)) = (&stops[upper - 1], &stops[upper]);
    let progress = if (base - 1.0).abs() < f64::EPSILON {
        (input - lo_at) / (hi_at - lo_at)
    } else {
        (base.powf(input - lo_at) - 1.0) / (base.powf(hi_at - lo_at) - 1.0)
    };
    let (lo, hi) = (lo.eval(ctx), hi.eval(ctx));
    match (lo.as_num(), hi.as_num()) {
        (Some(from), Some(to)) => Value::Num((to - from).mul_add(progress, from)),
        #[expect(clippy::cast_possible_truncation, reason = "progress is in 0..=1")]
        _ => match (lo.as_color(), hi.as_color()) {
            (Some(from), Some(to)) => Value::Color(from.lerp(to, progress as f32)),
            _ => lo,
        },
    }
}

#[cfg(test)]
mod tests;
