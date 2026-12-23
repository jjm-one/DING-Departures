// SPDX-FileCopyrightText: 2026 DING Station Display contributors
// SPDX-License-Identifier: LGPL-3.0-only

use super::*;

#[test]
fn proxy_modes_validate_their_trusted_peers() {
    assert!(parse_proxy("direct", "").unwrap().peers.is_empty());
    assert_eq!(
        parse_proxy("cloudflare", "127.0.0.1").unwrap().header,
        "cf-connecting-ip"
    );
    assert_eq!(
        parse_proxy("forwarded", "::1").unwrap().header,
        "x-forwarded-for"
    );
    assert!(parse_proxy("cloudflare", "").is_err());
    assert!(parse_proxy("forwarded", "proxy.example").is_err());
    assert!(parse_proxy("unknown", "").is_err());
}

#[test]
fn cloudflare_address_is_accepted_only_from_configured_peer() {
    let proxy = Proxy {
        peers: vec!["127.0.0.1".parse().unwrap()],
        header: "cf-connecting-ip",
    };
    let trusted = "127.0.0.1:1234".parse::<SocketAddr>().unwrap();
    let other = "192.0.2.1:1234".parse::<SocketAddr>().unwrap();
    let visitor = "198.51.100.10".parse::<IpAddr>().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(proxy.header, HeaderValue::from_static("198.51.100.10"));
    headers.insert("x-forwarded-for", HeaderValue::from_static("192.0.2.9"));
    assert_eq!(client_address(&proxy, trusted, &headers), visitor);
    assert_eq!(client_address(&proxy, other, &headers), other.ip());
    headers.append(proxy.header, HeaderValue::from_static("198.51.100.11"));
    assert_eq!(client_address(&proxy, trusted, &headers), trusted.ip());
}

#[test]
fn cache_tracks_both_representations_and_expires_entries() {
    let mut cache = Cache::default();
    let now = Instant::now();
    let answer = Answer {
        at: now - Duration::from_secs(2),
        fetched_at: Utc::now(),
        plain: Bytes::from(vec![0; CACHE_BYTES / 3]),
        gzip: Bytes::from(vec![0; CACHE_BYTES / 4]),
        fresh_for: Duration::from_secs(60),
        keep_for: Duration::from_secs(600),
    };
    cache.insert("old".into(), answer.clone());
    cache.insert(
        "new".into(),
        Answer {
            at: now,
            ..answer.clone()
        },
    );
    assert!(!cache.entries.contains_key("old"));
    assert!(cache.entries.contains_key("new"));
    assert_eq!(cache.bytes, CACHE_BYTES / 3 + CACHE_BYTES / 4);
    cache.entries.get_mut("new").unwrap().keep_for = Duration::ZERO;
    cache.prune();
    assert!(cache.entries.is_empty());
    assert_eq!(cache.bytes, 0);
}

#[test]
fn cache_evicts_the_oldest_entry_at_the_entry_limit() {
    let mut cache = Cache::default();
    let now = Instant::now();
    let answer = |age: u64| Answer {
        at: now - Duration::from_secs(age),
        fetched_at: Utc::now(),
        plain: Bytes::from_static(b"{}"),
        gzip: Bytes::from_static(b"{}"),
        fresh_for: Duration::from_secs(60),
        keep_for: Duration::from_secs(600),
    };
    for index in 0..CACHE_ENTRIES {
        // Entry 0 is the oldest.
        cache.insert(index.to_string(), answer((CACHE_ENTRIES - index) as u64));
    }
    assert_eq!(cache.entries.len(), CACHE_ENTRIES);
    cache.insert("newest".into(), answer(0));
    assert_eq!(cache.entries.len(), CACHE_ENTRIES);
    assert!(!cache.entries.contains_key("0"));
    assert!(cache.entries.contains_key("1"));
    assert!(cache.entries.contains_key("newest"));
    assert_eq!(cache.bytes, CACHE_ENTRIES * 4);
}

