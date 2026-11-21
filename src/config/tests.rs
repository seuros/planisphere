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

#[test]
fn worker_is_optional_and_has_defaults() {
    let config = Config::parse(VALID).expect("valid");
    let worker = &config.worker;
    assert_eq!(worker.database_url, None);
    assert_eq!((worker.queue.as_str(), worker.owner.as_str()), ("planisphere", "planisphere"));
    assert!(worker.migrate && worker.maintenance);
    assert_eq!((worker.pool_size, worker.shutdown_grace_secs), (4, 20));
    let sync = &worker.geocoder_sync;
    assert_eq!((sync.cron.as_str(), sync.timezone.as_str()), ("20 4 * * *", "UTC"));
    assert!(u64::from(sync.expire_seconds) > sync.job_timeout_secs, "stampeded's rule");
    assert_eq!((sync.job_timeout_secs, sync.expire_seconds), (21_600, 28_800));
    assert_eq!((sync.max_attempts, sync.max_interruptions), (3, 1));
    assert_eq!(worker.jobs_database_url(&config.database).ok(), Some("postgres://localhost/gis"));
}

#[test]
fn worker_section_parses() {
    let raw = format!(
        "{VALID}\n[worker]\ndatabase_url = \"postgres://jobs/stampeded\"\nqueue = \"maps\"\n\
         owner = \"tiles-eu\"\nmigrate = false\nmaintenance = false\npool_size = 2\n\
         shutdown_grace_secs = 0\n[worker.geocoder_sync]\ncron = \"0 2 * * 0\"\n\
         timezone = \"Europe/Paris\"\njob_timeout_secs = 60\nexpire_seconds = 61\n\
         max_attempts = 1\nmax_interruptions = 0\n"
    );
    let config = Config::parse(&raw).expect("valid");
    let worker = &config.worker;
    assert_eq!(worker.jobs_database_url(&config.database).ok(), Some("postgres://jobs/stampeded"));
    assert_eq!((worker.queue.as_str(), worker.owner.as_str()), ("maps", "tiles-eu"));
    assert!(!worker.migrate && !worker.maintenance);
    assert_eq!(worker.geocoder_sync.cron, "0 2 * * 0");
    assert_eq!(worker.geocoder_sync.max_interruptions, 0);
}

#[test]
fn env_worker_database_url_overrides_the_file() {
    let env =
        |url: &str| Overrides { worker_database_url: Some(url.into()), ..Overrides::default() };
    let config = Config::build(VALID, env("postgres://from-env/jobs"), None).expect("valid");
    assert_eq!(config.worker.database_url.as_deref(), Some("postgres://from-env/jobs"));

    let raw =
        format!("{VALID}\n[worker]\ndatabase_url = \"postgres://file/jobs\"\nqueue = \"q\"\n");
    let config = Config::build(&raw, env("postgres://from-env/jobs"), None).expect("valid");
    assert_eq!(config.worker.database_url.as_deref(), Some("postgres://from-env/jobs"));
    assert_eq!(config.worker.queue, "q", "the rest of the section is kept");
    let file = Config::build(&raw, Overrides::default(), None).expect("valid");
    assert_eq!(file.worker.database_url.as_deref(), Some("postgres://file/jobs"));
}

#[test]
fn worker_needs_its_own_url_beside_iam_auth() {
    let iam = "listen = \"127.0.0.1:1\"\n[database]\n\
               url = \"postgres://reader@db.example/gis?sslmode=verify-full\"\niam_auth = true\n";
    let config = Config::parse(iam).expect("serve does not need a worker url");
    assert_matches!(
        config.worker.jobs_database_url(&config.database),
        Err(ConfigError::Invalid(_))
    );
    let config = Config::parse(&format!("{iam}[worker]\ndatabase_url = \"postgres://jobs/s\"\n"))
        .expect("valid");
    assert_eq!(config.worker.jobs_database_url(&config.database).ok(), Some("postgres://jobs/s"));
}

#[test]
fn worker_rejects_invalid_values() {
    for section in [
        "database_url = \" \"",
        "queue = \"\"",
        "owner = \" \"",
        "pool_size = 0",
        "[worker.geocoder_sync]\ncron = \"every day\"",
        "[worker.geocoder_sync]\ncron = \"0 3 * *\"",
        "[worker.geocoder_sync]\ntimezone = \"\"",
        "[worker.geocoder_sync]\njob_timeout_secs = 0",
        "[worker.geocoder_sync]\njob_timeout_secs = 3600\nexpire_seconds = 3600",
        "[worker.geocoder_sync]\nexpire_seconds = 3000000000",
        "[worker.geocoder_sync]\nmax_attempts = 0",
        "[worker.geocoder_sync]\nmax_attempts = 40000",
        "[worker.geocoder_sync]\nmax_interruptions = 40000",
    ] {
        let raw = format!("{VALID}\n[worker]\n{section}\n");
        assert_matches!(Config::parse(&raw), Err(ConfigError::Invalid(_)), "{section}");
    }
    let unknown = format!("{VALID}\n[worker]\nqueues = [\"a\"]\n");
    assert_matches!(Config::parse(&unknown), Err(ConfigError::Parse(_)));
}

#[test]
fn worker_vitals_are_off_unless_configured() {
    let config = Config::parse(VALID).expect("valid");
    assert_eq!(config.worker.vitals, None);
    assert_eq!(config.worker.download_reserve(), DOWNLOAD_MARGIN);
}

