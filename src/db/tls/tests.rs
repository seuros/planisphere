use super::*;

fn testdata(name: &str) -> String {
    format!("{}/src/db/tls/testdata/{name}", env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn parses_modes_from_urls_and_dsns() {
    let ca = testdata("ca.pem");
    let cases: Vec<(String, Mode, Option<&str>)> = vec![
        ("postgres://u@h/db".into(), Mode::Prefer, None),
        ("postgres://u@h/db?sslmode=disable".into(), Mode::Disable, None),
        ("postgres://u@h/db?sslmode=require&application_name=x".into(), Mode::Require, None),
        ("postgres://u@h/db?sslmode=verify-full".into(), Mode::VerifyFull, None),
        (
            format!("postgres://u@h/db?sslmode=require&sslrootcert={ca}"),
            Mode::VerifyCa,
            Some("ca.pem"),
        ),
        (
            format!("host=h dbname=db sslmode=verify-ca sslrootcert='{ca}'"),
            Mode::VerifyCa,
            Some("ca.pem"),
        ),
        ("host=h user=u sslmode=allow".into(), Mode::Prefer, None),
    ];
    for (conn, mode, root) in cases {
        let (config, settings) = parse(&conn).unwrap_or_else(|e| panic!("{conn}: {e}"));
        assert_eq!(settings.mode, mode, "{conn}");
        assert_eq!(
            settings.root_cert.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()),
            root,
            "{conn}"
        );
        let expected = match mode {
            Mode::Disable => SslMode::Disable,
            Mode::Prefer => SslMode::Prefer,
            _ => SslMode::Require,
        };
        assert_eq!(
            config.get_ssl_mode(),
            expected,
            "{conn}: verify modes go to tokio-postgres as require"
        );
    }
}

#[test]
fn strips_only_tls_keys() {
    let (rest, found) = extract(
        "postgres://u:p@h:5432/db?sslmode=verify-full&application_name=g&sslrootcert=%2Fetc%2Frds.pem",
    );
    assert_eq!(rest, "postgres://u:p@h:5432/db?application_name=g");
    assert_eq!(
        found,
        [("sslmode".into(), "verify-full".into()), ("sslrootcert".into(), "/etc/rds.pem".into())]
    );

    let (rest, found) = extract("host=h password='it''s \\'quoted\\'' sslmode=require port=5432");
    assert!(
        rest.contains("password=") && rest.contains("port=5432") && !rest.contains("sslmode"),
        "{rest}"
    );
    assert_eq!(found, [("sslmode".into(), "require".into())]);

    assert_eq!(extract("postgres://h/db?sslmode=disable").0, "postgres://h/db", "no dangling ?");
}

#[test]
fn rejects_unknown_modes_and_bad_files() {
    assert!(matches!(parse("postgres://h/db?sslmode=maybe"), Err(TlsError::Mode(_))));
    let missing = Settings {
        mode: Mode::VerifyFull,
        root_cert: Some("/nonexistent.pem".into()),
        client_cert: None,
        client_key: None,
    };
    assert!(matches!(connector(&missing), Err(TlsError::Read { .. })));
    let not_a_cert = Settings { root_cert: Some(testdata("README").into()), ..missing };
    assert!(matches!(connector(&not_a_cert), Err(TlsError::NoCertificates(_))));
}

#[test]
fn builds_connectors_per_mode() {
    let base =
        Settings { mode: Mode::Disable, root_cert: None, client_cert: None, client_key: None };
    assert!(connector(&base).unwrap().is_none(), "disable: plaintext");
    for mode in [Mode::Prefer, Mode::Require] {
        assert!(connector(&Settings { mode, ..base.clone() }).unwrap().is_some());
    }
    let pinned =
        Settings { mode: Mode::VerifyFull, root_cert: Some(testdata("ca.pem").into()), ..base };
    assert!(connector(&pinned).unwrap().is_some());
    let client = Settings {
        client_cert: Some(testdata("server.pem").into()),
        client_key: Some(testdata("server.key").into()),
        ..pinned
    };
    assert!(connector(&client).unwrap().is_some(), "client certificate auth");
}

#[test]
fn root_bundles_load_every_certificate() {
    // RDS ships one PEM bundle of many CAs; the one that matters may be anywhere in it.
    let dir = tempfile::tempdir().expect("tempdir");
    let bundle = dir.path().join("bundle.pem");
    let pem = |name: &str| std::fs::read_to_string(testdata(name)).expect("pem");
    std::fs::write(&bundle, pem("other-ca.pem") + &pem("ca.pem")).expect("write");
    let store = roots(Some(&bundle)).expect("bundle loads");
    assert_eq!(store.len(), 2);
}
