use std::assert_matches;

use usage_rs::test as harness;

use super::*;
use crate::auth::Verifier;
use crate::auth::test_support::{config, now, testdata};

fn parse(words: &[&str]) -> Result<Cli, String> {
    let argv = harness::argv(words.iter().copied());
    harness::parse(Cli::spec(), &argv.words(), Cli::parse_from)
}

#[test]
fn parses_token_command() {
    let cli =
        parse(&["token", "--key", "k.pem", "--iss", "dev", "--claim", "a=1", "--claim", "b=x"])
            .expect("parses");
    assert_matches!(&cli.command, Command::Token(t) if t.ttl == 900 && t.alg == "EdDSA" && t.claim.len() == 2);
    let error = parse(&["token", "--key", "k.pem", "--iss", "dev", "--wat"]).unwrap_err();
    assert!(error.contains("--wat"), "{error}");
}

#[test]
fn minted_tokens_verify() {
    let cli = parse(&[
        "token",
        "--key",
        testdata("ed25519.pem").to_str().unwrap(),
        "--iss",
        "hallucination",
        "--sub",
        "alice",
        "--tenant",
        "acme",
        "--claim",
        "nation=Qwendom",
        "--claim",
        "level=3",
    ])
    .expect("parses");
    let Command::Token(token) = cli.command else { panic!("token command") };
    let jwt = token.mint(u64::try_from(now()).unwrap()).expect("mints");
    let claims = Verifier::load(&config(), &crate::auth::Remotes::default())
        .unwrap()
        .verify(&jwt)
        .expect("verifies");
    assert_eq!(claims.tenant.as_deref(), Some("acme"));
    assert!(
        claims.json.contains(r#""nation":"Qwendom""#) && claims.json.contains(r#""level":3"#),
        "{}",
        claims.json
    );
}
