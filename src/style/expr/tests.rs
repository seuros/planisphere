use std::collections::HashMap;

use mvt_reader::feature::Value as M;
use serde_json::json;

use super::*;

fn props() -> HashMap<String, M> {
    HashMap::from([
        ("name".to_owned(), M::String("Tunis".to_owned())),
        ("pop".to_owned(), M::Int(640_000)),
        ("km".to_owned(), M::Float(250.0)),
        ("capital".to_owned(), M::Bool(true)),
    ])
}

fn eval(expr: &serde_json::Value, zoom: f64) -> Value {
    let props = props();
    let ctx = Context { properties: Some(&props), geometry_type: "Point", zoom };
    Expr::parse(expr).unwrap_or_else(|e| panic!("{expr}: {e}")).eval(&ctx)
}

#[test]
fn evaluates_lookups_and_logic() {
    let cases = [
        (json!(["get", "name"]), Value::Str("Tunis".into())),
        (json!(["get", "missing"]), Value::Null),
        (json!(["has", "pop"]), Value::Bool(true)),
        (json!(["==", ["geometry-type"], "Point"]), Value::Bool(true)),
        (json!([">=", ["get", "pop"], 500_000]), Value::Bool(true)),
        (json!(["!=", ["get", "name"], 3]), Value::Bool(true)),
        (json!(["<", ["get", "name"], 3]), Value::Bool(false)),
        (json!(["all", ["get", "capital"], ["<", ["get", "km"], 300]]), Value::Bool(true)),
        (json!(["any", false, ["!", ["get", "capital"]]]), Value::Bool(false)),
        (json!(["case", ["get", "capital"], "big", "small"]), Value::Str("big".into())),
        (json!(["match", ["get", "name"], ["Paris", "Tunis"], 1, 0]), Value::Num(1.0)),
        (json!(["match", ["get", "name"], "Oslo", 1, 0]), Value::Num(0.0)),
        (json!(["coalesce", ["get", "nope"], ["get", "pop"]]), Value::Num(640_000.0)),
        (json!(["to-number", ["get", "name"], 7]), Value::Num(7.0)),
        (json!(["to-string", ["get", "pop"]]), Value::Str("640000".into())),
        (json!(["step", ["get", "km"], "near", 100, "mid", 1000, "far"]), Value::Str("mid".into())),
        (json!(["literal", "x"]), Value::Str("x".into())),
    ];
    for (expr, expected) in cases {
        assert_eq!(eval(&expr, 5.0), expected, "{expr}");
    }
}

#[test]
fn interpolates_numbers_colours_and_zoom() {
    assert_eq!(
        eval(&json!(["interpolate", ["linear"], ["get", "km"], 0, 0, 500, 10]), 0.0),
        Value::Num(5.0)
    );
    assert_eq!(
        eval(&json!(["interpolate", ["linear"], ["zoom"], 2, 1, 4, 3]), 1.0),
        Value::Num(1.0)
    );
    assert_eq!(
        eval(&json!(["interpolate", ["linear"], ["zoom"], 2, 1, 4, 3]), 9.0),
        Value::Num(3.0)
    );
    let grey =
        eval(&json!(["interpolate", ["linear"], ["get", "km"], 0, "#000", 500, "#fff"]), 0.0);
    let c = grey.as_color().expect("colour");
    assert!((c.r - 0.5).abs() < 1e-6, "{c:?}");
    let exp = eval(&json!(["interpolate", ["exponential", 2], ["zoom"], 0, 0, 2, 3]), 1.0);
    assert_eq!(exp, Value::Num(1.0), "2^1-1 / 2^2-1 = 1/3 of 3");
}

#[test]
fn rejects_unsupported_syntax() {
    for (expr, needle) in [
        (json!(["slice", "x", 1]), "unsupported expression operator `slice`"),
        (json!(["interpolate", ["cubic-bezier", 0, 0, 1, 1], ["zoom"], 0, 1]), "supports"),
        (json!(["step", ["zoom"], 1, 5, 2, 3, 3]), "strictly ascending"),
        (json!(["case", true, 1]), "pairs"),
        (json!({"a": 1}), "objects"),
        (json!([1, 2]), "operator name"),
    ] {
        let error = Expr::parse(&expr).expect_err(&expr.to_string());
        assert!(error.0.contains(needle), "{expr}: {error}");
    }
}

#[test]
fn string_operators() {
    let props = std::collections::HashMap::from([
        ("name".to_owned(), mvt_reader::feature::Value::String("Zürich".into())),
        ("pop".to_owned(), mvt_reader::feature::Value::Int(421_878)),
    ]);
    let ctx = Context { properties: Some(&props), geometry_type: "Point", zoom: 0.0 };
    let eval = |e: serde_json::Value| Expr::parse(&e).expect("expr").eval(&ctx);
    assert_eq!(
        eval(json!(["concat", ["get", "name"], " ", ["get", "pop"], ["get", "missing"]])),
        Value::Str("Zürich 421878".into())
    );
    assert_eq!(eval(json!(["upcase", ["get", "name"]])), Value::Str("ZÜRICH".into()));
    assert_eq!(eval(json!(["downcase", "ABC"])), Value::Str("abc".into()));
}
