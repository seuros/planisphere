use std::sync::atomic::AtomicUsize;

use serde_json::{Map, json};

use super::*;

fn cache() -> TileCache {
    TileCache::new(&TilesConfig { cache_max_mb: 8, ..TilesConfig::default() })
}

fn claims(tenant: &str, role: &str) -> Claims {
    let mut map = Map::new();
    map.insert("tenant".into(), json!(tenant));
    map.insert("role".into(), json!(role));
    map.insert("exp".into(), json!(1));
    Claims::trusted(&map)
}

/// Fetches through the cache with a counting loader that returns `body`.
async fn fetch(
    cache: &TileCache,
    layer: &str,
    who: Option<&Claims>,
    calls: &AtomicUsize,
    body: &'static str,
) -> Bytes {
    let none = BTreeMap::new();
    cache
        .get_or_fetch(layer, (0, 0, 0), &none, who, async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(Bytes::from_static(body.as_bytes()))
        })
        .await
        .expect("loader succeeds")
}

#[tokio::test]
async fn caches_per_layer_and_claims_scope() {
    let cache = cache();
    let calls = AtomicUsize::new(0);
    let (acme, acme_viewer, globex) =
        (claims("acme", "admin"), claims("acme", "viewer"), claims("globex", "admin"));
    for _ in 0..3 {
        assert_eq!(fetch(&cache, "depots", Some(&acme), &calls, "a").await, "a");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "second and third requests are hits");
    fetch(&cache, "depots", Some(&acme_viewer), &calls, "v").await;
    fetch(&cache, "depots", Some(&globex), &calls, "g").await;
    fetch(&cache, "depots", None, &calls, "anon").await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        4,
        "another role, tenant or no token is another entry"
    );
    assert_eq!(
        (cache.stats.hits.load(Ordering::SeqCst), cache.stats.misses.load(Ordering::SeqCst)),
        (2, 4)
    );

    let mut later = acme.clone();
    later.expires_at = Some(999);
    assert_eq!(later.scope, acme.scope, "exp does not split the cache");
}

#[tokio::test]
async fn invalidates_by_tenant_and_layer() {
    let cache = cache();
    let calls = AtomicUsize::new(0);
    let (acme, globex) = (claims("acme", "admin"), claims("globex", "admin"));
    for who in [Some(&acme), Some(&globex), None] {
        fetch(&cache, "depots", who, &calls, "x").await;
    }
    fetch(&cache, "cities", None, &calls, "x").await;
    calls.store(0, Ordering::SeqCst);

    cache.invalidate("depots", Some("acme"));
    for who in [Some(&acme), Some(&globex), None] {
        fetch(&cache, "depots", who, &calls, "x").await;
    }
    fetch(&cache, "cities", None, &calls, "x").await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "acme's and the no-tenant entry refetch; globex and cities stay cached"
    );

    calls.store(0, Ordering::SeqCst);
    cache.invalidate("depots", None);
    for who in [Some(&acme), Some(&globex), None] {
        fetch(&cache, "depots", who, &calls, "x").await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3, "an untargeted change refetches every tenant");

    calls.store(0, Ordering::SeqCst);
    cache.invalidate_all();
    fetch(&cache, "cities", None, &calls, "x").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "reload drops everything");
}

#[tokio::test]
async fn a_fetch_racing_an_invalidation_is_never_served() {
    let cache = Arc::new(cache());
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let slow = {
        let cache = cache.clone();
        tokio::spawn(async move {
            let none = BTreeMap::new();
            cache
                .get_or_fetch("depots", (0, 0, 0), &none, None, async {
                    started_tx.send(()).expect("test alive");
                    release_rx.await.expect("released");
                    Ok(Bytes::from_static(b"stale"))
                })
                .await
        })
    };
    started_rx.await.expect("loader started");
    cache.invalidate("depots", None); // the change commits while the old query runs
    release_tx.send(()).expect("loader waiting");
    assert_eq!(
        slow.await.unwrap().unwrap(),
        "stale",
        "the in-flight request still gets its answer"
    );

    let calls = AtomicUsize::new(0);
    assert_eq!(
        fetch(&cache, "depots", None, &calls, "fresh").await,
        "fresh",
        "but nobody is served it later"
    );
}

#[tokio::test]
async fn concurrent_misses_share_one_query() {
    let cache = Arc::new(cache());
    let calls = Arc::new(AtomicUsize::new(0));
    // Spawn all 20 before awaiting any, so their misses overlap.
    let requests: Vec<_> = (0..20)
        .map(|_| {
            let (cache, calls) = (cache.clone(), calls.clone());
            tokio::spawn(async move {
                let none = BTreeMap::new();
                cache
                    .get_or_fetch("hexbins", (0, 0, 0), &none, None, async {
                        calls.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        Ok(Bytes::from_static(b"tile"))
                    })
                    .await
            })
        })
        .collect();
    for request in requests {
        assert_eq!(request.await.unwrap().unwrap(), "tile");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn shares_failures_with_their_status() {
    let cache = cache();
    let none = BTreeMap::new();
    let error = cache
        .get_or_fetch("depots", (0, 0, 0), &none, None, async {
            Err(AppError::Unavailable { reason: "circuit open", retry_after_secs: 7 })
        })
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::Unavailable { retry_after_secs: 7, .. }));
    let calls = AtomicUsize::new(0);
    fetch(&cache, "depots", None, &calls, "ok").await;
    assert_eq!(calls.load(Ordering::SeqCst), 1, "failures are not cached");
}

#[tokio::test]
async fn disabled_cache_always_fetches() {
    let cache = TileCache::new(&TilesConfig { cache_max_mb: 0, ..TilesConfig::default() });
    let calls = AtomicUsize::new(0);
    fetch(&cache, "depots", None, &calls, "x").await;
    fetch(&cache, "depots", None, &calls, "x").await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(!cache.enabled());
}
