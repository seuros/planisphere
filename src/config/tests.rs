use std::assert_matches;

use super::*;

const VALID: &str = r#"
listen = "127.0.0.1:8080"

[database]
url = "postgres://localhost/gis"
"#;

#[test]
fn parses_valid_config_with_defaults() {
    let config = Config::parse(VALID).expect("valid config");
    assert_eq!(config.listen, SocketAddr::from(([127, 0, 0, 1], 8080)));
    assert_eq!(config.database.pool_size, 8);
    assert_eq!(config.database.statement_timeout_ms, 10_000);
    assert_eq!(config.tiles.schemas, ["public"]);
    assert_eq!(config.database.connect_attempts, 10);
    assert_eq!(config.database.breaker.failure_threshold, 5);
    assert_eq!(config.rate_limit.burst, 100);
    assert!(!config.rate_limit.trust_x_forwarded_for);
    assert_eq!(config.public_url, None);
}

#[test]
fn rejects_invalid_values() {
    const CASES: &[(&str, &str)] = &[
        ("empty url", "listen = \"127.0.0.1:1\"\n[database]\nurl = \" \"\n"),
        ("zero pool", "listen = \"127.0.0.1:1\"\n[database]\nurl = \"x\"\npool_size = 0\n"),
        (
            "no schemas",
            "listen = \"127.0.0.1:1\"\n[database]\nurl = \"x\"\n[tiles]\nschemas = []\n",
        ),
        (
            "bad public_url",
            "listen = \"127.0.0.1:1\"\npublic_url = \"tiles.example\"\n[database]\nurl = \"x\"\n",
        ),
    ];
    for (name, raw) in CASES {
        assert_matches!(Config::parse(raw), Err(ConfigError::Invalid(_)), "case: {name}");
    }
}

#[test]
fn rejects_malformed_toml() {
    const PARSE_CASES: &[(&str, &str)] = &[
        ("missing database", "listen = \"127.0.0.1:1\"\n"),
        ("bad listen", "listen = \"nope\"\n[database]\nurl = \"x\"\n"),
        ("unknown key", "listen = \"127.0.0.1:1\"\nbogus = 1\n[database]\nurl = \"x\"\n"),
    ];
    for (name, raw) in PARSE_CASES {
        assert_matches!(Config::parse(raw), Err(ConfigError::Parse(_)), "case: {name}");
    }
}

#[test]
fn load_reports_missing_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let missing = dir.path().join("nope.toml");
    assert_matches!(Config::load(&missing), Err(ConfigError::Read { .. }));

    let present = dir.path().join("planisphere.toml");
    std::fs::write(&present, VALID).unwrap();
    Config::load(&present).expect("loads from disk");
}

#[test]
fn env_url_overrides_and_style_resolves_beside_config() {
    let raw = format!("{VALID}\n[wms]\nstyle = \"styles/dark.json\"\n");
    let base = std::path::Path::new("/etc/planisphere");
    let overrides =
        Overrides { database_url: Some("postgres://from-env/gis".into()), ..Overrides::default() };
    let config = Config::build(&raw, overrides, Some(base)).expect("valid");
    assert_eq!(config.database.url, "postgres://from-env/gis");
    assert_eq!(
        config.wms.style.as_deref(),
        Some(std::path::Path::new("/etc/planisphere/styles/dark.json"))
    );

    let absolute = format!("{VALID}\n[wms]\nstyle = \"/srv/style.json\"\n");
    let config = Config::build(&absolute, Overrides::default(), Some(base)).expect("valid");
    assert_eq!(config.wms.style.as_deref(), Some(std::path::Path::new("/srv/style.json")));
    assert_eq!(config.database.url, "postgres://localhost/gis", "file value without env override");
}

#[test]
fn env_public_url_overrides_the_file_and_is_validated() {
    let raw = format!("public_url = \"https://file.example\"\n{VALID}");
    let env = |url: &str| Overrides { public_url: Some(url.into()), ..Overrides::default() };
    let config = Config::build(&raw, env("https://maps.example/tiles-root"), None).expect("valid");
    assert_eq!(config.public_url.as_deref(), Some("https://maps.example/tiles-root"));
    let config = Config::build(&raw, Overrides::default(), None).expect("valid");
    assert_eq!(config.public_url.as_deref(), Some("https://file.example"));
    assert_matches!(
        Config::build(&raw, env("maps.example"), None),
        Err(ConfigError::Invalid("public_url must start with http:// or https://"))
    );
}