#[test]
fn an_empty_vitals_section_watches_the_disk_with_defaults() {
    let config = Config::parse(&format!("{VALID}\n[worker.vitals]\n")).expect("valid");
    let vitals = config.worker.vitals.as_ref().expect("section present");
    assert_eq!(vitals, &VitalsSettings::default());
    assert_eq!(vitals.min_free, vitals::DEFAULT_MIN_FREE);
    assert_eq!(vitals.min_free, stampeded::FreeSpace::Bytes(2 << 30));
    assert_eq!(vitals.resume_free, None);
    assert!(!vitals.thermal_pressure, "off on servers unless asked for");
    assert_eq!((vitals.headroom_secs, vitals.probe_interval_secs), (120, 15));
    assert_eq!(config.worker.download_reserve(), vitals::DEFAULT_MIN_FREE);
}

#[test]
fn worker_vitals_section_parses() {
    let raw = format!(
        "{VALID}\n[worker.vitals]\nmin_free = \"10%\"\nresume_free = \"15 %\"\n\
         thermal_pressure = true\nheadroom_secs = 300\nprobe_interval_secs = 5\n"
    );
    let config = Config::parse(&raw).expect("valid");
    let vitals = config.worker.vitals.as_ref().expect("section");
    assert_eq!(vitals.min_free, stampeded::FreeSpace::Percent(10.0));
    assert_eq!(vitals.resume_free, Some(stampeded::FreeSpace::Percent(15.0)));
    assert!(vitals.thermal_pressure);
    assert_eq!((vitals.headroom_secs, vitals.probe_interval_secs), (300, 5));
    assert_eq!(config.worker.download_reserve(), stampeded::FreeSpace::Percent(10.0));

    let bytes =
        format!("{VALID}\n[worker.vitals]\nmin_free = 5000000000\nresume_free = \"8GiB\"\n");
    let vitals = Config::parse(&bytes).expect("valid").worker.vitals.expect("section");
    assert_eq!(vitals.min_free, stampeded::FreeSpace::Bytes(5_000_000_000));
    assert_eq!(vitals.resume_free, Some(stampeded::FreeSpace::Bytes(8 << 30)));
}

#[test]
fn free_space_amounts() {
    use stampeded::FreeSpace::{Bytes, Percent};
    for (text, expected) in [
        ("1048576", Bytes(1 << 20)),
        ("2GiB", Bytes(2 << 30)),
        ("2 gib", Bytes(2 << 30)),
        ("1.5 GiB", Bytes(3 << 29)),
        ("500 MB", Bytes(500_000_000)),
        ("3kb", Bytes(3_000)),
        ("1TiB", Bytes(1 << 40)),
        ("7 B", Bytes(7)),
        ("10%", Percent(10.0)),
        (" 2.5 % ", Percent(2.5)),
        ("0%", Percent(0.0)),
    ] {
        assert_eq!(vitals::parse_free_space(text), Some(expected), "{text}");
    }
    for bad in ["", "%", "lots", "2 GiBs", "-1GiB", "101%", "-5%", "NaN%", "99999999TiB", "1e3"] {
        assert_eq!(vitals::parse_free_space(bad), None, "{bad}");
    }
}

#[test]
fn worker_vitals_reject_invalid_values() {
    for section in [
        "min_free = \"lots\"",
        "min_free = -1",
        "min_free = \"120%\"",
        "min_free = true",
        "resume_free = \"200%\"",
        "probe_interval_secs = -1",
        "unknown = 1",
    ] {
        let raw = format!("{VALID}\n[worker.vitals]\n{section}\n");
        assert_matches!(Config::parse(&raw), Err(ConfigError::Parse(_)), "{section}");
    }
    for section in [
        "probe_interval_secs = 0",
        "min_free = \"4GiB\"\nresume_free = \"2GiB\"",
        "min_free = \"20%\"\nresume_free = \"10%\"",
    ] {
        let raw = format!("{VALID}\n[worker.vitals]\n{section}\n");
        assert_matches!(Config::parse(&raw), Err(ConfigError::Invalid(_)), "{section}");
    }
}

#[test]
fn worker_vitals_map_onto_stampeded() {
    let raw = format!(
        "{VALID}\n[worker.vitals]\nmin_free = \"2GiB\"\nresume_free = \"4GiB\"\n\
         headroom_secs = 60\nprobe_interval_secs = 10\n"
    );
    let settings = Config::parse(&raw).expect("valid").worker.vitals.expect("section");
    let dir = std::path::Path::new("/var/lib/planisphere/geocoder");
    let mapped = settings.to_stampeded(Some(dir));
    let [disk] = mapped.disks.as_slice() else { panic!("one disk: {mapped:?}") };
    assert_eq!(disk.path, dir);
    assert_eq!(disk.min_free, stampeded::FreeSpace::Bytes(2 << 30));
    assert_eq!(disk.resume_free, Some(stampeded::FreeSpace::Bytes(4 << 30)));
    assert!(!mapped.thermal_pressure);
    assert_eq!(mapped.headroom_for, std::time::Duration::from_mins(1));
    assert_eq!(mapped.probe_interval, std::time::Duration::from_secs(10));
    mapped.validate().expect("stampeded accepts it");

    // No geocoder, no data_dir: only thermal pressure, when asked for.
    let thermal = VitalsSettings { thermal_pressure: true, ..VitalsSettings::default() };
    let mapped = thermal.to_stampeded(None);
    assert!(mapped.disks.is_empty() && mapped.thermal_pressure && mapped.is_enabled());
    assert!(!VitalsSettings::default().to_stampeded(None).is_enabled(), "watches nothing");
}
