use super::*;

#[derive(Debug, thiserror::Error)]
#[error("loading style")]
struct Outer(#[source] Inner);

#[derive(Debug, thiserror::Error)]
#[error("layer \"x\": symbol is not supported")]
struct Inner;

#[derive(Debug, thiserror::Error)]
#[error("wrapper: {0}")]
struct Repeats(#[source] Inner);

#[test]
fn joins_the_cause_chain() {
    assert_eq!(chain(&Outer(Inner)), "loading style: layer \"x\": symbol is not supported");
    assert_eq!(chain(&Inner), "layer \"x\": symbol is not supported");
    assert_eq!(
        chain(&Repeats(Inner)),
        "wrapper: layer \"x\": symbol is not supported",
        "no duplicated cause"
    );
}
