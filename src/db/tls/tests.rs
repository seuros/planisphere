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
        let parsed = parse(&conn).unwrap_or_else(|e| panic!("{conn}: {e}"));
        assert_eq!(parsed.settings.mode, mode, "{conn}");
        assert_eq!(
            parsed.settings.root_cert.as_ref().and_then(|p| p.file_name()).and_then(|n| n.to_str()),
            root,
            "{conn}"
        );
        assert_eq!(parsed.options.get_host(), "h", "{conn}");
        let options = configure(parsed.options, &parsed.settings).expect("configure");
        let expected = match mode {
            Mode::Disable => PgSslMode::Disable,
            Mode::Prefer => PgSslMode::Prefer,
            Mode::Require => PgSslMode::Require,
            Mode::VerifyCa => PgSslMode::VerifyCa,
            Mode::VerifyFull => PgSslMode::VerifyFull,
        };
        // PgSslMode has no PartialEq.
        assert_eq!(format!("{:?}", options.get_ssl_mode()), format!("{expected:?}"), "{conn}");
    }
}

#[test]
fn dsns_keep_every_connection_field() {
    let parsed = parse(
        "host=db.example port=6543 user='me too' password='it\\'s' dbname=gis \
         application_name=x options='-c search_path=a'",
    )
    .expect("dsn");
    let options = &parsed.options;
    assert_eq!(
        (options.get_host(), options.get_port(), options.get_username()),
        ("db.example", 6543, "me too")
    );
    assert_eq!(options.get_database(), Some("gis"));
    assert_eq!(options.get_application_name(), Some("x"));
    assert_eq!(options.get_options(), Some("-c search_path=a"));
    assert_eq!(parsed.user.as_deref(), Some("me too"));
    assert!(format!("{options:?}").contains(r#"password: Some("it's")"#), "{options:?}");

    let socket = parse("host=/var/run/postgresql dbname=gis").expect("socket dsn");
    assert_eq!(
        socket.options.get_socket().map(|p| p.to_string_lossy().into_owned()).as_deref(),
        Some("/var/run/postgresql")
    );
    assert_eq!(socket.user, None);
}

#[test]
fn urls_report_the_user_they_name() {
    let user = |url: &str| parse(url).expect("url").user;
    assert_eq!(user("postgres://reader:secret@db/gis").as_deref(), Some("reader"));
    assert_eq!(user("postgres://we%40rd@db/gis").as_deref(), Some("we@rd"));
    assert_eq!(user("postgres://db/gis?user=q").as_deref(), Some("q"));
    assert_eq!(user("postgres://db/gis"), None);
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
    let options = || parse("postgres://u@h/db").expect("url").options;
    let missing = Settings {
        mode: Mode::VerifyFull,
        root_cert: Some("/nonexistent.pem".into()),
        client_cert: None,
        client_key: None,
    };
    assert!(matches!(configure(options(), &missing), Err(TlsError::Read { .. })));
    let not_a_cert = Settings { root_cert: Some(testdata("README").into()), ..missing.clone() };
    assert!(matches!(configure(options(), &not_a_cert), Err(TlsError::NoCertificates(_))));
    let no_key = Settings {
        root_cert: Some(testdata("ca.pem").into()),
        client_cert: Some(testdata("server.pem").into()),
        client_key: Some(testdata("ca.pem").into()),
        ..missing
    };
    assert!(matches!(configure(options(), &no_key), Err(TlsError::Read { .. })), "not a key");
}

#[test]
fn configures_every_mode() {
    let options = || parse("postgres://u@h/db").expect("url").options;
    let base =
        Settings { mode: Mode::Disable, root_cert: None, client_cert: None, client_key: None };
    for mode in [Mode::Disable, Mode::Prefer, Mode::Require] {
        assert!(configure(options(), &Settings { mode, ..base.clone() }).is_ok(), "{mode:?}");
    }
    let pinned =
        Settings { mode: Mode::VerifyFull, root_cert: Some(testdata("ca.pem").into()), ..base };
    assert!(configure(options(), &pinned).is_ok());
    let client = Settings {
        client_cert: Some(testdata("server.pem").into()),
        client_key: Some(testdata("server.key").into()),
        ..pinned
    };
    assert!(configure(options(), &client).is_ok(), "client certificate auth");
}

#[test]
fn root_bundles_load_every_certificate() {
    // RDS ships one PEM bundle of many CAs; the one that matters may be anywhere in it.
    let dir = tempfile::tempdir().expect("tempdir");
    let bundle = dir.path().join("bundle.pem");
    let pem = |name: &str| std::fs::read_to_string(testdata(name)).expect("pem");
    std::fs::write(&bundle, pem("other-ca.pem") + &pem("ca.pem")).expect("write");
    let loaded = certificates(&bundle).expect("bundle loads");
    assert_eq!(CertificateDer::pem_slice_iter(&loaded).count(), 2, "passed on whole");
}
