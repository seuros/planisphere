use std::assert_matches;

use super::*;

#[test]
fn accepts_supported_versions() {
    const CASES: &[(i32, &str)] =
        &[(180_006, "3.6.0"), (180_006, "3.6.4"), (190_000, "3.7.0rc2"), (180_000, "4.0.0dev")];
    for (server, postgis) in CASES {
        assert_eq!(
            check_versions(*server, Some(postgis)).ok().as_deref(),
            Some(*postgis),
            "server {server}, postgis {postgis}"
        );
    }
}

#[test]
fn rejects_unsupported_versions() {
    assert_matches!(check_versions(170_011, Some("3.6.0")), Err(DbError::PostgresTooOld(170_011)));
    assert_matches!(check_versions(180_006, None), Err(DbError::NoPostgis));
    for postgis in ["3.5.3", "2.5.0", "garbage", "3"] {
        assert_matches!(
            check_versions(180_006, Some(postgis)),
            Err(DbError::PostgisTooOld(_)),
            "postgis {postgis}"
        );
    }
}

#[test]
fn classifies_sqlstates() {
    const TRIPS: &[&str] =
        &["08006", "08001", "53300", "53100", "58030", "57P01", "57P02", "57P03"];
    const IGNORED: &[&str] = &["57014", "22023", "42883", "42P01", "XX000", "40001"];
    for code in TRIPS {
        assert!(sqlstate_trips(code), "{code} should trip");
    }
    for code in IGNORED {
        assert!(!sqlstate_trips(code), "{code} should not trip");
    }
}

#[test]
fn classifies_pool_errors() {
    let saturated = DbError::Acquire(AcquireError::Saturated(4));
    assert!(!trips_breaker(&saturated) && overloaded(&saturated));
    let unreachable = DbError::Acquire(AcquireError::Connect(sqlx::Error::PoolTimedOut));
    assert!(trips_breaker(&unreachable) && overloaded(&unreachable));
    assert!(trips_breaker(&DbError::Acquire(AcquireError::Connect(sqlx::Error::PoolClosed))));
    let refused = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
    assert!(trips_breaker(&DbError::Acquire(AcquireError::Connect(refused.into()))));
    assert!(!trips_breaker(&DbError::NoPostgis));
}

#[test]
fn an_empty_lazy_pool_times_out_as_unreachable_not_saturated() {
    let pool = Pool::lazy(
        2,
        tls::parse("postgres://u@127.0.0.1:1/db?sslmode=disable").expect("url").options,
    );
    let error = pool.classify(sqlx::Error::PoolTimedOut);
    assert!(matches!(error, AcquireError::Connect(sqlx::Error::PoolTimedOut)), "{error:?}");
    assert_eq!(pool.status(), PoolState { max_size: 2, size: 0, available: 0, waiting: 0 });
}

#[test]
fn pools_carry_name_and_statement_timeout() {
    let config = DatabaseConfig {
        url: "postgres://u@db.example/gis?sslmode=disable&application_name=ignored".to_owned(),
        pool_size: 3,
        statement_timeout_ms: 1500,
        connect_attempts: 1,
        breaker: crate::config::BreakerConfig::default(),
        iam_auth: false,
        region: None,
    };
    let pool = lazy_pool(&config, false).expect("lazy pool");
    let options = pool.pg().connect_options();
    assert_eq!(options.get_application_name(), Some("planisphere"));
    assert_eq!(options.get_options(), Some("-c statement_timeout=1500"));
    assert_eq!(pool.status().max_size, 3);
    let none = DatabaseConfig { statement_timeout_ms: 0, ..config };
    assert_eq!(
        lazy_pool(&none, false).expect("lazy pool").pg().connect_options().get_options(),
        None
    );
}
