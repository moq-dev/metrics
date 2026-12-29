use metrics_query::{
    QueryError, canonical_round_trip, decode_plan, decode_track, encode_plan, hash_plan,
    hostile_case, labels_case, matches_plan, name_plan, parse, parse_bytes, query_cases,
};

const GRANT: &str = "cdn/p1";

fn encoded(query: &str) -> Vec<u8> {
    encode_plan(&parse(query, GRANT).expect("query parses")).expect("canonical bytes")
}

#[test]
fn v2_views_reuse_one_plan_and_round_trip_both_forms() {
    for line in include_str!("metrics_query_vectors.txt").lines() {
        let (vector, query) = line.split_once(' ').unwrap();
        let plan = parse(query, GRANT).unwrap();
        let bytes = encode_plan(&plan).unwrap();
        let hex = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex, vector, "{query}");
        let hash = hash_plan(&plan).unwrap();
        let track = name_plan(&plan).unwrap();
        assert!(track.len() <= 1024);
        let decoded = decode_track(&track, GRANT).unwrap();
        assert_eq!(encode_plan(&decoded).unwrap(), bytes);
        assert_eq!(hash_plan(&decoded).unwrap(), hash);
        assert_eq!(
            name_plan(&decode_plan(&bytes, GRANT).unwrap()).unwrap(),
            track
        );
        assert_eq!(canonical_round_trip(&bytes, GRANT).unwrap(), bytes);
        for end in 0..bytes.len() {
            assert!(
                decode_plan(&bytes[..end], GRANT).is_err(),
                "{query} at {end}"
            );
        }
    }
}

#[test]
fn ordering_spacing_and_units_normalize_without_conflating_signals() {
    let first = "metrics('cdn/p1/**') | where region in ('us','eu','us') | where name == 'bytes' | sum by (protocol, region) | rate(10s) | topk(10,value) | every 1s | stale 1d";
    let second = "metrics ( 'cdn/p1/**' )|where name=='bytes'|where region in('eu', 'us')|rate (10000ms)|sum\tby\n( region,protocol )|topk ( 10 , value )|every 1000ms|stale 24h";
    assert_eq!(encoded(first), encoded(second));
    assert_eq!(
        encoded(
            "metrics('cdn/p1')|where\u{a0}region\u{a0}=='eu'|sum\u{2003}by(region\u{a0}, country)"
        ),
        encoded("metrics('cdn/p1')|where region=='eu'|sum by(region,country)"),
    );
    assert_eq!(
        encoded("metrics('cdn/p1')|delta(1m)"),
        encoded("metrics('cdn/p1')|delta(60s)")
    );
    for (a, b) in [
        ("metrics('cdn/p1')", "metrics('cdn/p1')|where name=='*'"),
        ("metrics('cdn/p1')", "events('cdn/p1')"),
        ("events('cdn/p1')", "events('cdn/p1')|count"),
        ("events('cdn/p1')|count", "metrics('cdn/p1')|count"),
        (
            "metrics('cdn/p1')|sum|topk(1,name)",
            "metrics('cdn/p1')|avg|topk(1,name)",
        ),
    ] {
        assert_ne!(encoded(a), encoded(b));
    }
    for op in [
        "sum",
        "avg",
        "min",
        "max",
        "count",
        "count_distinct(session)",
        "quantile(0.9999)",
    ] {
        let query = format!("metrics('cdn/p1/**')|increase(7d)|{op} by(prefix(1))|topk(1000,name)");
        let bytes = encoded(&query);
        assert_eq!(canonical_round_trip(&bytes, GRANT).unwrap(), bytes);
    }
}