#[test]
fn env_geocoder_countries_override_the_file_and_are_validated() {
    let env =
        |list: &str| Overrides { geocoder_countries: Some(list.into()), ..Overrides::default() };

    let config = Config::build(VALID, env(" fr, de ,,"), None).expect("valid");
    assert_eq!(config.geocoder.expect("section created").countries, ["FR", "DE"]);

    let raw = format!("{VALID}\n[geocoder]\ncountries = [\"LU\"]\nschema = \"geo\"\n");
    let geocoder = Config::build(&raw, env("PT"), None).expect("valid").geocoder.expect("section");
    assert_eq!(
        (geocoder.countries.as_slice(), geocoder.schema.as_str()),
        (["PT".to_owned()].as_slice(), "geo")
    );
    let file =
        Config::build(&raw, Overrides::default(), None).expect("valid").geocoder.expect("section");
    assert_eq!(file.countries, ["LU"], "file value without env override");

    assert_matches!(Config::build(VALID, env("FRA"), None), Err(ConfigError::Invalid(_)));
}

#[test]
fn issuers_take_exactly_one_key_source() {
    let issuer = |keys: &str| format!("{VALID}\n[[auth.issuers]]\niss = \"app\"\n{keys}\n");
    let url = issuer("jwks_url = \"https://app.example/jwks.json\"");
    let config = Config::parse(&url).expect("url issuer");
    assert_eq!(config.auth.issuers[0].jwks_refresh_secs, 300);
    for keys in [
        "",
        "jwks_url = \"https://a/j\"\njwks_file = \"j.json\"",
        "jwks_url = \"https://a/j\"\npublic_key = \"k.pem\"\nalgorithm = \"EdDSA\"",
        "jwks_url = \"https://a/j\"\njwks_refresh_secs = 0",
    ] {
        assert_matches!(Config::parse(&issuer(keys)), Err(ConfigError::Invalid(_)), "{keys}");
    }
}

#[test]
fn iam_auth_needs_tls() {
    let with = |url: &str| {
        format!(
            "listen = \"127.0.0.1:1\"\n[database]\nurl = \"{url}\"\niam_auth = true\nregion = \"eu-west-1\"\n"
        )
    };
    for url in
        ["postgres://reader@db.example/gis", "postgres://reader@db.example/gis?sslmode=prefer"]
    {
        assert_matches!(Config::parse(&with(url)), Err(ConfigError::Invalid(_)), "{url}");
    }
    let config = Config::parse(&with("postgres://reader@db.example/gis?sslmode=verify-full"))
        .expect("valid");
    assert!(config.database.iam_auth);
    assert_eq!(config.database.region.as_deref(), Some("eu-west-1"));
}

#[test]
fn geocoder_is_optional_and_has_defaults() {
    assert!(Config::parse(VALID).expect("valid").geocoder.is_none());
    let config =
        Config::parse(&format!("{VALID}\n[geocoder]\ncountries = [\"lu\", \"LU\", \" be \"]\n"))
            .expect("valid");
    let geocoder = config.geocoder.expect("section");
    assert_eq!(geocoder.countries, ["LU", "BE"], "upper-cased, trimmed, de-duplicated in order");
    assert_eq!(geocoder.schema, "planisphere_geocoder");
    assert_eq!(geocoder.index_url, "https://download.geofabrik.de/index-v1-nogeom.json");
    assert!(geocoder.data_dir.is_none());
    assert!(geocoder.data_dir().ends_with("planisphere/geocoder"));
}

#[test]
fn geocoder_data_dir_resolves_beside_config() {
    let raw = format!(
        "{VALID}\n[geocoder]\ncountries = [\"PF\"]\nschema = \"geo\"\ndata_dir = \"osm\"\n\
         [geocoder.extracts]\npf = \"polynesie-francaise\"\n"
    );
    let base = std::path::Path::new("/var/lib/planisphere");
    let geocoder =
        Config::build(&raw, Overrides::default(), Some(base)).expect("valid").geocoder.unwrap();
    assert_eq!(geocoder.data_dir(), std::path::Path::new("/var/lib/planisphere/osm"));
    assert_eq!(geocoder.schema, "geo");
    assert_eq!(geocoder.extracts.get("PF").map(String::as_str), Some("polynesie-francaise"));
}

#[test]
fn geocoder_rejects_invalid_values() {
    for section in [
        "countries = [\"LUX\"]",
        "countries = [\"L1\"]",
        "countries = [\"\"]",
        "countries = [\"LU\"]\nschema = \"Geo\"",
        "countries = [\"LU\"]\nschema = \"geo; drop table x\"",
        "countries = [\"LU\"]\nschema = \"\"",
        "countries = [\"LU\"]\nindex_url = \"ftp://mirror.example/index.json\"",
        "countries = [\"LU\"]\n[geocoder.extracts]\nBE = \"belgium\"",
    ] {
        let raw = format!("{VALID}\n[geocoder]\n{section}\n");
        assert_matches!(Config::parse(&raw), Err(ConfigError::Invalid(_)), "{section}");
    }
    let unknown = format!("{VALID}\n[geocoder]\ncountry = [\"LU\"]\n");
    assert_matches!(Config::parse(&unknown), Err(ConfigError::Parse(_)));
}
