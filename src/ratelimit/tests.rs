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
    let admitted = (0..5).filter(|_| layer.limiter.check_at(&A, 0.0).allowed).count();
    assert_eq!(admitted, 3, "burst of 3 back-to-back");
    assert!(layer.limiter.check_at(&A, 0.1).allowed, "one more after one emission interval");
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