#[test]
fn scope_is_in_the_hash_and_only_once_in_the_track() {
    let deep = format!("cdn/p1/{}", "x".repeat(900));
    let a = parse("events('cdn/p1/**')", GRANT).unwrap();
    let b = parse(&format!("events('{deep}/**')"), GRANT).unwrap();
    assert_ne!(hash_plan(&a).unwrap(), hash_plan(&b).unwrap());
    let name = name_plan(&a).unwrap();
    let suffix = name.strip_prefix("cdn/p1/.metrics/q/").unwrap();
    assert_eq!(
        name_plan(&b).unwrap(),
        format!("{deep}/.metrics/q/{suffix}")
    );
    let moved = format!("cdn/p2/.metrics/q/{suffix}");
    assert!(matches!(
        decode_track(&moved, GRANT),
        Err(QueryError::Unauthorized)
    ));
    let other = decode_track(&moved, "cdn").unwrap();
    assert!(matches_plan(&other, "cdn/p2", "cdn/p2", false));
    assert!(!matches_plan(&other, GRANT, "cdn/p1", false));
    assert_eq!(
        encode_plan(&other).unwrap(),
        encode_plan(&parse("events('cdn/p2/**')", "cdn").unwrap()).unwrap()
    );
    for track in [
        format!("{name}="),
        format!("cdn/p1/../.metrics/q/{suffix}"),
        format!("cdn/p1/.metrics/q/A"),
    ] {
        assert!(decode_track(&track, GRANT).is_err());
    }
}

#[test]
fn scope_authorization_and_overflow_are_explicit() {
    for scope in ["cdn/p2", "cdn/p10", "cdn/p1\\/room"] {
        assert!(matches!(
            parse(&format!("metrics('{scope}/**')"), GRANT),
            Err(QueryError::Unauthorized)
        ));
    }
    let direct = parse("metrics('cdn/p1/*')", GRANT).unwrap();
    assert!(matches_plan(&direct, GRANT, GRANT, true));
    assert!(!matches_plan(&direct, GRANT, "cdn/p1/room", true));
    assert!(matches_plan(&direct, GRANT, "cdn/p1/room\\/a", false));
    assert!(!matches_plan(&direct, GRANT, "cdn/p1/room/a", false));
    assert!(!matches_plan(&direct, "cdn/*", "cdn/p1/a", false));
    let escaped = parse("metrics('cdn/p1/room\\/*')", GRANT).unwrap();
    assert!(matches_plan(&escaped, GRANT, "cdn/p1/room\\/*", false));
    let overflow = parse("metrics('overflow(cdn/p1/live)')", GRANT).unwrap();
    assert!(matches_plan(&overflow, GRANT, "cdn/p1/live", true));
    assert!(!matches_plan(&overflow, GRANT, "cdn/p1/live", false));
}

#[test]
fn label_predicates_require_presence_and_match_whole_values() {
    for (op, yes, no) in [
        ("== 'eu'", "eu", "europe"),
        ("!= 'eu'", "us", "eu"),
        ("^= 'eu'", "europe", "neu"),
        ("in ('eu', 'us', 'eu')", "us", "usa"),
        ("~= 'e?*'", "e😊", "e"),
        ("in('a,b', 'a|b', 'it''s')", "it's", "a"),
        ("== '  a,b|c  '", "  a,b|c  ", "a,b|c"),
    ] {
        let query = format!("events('cdn/p1')|where region {op}");
        let plan = parse(&query, GRANT).unwrap();
        let decoded = decode_track(&name_plan(&plan).unwrap(), GRANT).unwrap();
        for p in [&plan, &decoded] {
            assert!(labels_case(p, "region", yes), "{query}");
            assert!(!labels_case(p, "region", no), "{query}");
            assert!(!labels_case(p, "other", yes), "{query}");
        }
    }
}

// Independent recursive oracle for small inputs. The MIR uses one iterative row.
fn glob_oracle(pattern: &[u8], value: &[u8]) -> bool {
    match pattern {
        [] => value.is_empty(),
        [b'*', rest @ ..] => {
            glob_oracle(rest, value) || (!value.is_empty() && glob_oracle(pattern, &value[1..]))
        }
        [token, rest @ ..] => {
            !value.is_empty()
                && (*token == b'?' || value[0] == *token)
                && glob_oracle(rest, &value[1..])
        }
    }
}

