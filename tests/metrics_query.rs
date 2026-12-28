use metrics_query::{
    QueryError, canonical_round_trip, decode_plan, decode_track, encode_plan, hash_plan,
    hostile_case, matches_plan, name_plan, parse, parse_bytes, query_cases,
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
        "metrics('cdn/p1/**') | where name == 'egress_bytes' | sum",
        "metrics('cdn/p1/**') | where name == 'egress_bytes' | sum by (region)",
        "metrics('cdn/p1/**') | where name == 'egress_bytes' | sum by (protocol)",
        "metrics('cdn/p1/**') | where name == 'egress_bytes' | sum by (country)",
        "metrics('cdn/p1/**') | where name == 'egress_bytes' | topk(10, value) by (country)",
        "metrics('cdn/p1/broadcast/webrtc') | where name == 'egress_bytes' | sum",
        "metrics('cdn/p1/**') | where name == 'egress_bytes' | sum by (prefix(2))",
        "metrics('cdn/p1/**') | where name == 'session' | count_distinct(session)",
        "metrics('cdn/p1/**') | where name == 'egress_bytes' | sum by (outcome)",
    ];
    let vectors: Vec<&str> = include_str!("metrics_query_vectors.txt").lines().collect();
    assert_eq!(vectors.len(), queries.len());
    for (query, vector) in queries.into_iter().zip(vectors) {
        assert_eq!(hex(&encoded(query)), vector, "{query}");
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::new();
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    output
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
    for query in [
        "metrics('cdn/p1/**') | where path ~ '*' | sum",
        "metrics('cdn/p1/**') | where path ~ 'a|*' | sum",
        "metrics('cdn/p1/**') | where path ~ '[(])' | sum",
        "metrics('cdn/p1/**') | where path ~ 'foo\\' | sum",
    ] {
        assert!(parse(query, GRANT).is_err(), "{query}");
    }
    assert!(
        parse(
            "metrics('cdn/p1/**') | where path ~ 'foo\\(bar' | sum",
            GRANT
        )
        .is_ok()
    );
    assert!(parse("metrics('cdn/p1/**') | where path ~ '[(]' | sum", GRANT).is_ok());
    assert!(parse("metrics('cdn/p1/**') | where path ~ 'foo.*' | sum", GRANT).is_ok());
    assert!(parse("metrics('cdn/p1/**') | where path ~ '[0-9]+' | sum", GRANT).is_ok());
    assert!(parse("metrics('cdn/p1/**') | where path ~ '(a+)' | sum", GRANT).is_ok());
    assert!(parse("metrics('cdn/p1/**') | where path ~ 'a+|b' | sum", GRANT).is_ok());
    assert!(parse("metrics('cdn/p1/**') | where path ~ 'a**' | sum", GRANT).is_err());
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
    assert!(matches_plan(&direct, GRANT, "cdn/p1", true));
    assert!(!matches_plan(&direct, GRANT, "cdn/p1/room", true));
    let escaped = parse("metrics('cdn/p1/*') | sum", GRANT).expect("escaped scope");
    assert!(matches_plan(&escaped, GRANT, "cdn/p1/room\\/a", false));
    assert!(matches!(
        parse(
            "metrics('cdn/p1/**') | where region == 'eu' | where region == 'eu'",
            GRANT
        ),
        Err(QueryError::NonCanonical)
    ));

    let bytes = encoded("metrics('cdn/p1/**') | sum");
    assert_eq!(
        canonical_round_trip(&bytes, GRANT).expect("canonical round trip"),
        bytes
    );

    let valid = encoded("metrics('cdn/p1/**') | rate(1s) | sum");
    let marker = valid
        .windows(3)
        .position(|it| it == [1, 232, 7])
        .expect("rate marker");
    let mut zero = valid.clone();
    zero[marker + 1] = 0;
    zero.remove(marker + 2);
    assert!(matches!(
        decode_plan(&zero, GRANT),
        Err(QueryError::Invalid)
    ));
    let mut huge = valid.clone();
    huge.splice(
        marker + 1..marker + 3,
        [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01],
    );
    assert!(matches!(
        decode_plan(&huge, GRANT),
        Err(QueryError::Invalid)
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
