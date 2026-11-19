use std::net::Ipv4Addr;

use super::*;

const A: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
const B: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));

#[test]
fn builds_limiter_from_config() {
    let disabled = RateLimitConfig { requests_per_sec: 0.0, ..RateLimitConfig::default() };
    assert!(RateLimitLayer::from_config(&disabled, Arc::default()).is_none());

    let config = RateLimitConfig { requests_per_sec: 10.0, burst: 3, trust_x_forwarded_for: false };
    let layer = RateLimitLayer::from_config(&config, Arc::default()).expect("enabled");
    let gcra = &layer.limiter.gcra;
    let admitted = (0..5).filter(|_| gcra.check(&A, Duration::ZERO).is_ok()).count();
    assert_eq!(admitted, 3, "burst of 3 back-to-back");
    assert_eq!(gcra.retry_after(&A, Duration::ZERO), Duration::from_millis(100));
    assert!(gcra.check(&A, Duration::from_millis(100)).is_ok(), "one more after one interval");
}

#[test]
fn unexpressible_rates_limit_nothing() {
    for per_second in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e10] {
        assert!(policy(per_second, 1).is_none(), "{per_second}");
    }
    let no_burst = policy(4.0, 0).expect("4/s");
    assert_eq!(no_burst, policy(4.0, 1).expect("4/s"), "0 and 1 both mean no burst");
    assert_eq!(no_burst.delay_tolerance(), Duration::ZERO);
}

#[test]
fn resolves_client_ip() {
    let peer = Some(A);
    let mut headers = HeaderMap::new();
    assert_eq!(client_ip(&headers, peer, true), Some(A));
    headers.insert("x-forwarded-for", "10.0.0.2, 192.168.1.1".parse().unwrap());
    assert_eq!(client_ip(&headers, peer, false), Some(A), "untrusted header ignored");
    assert_eq!(client_ip(&headers, peer, true), Some(B));
    headers.insert("x-forwarded-for", "garbage".parse().unwrap());
    assert_eq!(client_ip(&headers, peer, true), Some(A), "unparsable header falls back to peer");
    assert_eq!(client_ip(&HeaderMap::new(), None, true), None);
}