#[test]
fn glob_agrees_with_recursive_matching() {
    for n in 0..256 {
        let pattern = (0..4)
            .map(|i| b"*?ab"[(n >> (i * 2)) & 3] as char)
            .collect::<String>();
        let query = format!("metrics('cdn/p1')|where x~='{pattern}'");
        let plan = parse(&query, GRANT).unwrap();
        for value in ["a", "b", "ab", "baa", "abab", "aaaa", "bbbbb"] {
            assert_eq!(
                labels_case(&plan, "x", value),
                glob_oracle(pattern.as_bytes(), value.as_bytes()),
                "{pattern} vs {value}"
            );
        }
    }
}

#[test]
fn malformed_and_cross_signal_stages_are_refused() {
    for stage in [
        "event 'failed'",
        "where name != 'debug'",
        "where x ~ 'foo.*'",
        "where x =~ 'a'",
        "where x !~ 'a'",
        "where x in ()",
        "where x in ('a',)",
        "where x in ('a' 'b')",
        "where x == 'a' junk",
        "where x == 'a'|where x=='a'",
        "where x=='a\u{0085}'",
        "where name=='a'|where name=='b'",
        "sum by ()",
        "sum by (x,x)",
        "sum by (prefix(33))",
        "sumby(x)",
        "sum by (x,)",
        "sum|avg",
        "rate(0ms)",
        "rate(8d)",
        "rate(1w)",
        "rate(18446744073709551615d)",
        "raw|delta(10s)",
        "quantile(1.000001)",
        "topk(0,value)",
        "topk(1001,value)",
        "topk(1,value)|topk(1,name)",
    ] {
        assert!(
            parse(&format!("metrics('cdn/p1')|{stage}"), GRANT).is_err(),
            "{stage}"
        );
    }
    for stage in [
        "where kind!='ok'",
        "sum",
        "rate(1s)",
        "count|count",
        "topk(1,name)",
        "every 1s",
        "stale 30s",
    ] {
        assert!(
            parse(&format!("events('cdn/p1')|{stage}"), GRANT).is_err(),
            "{stage}"
        );
    }
}

#[test]
fn hostile_inputs_stay_bounded_and_decoding_requires_canonical_bytes() {
    assert!(matches!(
        parse_bytes(&[0xff, 0xfe], GRANT),
        Err(QueryError::InvalidUtf8)
    ));
    assert!(matches!(
        parse_bytes(&vec![b'x'; 16 * 1024 + 1], GRANT),
        Err(QueryError::Limit)
    ));
    assert_eq!(query_cases(&[]), 0);
    assert_eq!(hostile_case(&[0xff, 0]), 2);
    let deep = format!("metrics('cdn/p1'){}", " | sum".repeat(64));
    assert!(matches!(parse(&deep, GRANT), Err(QueryError::Limit)));
    let list = vec!["'x'"; 32].join(",");
    let prefix = "metrics('cdn/p1') | where x in";
    assert!(parse(&format!("{prefix} ({list})"), GRANT).is_ok());
    assert!(matches!(
        parse(&format!("{prefix} ({list},'x')"), GRANT),
        Err(QueryError::Limit)
    ));
    let mut bytes = encoded("events('cdn/p1') | where x in ('a','b')");
    let end = bytes.len() - 1;
    for value in [b'a', b'0'] {
        bytes[end] = value;
        assert!(matches!(
            decode_plan(&bytes, GRANT),
            Err(QueryError::NonCanonical)
        ));
    }
    let mut version = encoded("metrics('cdn/p1')");
    version[0] = 1;
    assert!(matches!(
        decode_plan(&version, GRANT),
        Err(QueryError::Unsupported)
    ));
    let mut overlong = encoded("metrics('cdn/p1')");
    overlong.splice(2..3, [0x86, 0]);
    assert!(decode_plan(&overlong, GRANT).is_err());
    let valid = encoded("metrics('cdn/p1/**')|rate(1s)");
    let at = valid.windows(3).position(|it| it == [1, 232, 7]).unwrap() + 1;
    for bad in [
        vec![0],
        vec![0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 1],
    ] {
        let mut bytes = valid.clone();
        bytes.splice(at..at + 2, bad);
        assert!(matches!(
            decode_plan(&bytes, GRANT),
            Err(QueryError::Invalid)
        ));
    }
}