#[test]
fn swu_without_live_data_pauses_and_recovers() {
    use ding_departures::monitor::State;
    let at = |minute: i64| {
        "2026-12-15T15:00:00Z".parse::<DateTime<Utc>>().unwrap()
            + chrono::TimeDelta::minutes(minute)
    };
    let empty = Ok(Bytes::from_static(
        br#"{"StopPassage":{"State":"no departures found"}}"#,
    ));
    let full = Ok(Bytes::from_static(
        br#"{"StopPassage":{"State":"ok","DepartureData":[{"RouteName":"2"}]}}"#,
    ));
    let mut sources = Sources::default();
    sources.record(Endpoint::Swu, &full, at(0));
    assert_eq!(sources.health.swu.state, State::Up);
    // Empty answers: a quiet stop for a while, then no live data.
    sources.record(Endpoint::Swu, &empty, at(1));
    sources.record(Endpoint::Swu, &empty, at(6));
    assert_eq!(sources.health.swu.state, State::Up);
    assert_eq!(sources.swu_pause(at(6)), None);
    sources.record(Endpoint::Swu, &empty, at(11));
    assert_eq!(sources.health.swu.state, State::NoLiveData);
    assert_eq!(sources.swu_pause(at(12)), Some(240));
    assert_eq!(sources.swu_pause(at(16)), None);
    // Departures again: up, no pause.
    sources.record(Endpoint::Swu, &full, at(16));
    assert_eq!(sources.health.swu.state, State::Up);
    assert_eq!(sources.health.swu.outages.len(), 1);
    // DING failures count for DING only.
    let failed: Result<Bytes, (String, Option<Duration>)> =
        Err(("DING request timed out".into(), None));
    for minute in 20..23 {
        sources.record(Endpoint::Departures, &failed, at(minute));
    }
    assert_eq!(sources.health.ding.state, State::Down);
    assert_eq!(sources.health.swu.state, State::Up);
}

#[test]
fn departure_ttl_grows_when_nothing_leaves_soon() {
    let ttl = |minutes: i64| departures_ttl(Some(chrono::TimeDelta::minutes(minutes))).as_secs();
    assert_eq!(ttl(0), 60);
    assert_eq!(ttl(19), 60);
    // Capped so the stop is asked again once its departure is 20 min away.
    assert_eq!(ttl(21), 60);
    assert_eq!(ttl(23), 2 * 60);
    assert_eq!(ttl(30), 2 * 60);
    assert_eq!(ttl(45), 5 * 60);
    assert_eq!(ttl(60), 5 * 60);
    assert_eq!(ttl(90), 15 * 60);
    assert_eq!(ttl(30 * 60), 15 * 60);
    assert_eq!(departures_ttl(None).as_secs(), 15 * 60);
}

#[test]
fn buckets_refill_over_time() {
    let start = Instant::now();
    let mut bucket = Bucket::full(2.0, start);
    assert!(bucket.take(2.0, 1.0, start));
    assert!(bucket.take(2.0, 1.0, start));
    assert!(!bucket.take(2.0, 1.0, start));
    assert!(bucket.take(2.0, 1.0, start + Duration::from_secs(1)));
    assert!(!bucket.take(2.0, 1.0, start + Duration::from_secs(1)));
}

#[test]
fn gzip_is_only_sent_when_accepted() {
    let mut headers = HeaderMap::new();
    assert!(!accepts_gzip(&headers));
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("br, gzip;q=0.8"),
    );
    assert!(accepts_gzip(&headers));
    headers.insert(
        header::ACCEPT_ENCODING,
        HeaderValue::from_static("gzip;q=0, br"),
    );
    assert!(!accepts_gzip(&headers));
}

#[test]
fn stop_ids_are_checked() {
    assert!(valid_stop("de:08421:1202"));
    for id in ["", "1202", "de:08421:1202&x=1", "de:08421:12 02", "../etc"] {
        assert!(!valid_stop(id), "{id}");
    }
}

#[test]
fn only_english_or_german_is_asked_for() {
    assert_eq!(language(Some("en")), Language::En);
    for lang in [None, Some("de"), Some("fr"), Some("en&x=1"), Some("")] {
        assert_eq!(language(lang), Language::De, "{lang:?}");
    }
}
