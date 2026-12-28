use metrics_query::{
    QueryError, decode_plan, decode_track, encode_plan, hash_plan, hostile_case, matches_plan,
    name_plan, parse, parse_bytes, query_cases,
};

const GRANT: &str = "cdn/p1";

fn encoded(query: &str) -> Vec<u8> {
    encode_plan(parse(query, GRANT).expect("query parses")).expect("canonical bytes")
}

#[test]
fn canonicalization_deduplicates_equivalent_pipeline_orderings() {
    let first = "metrics('cdn/p1/**') | where region == 'eu' | where name == 'egress_bytes' | sum by (protocol, region) | every 1s";
    let second = "metrics('cdn/p1/**') | where name == 'egress_bytes' | where region == 'eu' | sum by (region, protocol) | every 1s";
    assert_eq!(encoded(first), encoded(second));

    let hash = hash_plan(parse(first, GRANT).expect("query parses")).expect("canonical hash");
    let other_hash =
        hash_plan(parse(second, GRANT).expect("query parses")).expect("canonical hash");
    assert_eq!(hash, other_hash);

    let track = name_plan(parse(first, GRANT).expect("query parses")).expect("track name");
    assert!(track.starts_with("cdn/p1/.metrics/q/"));
    assert!(track.len() <= 1024);
    let decoded = decode_track(&track, GRANT).expect("track decodes");
    assert_eq!(encode_plan(decoded).expect("decoded bytes"), encoded(first));
    let bytes = encoded(first);
    assert_eq!(
        encode_plan(decode_plan(&bytes, GRANT).expect("bytes decode")).expect("decoded bytes"),
        bytes
    );
}

#[test]
fn all_standard_views_fit_the_same_ast() {
    let queries = [
        "metrics('cdn/p1/**') | where name == 'totals' | sum",
        "metrics('cdn/p1/**') | where name == 'regions' | sum by (region)",
        "metrics('cdn/p1/**') | where name == 'protocols' | sum by (protocol)",
        "metrics('cdn/p1/**') | where name == 'country' | sum by (country)",
        "metrics('cdn/p1/**') | where name == 'top/key' | topk(10, value)",
        "metrics('cdn/p1/**') | where name == 'broadcast/rel' | sum by (broadcast, rel)",
        "metrics('cdn/p1/**') | where name == 'group/prefix' | sum by (prefix(2))",
        "metrics('cdn/p1/**') | where name == 'sessions' | count_distinct(session)",
        "metrics('cdn/p1/**') | where name == 'outcomes' | sum by (outcome)",
    ];
    for query in queries {
        assert!(!encoded(query).is_empty(), "{query}");
    }
}

#[test]
fn scope_authorization_and_overflow_queries_are_explicit() {
    let unauthorized = parse("metrics('cdn/p2/**') | sum", GRANT);
    assert!(matches!(unauthorized, Err(QueryError::Unauthorized)));
    assert!(parse("metrics('overflow(cdn/p1/live)') | sum", GRANT).is_ok());
    assert!(parse("metrics('cdn/p1/*') | sum", GRANT).is_ok());
    assert!(parse("metrics('cdn/p1/**') | delta(10s) | stale 1m", GRANT).is_ok());
    assert!(parse("metrics('cdn/p1/**') | raw | sum", GRANT).is_ok());
    assert!(parse("metrics('cdn/p1/**') | sum | topk(10, value)", GRANT).is_err());
    assert!(
        parse(
            "metrics('cdn/p1/**') | where protocol ~ 'quic|webrtc' | sum",
            GRANT
        )
        .is_ok()
    );
    assert!(
        parse(
            "metrics('cdn/p1/**') | where city == 'Cote d''Ivoire' | sum",
            GRANT
        )
        .is_ok()
    );
    assert!(
        parse(
            "metrics('cdn/p1/**') | where name != 'debug_bytes' | sum",
            GRANT
        )
        .is_err()
    );
    assert!(parse("metrics('cdn/p1/**') | quantile(0.9999)", GRANT).is_ok());
    let direct = parse("metrics('cdn/p1/*') | sum", GRANT).expect("direct selector");
    assert!(matches_plan(direct, "cdn/p1", true));
    let escaped = parse("metrics('cdn/p1/room\\\\/a/*') | sum", GRANT).expect("escaped scope");
    assert!(matches_plan(escaped, "cdn/p1/room\\\\/a/child", false));
    assert!(matches!(
        parse(
            "metrics('cdn/p1/**') | where region == 'eu' | where region == 'eu'",
            GRANT
        ),
        Err(QueryError::NonCanonical)
    ));
}

#[test]
fn hostile_bytes_fail_loudly_and_stay_bounded() {
    assert!(matches!(
        parse_bytes(&[0xff, 0xfe], GRANT),
        Err(QueryError::InvalidUtf8)
    ));
    assert!(matches!(
        parse_bytes(&vec![b'x'; 16 * 1024 + 1], GRANT),
        Err(QueryError::Limit)
    ));
    let inputs: &[&[u8]] = &[b"", b"metrics('cdn/p1/**') | topk(0, value)", &[0xff, 0x00]];
    for input in inputs {
        let _ = hostile_case(input);
    }
    assert_eq!(query_cases(&[]), 0);
    let mut deep = String::from("metrics('cdn/p1')");
    for _ in 0..64 {
        deep.push_str(" | sum");
    }
    assert!(matches!(parse(&deep, GRANT), Err(QueryError::Limit)));
}
