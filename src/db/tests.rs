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
    assert!(!trips_breaker(&DbError::Acquire(PoolError::Timeout(TimeoutType::Wait))));
    assert!(trips_breaker(&DbError::Acquire(PoolError::Timeout(TimeoutType::Create))));
    assert!(trips_breaker(&DbError::Acquire(PoolError::Closed)));
    assert!(!trips_breaker(&DbError::NoPostgis));
}
