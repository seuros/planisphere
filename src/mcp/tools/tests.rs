use std::assert_matches;

use super::*;
use crate::layers::resolve;
use crate::layers::test_support::candidate;

#[test]
fn builds_regprocedure_per_signature() {
    let cases: [(&[&str], &str); 3] = [
        (&["integer"; 3], r#""tiles"."roads"(integer,integer,integer)"#),
        (
            &["integer", "integer", "integer", "json"],
            r#""tiles"."roads"(integer,integer,integer,json)"#,
        ),
        (
            &["integer", "integer", "integer", "jsonb"],
            r#""tiles"."roads"(integer,integer,integer,jsonb)"#,
        ),
    ];
    for (args, expected) in cases {
        let layer = resolve([candidate("tiles", "roads", args, None)]).pop().unwrap();
        assert_eq!(regprocedure(&layer), expected, "args {args:?}");
    }
    let weird = resolve([candidate("my\"schema", "fn", &["integer"; 3], None)]).pop().unwrap();
    assert_eq!(regprocedure(&weird), r#""my""schema"."fn"(integer,integer,integer)"#);
}

#[test]
fn maps_errors_to_tool_errors() {
    assert_matches!(
        tool_error(&AppError::UnknownLayer("x".into())),
        ToolError::InvalidArguments(_)
    );
    assert_matches!(
        tool_error(&AppError::Unavailable { reason: "circuit open", retry_after_secs: 1 }),
        ToolError::Execution(_)
    );
}
