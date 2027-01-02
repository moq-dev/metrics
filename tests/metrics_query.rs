#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_query::{
    Grant, QueryError, Scope, SignalKind, authorized_encode, authorized_matches_scope,
    authorized_name, canonical_round_trip_binding, check_signal_operator, decode_plan_binding,
    decode_track_binding, encode_plan, hostile_case, labels_case, name_plan, parse,
    parse_authorized_binding, query_cases,
};

const GRANT_TEXT: &str = "cdn/p1";
// The values of an `in` are the densest: two bytes for a string of 8 and a slot of 24, in the list that was read and in
// the sorted one while it grows. The first items make four slots of a field (16), a predicate (56), a value and a group.
const QUERY_HEAP: fuzz::HeapLimit = fuzz::HeapLimit {
    per_byte: ((2 + 3) * 24 + 8) / 2,
    fixed: 4 * (16 + 56 + 24 + 24),
};

#[test]
fn the_densest_queries_fit_the_heap_limit() {
    let names = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef";
    let head = [&[3, 0, 6], &b"cdn/p1"[..], &[0, 1, b'a', 0, 0]].concat();
    for count in [1, 2, 3, 4, 5, 8, 9, 15, 16, 17, 31, 32] {
        let plan = |before: &[u8], item: &dyn Fn(u8, u8) -> Vec<u8>, after: &[u8], valid: bool| {
            let items = (1..).zip(&names[..count]);
            let items: Vec<u8> = items.flat_map(|(at, name)| item(at, *name)).collect();
            let bytes = [&head, before, &[count as u8], &items, after].concat();
            assert_eq!(plan_answer(&bytes).starts_with("03"), valid, "{bytes:?}");
        };
        // Groups, then no top, a window of 100 ms and no predicate.
        let rest = [0, 100, 100, 0];
        plan(&[], &|at, _| vec![1, at], &rest, count <= 16);
        plan(&[], &|_, name| vec![0, 1, name], &rest, count <= 16);
        let before = [0, 0, 100, 100];
        plan(&before, &|_, name| vec![1, name, 0, 1, b'a'], &[], true);
        let within = |_, name| vec![1, name, 4, 2, 1, b'a', 1, b'b'];
        plan(&before, &within, &[], true);
        let one = [&before[..], &[1, 1, b'a', 4]].concat();
        plan(&one, &|_, name| vec![1, name], &[], count > 1);

        let list = |item: &dyn Fn(char) -> String, separator: &str| {
            let items: Vec<_> = names[..count].iter().map(|it| item(*it as char)).collect();
            items.join(separator)
        };
        let text = |query: String, valid: bool| {
            let answer = text_answer(query.as_bytes());
            assert_eq!(answer.starts_with("03"), valid, "{query}: {answer}");
        };
        let base = "metrics('cdn/p1','a')";
        text("a|".repeat(count) + "a", false);
        let each = list(&|it| format!("where {it} in ('a','b')"), "|");
        text(format!("{base}|{each}|sum"), true);
        let values = list(&|it| format!("'{it}'"), ",");
        text(format!("{base}|where a in ({values})|sum"), count > 1);
        let groups = list(&|it| it.to_string(), ",");
        text(format!("{base}|sum by ({groups})"), count <= 16);
    }
}

fn grant() -> Grant {
    Grant::parse(GRANT_TEXT).expect("grant parses")
}
fn encoded(query: &str) -> Vec<u8> {
    encode_plan(&parse(query).expect("query parses")).expect("canonical bytes")
}

#[test]
fn scope_and_payload_have_independent_limits_before_allocation() {
    let root = Grant::root();
    let suffix = name_plan(&parse("events('a')").unwrap()).unwrap().track;
    for (scope, fits) in [
        ("a".repeat(1025), true),
        ("é".repeat(2043) + "a", true),
        (vec!["a"; 31].join("/"), true),
        (r"a\/.metrics/b".to_owned(), true),
        (vec!["a"; 32].join("/"), false),
    ]
    .into_iter()
    .chain((4088..=4096).map(|n| ("a".repeat(n), false)))
    {
        let plan = parse(&format!("events('{scope}')")).unwrap();
        let bytes = encode_plan(&plan).unwrap();
        assert_eq!(canonical_round_trip_binding(&bytes, &root).unwrap(), bytes);
        let broadcast = format!(".metrics/{scope}");
        if fits {
            let pair = name_plan(&plan).unwrap();
            assert_eq!(pair.broadcast, broadcast);
            assert_eq!(pair.track, suffix);
            let got = decode_track_binding(&broadcast, &suffix, &root).unwrap();
            assert_eq!(authorized_encode(&got).unwrap(), bytes);
        } else {
            assert_eq!(
                alloc::needs_no_memory(|| name_plan(&plan)),
                Err(QueryError::Limit)
            );
            assert_eq!(
                alloc::needs_no_memory(|| decode_track_binding(&broadcast, &suffix, &root).err()),
                Some(QueryError::Limit)
            );
        }
    }

    // 524 fixed payload bytes plus the last value. 766 bytes use exactly 1022 base64url characters.
    let sized = |n, m| {
        parse(&format!(
            "events('{}','{}')|where x=='{}'",
            "a".repeat(n),
            "b".repeat(512),
            "c".repeat(m)
        ))
        .unwrap()
    };
    let full = name_plan(&sized(4087, 242)).unwrap();
    assert_eq!((full.broadcast.len(), full.track.len()), (4096, 1024));
    let over = sized(1, 243);
    assert_eq!(
        alloc::needs_no_memory(|| name_plan(&over)),
        Err(QueryError::Limit)
    );
    let long = full.track + "x";
    assert_eq!(
        alloc::needs_no_memory(|| decode_track_binding(&full.broadcast, &long, &root).err()),
        Some(QueryError::Limit)
    );
    let mut bytes = encode_plan(&sized(4096, 498)).unwrap();
    assert_eq!(bytes.len(), 5120);
    assert_eq!(canonical_round_trip_binding(&bytes, &root).unwrap(), bytes);
    let over = sized(4096, 499);
    assert_eq!(
        alloc::needs_no_memory(|| encode_plan(&over)),
        Err(QueryError::Limit)
    );
    bytes.push(0);
    assert_eq!(
        alloc::needs_no_memory(|| decode_plan_binding(&bytes, &root).err()),
        Some(QueryError::Limit)
    );
}

#[test]
fn v3_vectors_round_trip_and_track_scope() {
    let g = grant();
    for line in include_str!("metrics_query_vectors.txt").lines() {
        let (vector, query) = line.split_once(' ').unwrap();
        let plan = parse(query).unwrap_or_else(|e| panic!("{query}: {e:?}"));
        let bytes = encode_plan(&plan).unwrap();
        let hex = bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(hex, vector, "{query}");
        assert_eq!(bytes[0], 3);
        let track = name_plan(&plan).unwrap();
        let authorized = decode_track_binding(&track.broadcast, &track.track, &g)
            .unwrap_or_else(|e| panic!("{query}: {e:?}"));
        assert_eq!(authorized_encode(&authorized).unwrap(), bytes);
        assert_eq!(canonical_round_trip_binding(&bytes, &g).unwrap(), bytes);
        let decoded = decode_plan_binding(&bytes, &g).unwrap();
        assert_eq!(authorized_name(&decoded).unwrap(), track);
        for end in 0..bytes.len() {
            assert!(
                QUERY_HEAP
                    .check(end, || decode_plan_binding(&bytes[..end], &g))
                    .is_err(),
                "{query} at {end}"
            );
        }
    }
}

#[test]
fn syntax_requires_names_aggregates_and_typed_auth() {
    let g = grant();
    assert!(parse("metrics('cdn/p1/**') | sum").is_err());
    assert!(parse("metrics('cdn/p1/**','bytes')").is_err());
    assert!(parse("metrics('cdn/p1/**','bytes') | sum").is_ok());
    assert!(parse("metrics('cdn/p1/**','bytes') | where name == 'pod' | sum").is_ok());
    assert!(parse("events('cdn/p1/**') | where kind == 'unit' ").is_ok());
    assert!(parse_authorized_binding("metrics('cdn/p2/**','bytes') | sum", &g).is_err());
    assert!(parse_authorized_binding("metrics('cdn/p1/**','bytes') | sum", &g).is_ok());
}

#[test]
fn scope_authorization_and_overflow_are_explicit() {
    let g = grant();
    let scope = |name| Scope::parse(name).unwrap();
    for path in ["cdn/p2", "cdn/p10", r"cdn/p1\/room"] {
        let query = format!("events('{path}/**')");
        assert!(matches!(
            parse_authorized_binding(&query, &g),
            Err(QueryError::Unauthorized)
        ));
        let root = parse_authorized_binding(&query, &Grant::root()).unwrap();
        assert!(authorized_matches_scope(&root, &scope(path), false));
        assert!(!authorized_matches_scope(&root, &scope(GRANT_TEXT), false));
    }
    let direct = parse_authorized_binding("events('cdn/p1/*')", &g).unwrap();
    assert!(authorized_matches_scope(&direct, &scope(GRANT_TEXT), true));
    assert!(!authorized_matches_scope(
        &direct,
        &scope("cdn/p1/room"),
        true
    ));
    assert!(authorized_matches_scope(
        &direct,
        &scope(r"cdn/p1/room\/a"),
        false
    ));
    assert!(!authorized_matches_scope(
        &direct,
        &scope("cdn/p1/room/a"),
        false
    ));
    let escaped = parse_authorized_binding(r"events('cdn/p1/room\/*')", &g).unwrap();
    assert!(authorized_matches_scope(
        &escaped,
        &scope(r"cdn/p1/room\/*"),
        false
    ));
    let overflow = parse_authorized_binding("events('overflow(cdn/p1/live)')", &g).unwrap();
    assert!(authorized_matches_scope(
        &overflow,
        &scope("cdn/p1/live"),
        true
    ));
    assert!(!authorized_matches_scope(
        &overflow,
        &scope("cdn/p1/live"),
        false
    ));
}

#[test]
fn only_a_closed_overflow_selects_overflow() {
    let root = Grant::root();
    for (text, scope) in [
        ("overflow(foo", "overflow(foo"),
        ("overflow(a)/b", "overflow(a)/b"),
        ("overflow(", "overflow("),
    ] {
        let plan = parse_authorized_binding(&format!("events('{text}')"), &root).unwrap();
        let scope = Scope::parse(scope).unwrap();
        assert!(authorized_matches_scope(&plan, &scope, false), "{text}");
        assert!(!authorized_matches_scope(&plan, &scope, true), "{text}");
    }
    let plan = parse_authorized_binding("events('overflow(foo/**')", &root).unwrap();
    let below = Scope::parse("overflow(foo/bar").unwrap();
    assert!(authorized_matches_scope(&plan, &below, false));
    for text in ["overflow()", "overflow(a/**)", "overflow(a//b)"] {
        assert_eq!(
            parse(&format!("events('{text}')")).err(),
            Some(QueryError::Invalid),
            "{text}"
        );
    }
}

#[test]
fn a_decimal_point_needs_digits_after_it() {
    let quantile =
        |digits| format!("metrics('cdn/p1','bytes')|increase(1s)|histogram_quantile({digits})");
    for digits in ["0.", "1.", ".", ".5", "0.0.", "1.1", "0.1234567"] {
        let got = parse(&quantile(digits)).err();
        assert_eq!(got, Some(QueryError::Invalid), "{digits}");
    }
    assert_eq!(encoded(&quantile("1.0")), encoded(&quantile("1")));
    assert_eq!(encoded(&quantile("0.000")), encoded(&quantile("0")));
}

#[test]
fn a_quoted_text_is_cut_off_at_its_limit() {
    let parse = |text: &str| parse(&format!("events('cdn/p1')|where x=='{text}'")).err();
    let value = "v".repeat(511);
    assert_eq!(parse(&format!("{value}''")), None);
    assert_eq!(parse(&format!("{value}'''a")), Some(QueryError::Invalid));
    assert_eq!(parse(&format!("{value}v''")), Some(QueryError::Limit));
    assert_eq!(parse(&"''".repeat(512)), None);
    assert_eq!(parse(&"''".repeat(513)), Some(QueryError::Limit));
}

/// A plan has one meaning per stage, so a query that puts them in another order would say something that it can't keep.
#[test]
fn stages_follow_the_order_in_which_a_plan_applies_them() {
    let query = |stages: &[&str]| format!("metrics('cdn/p1','bytes')|{}", stages.join("|"));
    for stages in [
        &["sum by (x)", "rate(1s)"][..],
        &["sum", "raw"],
        &["sum", "increase(1s)"],
        &["topk(1,value)", "sum by (x)"],
        &["rate(1s)", "topk(1,value)", "sum by (x)"],
    ] {
        let query = query(stages);
        assert_eq!(parse(&query).err(), Some(QueryError::Invalid), "{query}");
    }
    let canonical = encoded(&query(&[
        "where y=='1'",
        "rate(1s)",
        "sum by (x)",
        "topk(1,value)",
        "every 1s",
        "stale 2s",
    ]));
    // Where it stands doesn't change what a filter or a window means.
    for stages in [
        &[
            "rate(1s)",
            "sum by (x)",
            "topk(1,value)",
            "where y=='1'",
            "stale 2s",
            "every 1s",
        ][..],
        &[
            "every 1s",
            "stale 2s",
            "rate(1s)",
            "where y=='1'",
            "sum by (x)",
            "topk(1,value)",
        ],
    ] {
        assert_eq!(encoded(&query(stages)), canonical);
    }
}

#[test]
fn a_canonical_name_stays_within_its_limit_and_scope() {
    let query = |values: usize| {
        let list: Vec<_> = (0..values).map(|it| format!("'{it:0>200}'")).collect();
        parse(&format!("events('cdn/p1')|where x in ({})", list.join(","))).unwrap()
    };
    let fits = name_plan(&query(3)).unwrap();
    assert_eq!(fits.broadcast, ".metrics/cdn/p1");
    assert!(fits.track.len() <= 1024 && fits.track.starts_with("q/"));
    // The bytes still fit, but not their base64url.
    assert!(encode_plan(&query(4)).unwrap().len() <= 1024);
    assert_eq!(name_plan(&query(4)).err(), Some(QueryError::Limit));
    assert!(encode_plan(&query(5)).unwrap().len() > 1024);
    assert_eq!(encode_plan(&query(26)).err(), Some(QueryError::Limit));
}

#[test]
fn predicates_fail_closed_and_windows_are_bounded() {
    for query in [
        "metrics('cdn/p1','bytes')|where x=='a'|where x=='b'|sum",
        "metrics('cdn/p1','bytes')|where x=='a'|where x!='a'|sum",
        "metrics('cdn/p1','bytes')|where x!='a'|where x!='b'|where x=='b'|sum",
        "metrics('cdn/p1','bytes')|sum|topk(1,value)",
        "metrics('cdn/p1','bytes')|sum|every 1ms",
        "metrics('cdn/p1','bytes')|rate(999ms)|sum",
        "metrics('cdn/p1','bytes')|sum|every 10s|stale 1s",
        "metrics('cdn/p1','bytes')|sum by (prefix(32))",
    ] {
        assert!(parse(query).is_err(), "{query}");
    }

    for values in ["'a','a'", "'a'", "'b','a','b'"] {
        assert!(matches!(
            parse(&format!("events('cdn/p1')|where x in ({values})")),
            Err(QueryError::NonCanonical)
        ));
    }
    assert!(parse("metrics('cdn/p1','bytes')|rate(1s)|sum by (prefix(30))|every 100ms").is_ok());
    assert!(parse("metrics('cdn/p1','bytes')|sum by (prefix(31))").is_err());
    assert!(parse("metrics('cdn/p1','bytes')|sum by (prefix(0))").is_err());
    let plan = parse("metrics('cdn/p1','bytes')|where x!='a'|sum").unwrap();
    assert!(!labels_case(&plan, "missing", "b"));
    assert!(labels_case(&plan, "x", "b"));
    assert!(!labels_case(&plan, "x", "a"));
    assert_eq!(
        encoded("metrics('cdn/p1','bytes')|sum|every 90s"),
        encoded("metrics('cdn/p1','bytes')|sum|every 90s|stale 90s")
    );
    assert!(parse("events('cdn/p1')|count|every 1m|stale 2m").is_ok());
    assert!(parse("events('cdn/p1')|count|every 1m|stale 50s").is_err());
}

#[test]
fn predicates_and_globs_match_the_canonical_oracle() {
    for (op, yes, no) in [
        ("== 'eu'", "eu", "europe"),
        ("!= 'eu'", "us", "eu"),
        ("^= 'eu'", "europe", "neu"),
        ("in ('eu', 'us')", "us", "usa"),
        ("~= 'e?*'", "e😊", "e"),
        ("in('a,b', 'a|b', 'it''s')", "it's", "a"),
        ("== '  a,b|c  '", "  a,b|c  ", "a,b|c"),
    ] {
        let query = format!("events('cdn/p1')|where region {op}");
        let plan = parse(&query).unwrap();
        assert!(labels_case(&plan, "region", yes), "{query}");
        assert!(!labels_case(&plan, "region", no), "{query}");
        assert!(!labels_case(&plan, "other", yes), "{query}");
    }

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

    for n in 0..256 {
        let pattern = (0..4)
            .map(|i| b"*?ab"[(n >> (i * 2)) & 3] as char)
            .collect::<String>();
        let query = format!("metrics('cdn/p1','bytes')|where x~='{pattern}'|sum");
        let plan = parse(&query).unwrap();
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
        "where x ~ 'foo.*'",
        "where x =~ 'a'",
        "where x !~ 'a'",
        "where x in ()",
        "where x in ('a',)",
        "where x in ('a' 'b')",
        "where x == 'a' junk",
        "where x == 'a'|where x=='a'",
        "where x=='a\u{0085}'",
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
        "topk(0,value)",
        "topk(1001,value)",
        "topk(1,value)",
        "where __internal == 'x'",
    ] {
        let query = match stage {
            "topk(0,value)" | "topk(1001,value)" => {
                format!("metrics('cdn/p1','bytes')|sum by (x)|{stage}")
            }
            "topk(1,value)" => format!("metrics('cdn/p1','bytes')|sum|{stage}"),
            "sum by ()"
            | "sum by (x,x)"
            | "sum by (prefix(33))"
            | "sumby(x)"
            | "sum by (x,)"
            | "sum|avg" => {
                format!("metrics('cdn/p1','bytes')|{stage}")
            }
            _ => format!("metrics('cdn/p1','bytes')|{stage}|sum"),
        };
        assert!(parse(&query).is_err(), "{stage}");
    }
    assert!(matches!(
        parse("metrics('cdn/p1','bytes')|increase(1s)|histogram_quantile(1.000001)"),
        Err(QueryError::Invalid)
    ));
    assert!(matches!(
        parse("metrics('cdn/p1','bytes')|histogram_quantile(0.99)"),
        Err(QueryError::TypeMismatch)
    ));
    for stage in [
        "sum",
        "rate(1s)",
        "count|count",
        "every 1s",
        "stale 30s",
        "stale 31s",
    ] {
        assert!(
            parse(&format!("events('cdn/p1')|{stage}")).is_err(),
            "{stage}"
        );
    }
}

#[test]
fn decoder_rejects_noncanonical_bytes() {
    let mut bytes = encoded("events('cdn/p1') | where x in ('a','b')");
    let end = bytes.len() - 1;
    for value in [b'a', b'0'] {
        bytes[end] = value;
        assert!(matches!(
            decode_plan_binding(&bytes, &grant()),
            Err(QueryError::NonCanonical)
        ));
    }
    let mut version = encoded("metrics('cdn/p1','bytes') | sum");
    version[0] = 2;
    assert!(matches!(
        decode_plan_binding(&version, &grant()),
        Err(QueryError::Unsupported)
    ));
    let mut overlong = encoded("metrics('cdn/p1','bytes') | sum");
    overlong.splice(2..3, [0x86, 0]);
    assert!(decode_plan_binding(&overlong, &grant()).is_err());
}

#[test]
fn typed_signal_matrix_is_fail_closed() {
    assert!(
        check_signal_operator(
            SignalKind::Counter,
            metrics_query::RateOp::Rate { window_ms: 1000 },
            &metrics_query::AggregateOp::Sum
        )
        .is_ok()
    );
    assert!(
        check_signal_operator(
            SignalKind::Counter,
            metrics_query::RateOp::Raw,
            &metrics_query::AggregateOp::Sum
        )
        .is_err()
    );
    assert!(
        check_signal_operator(
            SignalKind::Gauge,
            metrics_query::RateOp::Raw,
            &metrics_query::AggregateOp::HistogramQuantile { milli: 990000 }
        )
        .is_err()
    );
    assert!(
        check_signal_operator(
            SignalKind::ExpHistogram,
            metrics_query::RateOp::Increase { window_ms: 1000 },
            &metrics_query::AggregateOp::HistogramQuantile { milli: 990000 }
        )
        .is_ok()
    );
    assert!(
        check_signal_operator(
            SignalKind::ExpHistogram,
            metrics_query::RateOp::Rate { window_ms: 1000 },
            &metrics_query::AggregateOp::Sum
        )
        .is_err()
    );
}

#[test]
fn canonical_scope_is_unambiguous_and_hash_is_absent() {
    let a = encoded("events('cdn/p1/**')");
    let b = encoded("events('cdn/p2/**')");
    assert_ne!(a, b);
    let pair = name_plan(&parse("events('cdn/p1/**')").unwrap()).unwrap();
    assert_eq!(pair.broadcast, ".metrics/cdn/p1");
    assert!(pair.track.starts_with("q/"));
    for outside in [".metrics/cdn/p2", ".metrics/cdn/p10", r".metrics/cdn/p1\/x"] {
        assert_eq!(
            decode_track_binding(outside, &pair.track, &grant()).err(),
            Some(QueryError::Unauthorized)
        );
    }
    for invalid in [
        "cdn/p1",
        ".metrics/",
        ".metrics//cdn/p1",
        ".metrics/.metrics/cdn/p1",
        ".metrics/cdn/p1/",
        r".metrics/cdn/p1\q",
    ] {
        assert_eq!(
            decode_track_binding(invalid, &pair.track, &Grant::root()).err(),
            Some(QueryError::Invalid)
        );
    }
}

#[test]
fn hostile_inputs_stay_bounded() {
    assert_eq!(query_cases(&[]), 0);
    assert_eq!(hostile_case(&[0xff, 0]), 2);
    assert!(matches!(
        parse(&format!("metrics('cdn/p1','bytes'){}", " | sum".repeat(64))),
        Err(QueryError::Limit)
    ));
    let mut bytes = encoded("events('cdn/p1') | where x in ('a','b')");
    bytes[0] = 2;
    assert!(matches!(
        decode_plan_binding(&bytes, &grant()),
        Err(QueryError::Unsupported)
    ));
}

/// The queries of the shared vectors.
fn queries() -> impl Iterator<Item = &'static str> {
    include_str!("metrics_query_vectors.txt")
        .lines()
        .map(|line| line.split_once(' ').unwrap().1)
}

#[test]
fn refused_allocations_are_errors_that_leak_nothing() {
    let is_refusal = |error: &QueryError| *error == QueryError::Allocation;
    let g = grant();
    for query in queries() {
        let plan = parse(query).unwrap();
        let (bytes, track) = (encode_plan(&plan).unwrap(), name_plan(&plan).unwrap());
        alloc::sweep(
            "parse",
            || (),
            || (),
            |_, _| parse(query),
            is_refusal,
            |_, plan| plan.map(|it| encode_plan(&it).unwrap()),
        );
        let authorized: [(_, &dyn Fn() -> Result<_, _>); 3] = [
            ("parse_authorized", &|| parse_authorized_binding(query, &g)),
            ("decode_plan", &|| decode_plan_binding(&bytes, &g)),
            ("decode_track", &|| {
                decode_track_binding(&track.broadcast, &track.track, &g)
            }),
        ];
        for (name, call) in authorized {
            alloc::sweep(
                name,
                || (),
                || (),
                |_, _| call(),
                is_refusal,
                |_, plan| plan.map(|it| authorized_encode(&it).unwrap()),
            );
        }
        alloc::sweep(
            "encode_plan",
            || (),
            || (),
            |_, _| encode_plan(&plan),
            is_refusal,
            |_, bytes| bytes,
        );
        alloc::sweep(
            "name_plan",
            || (),
            || (),
            |_, _| name_plan(&plan),
            is_refusal,
            |_, name| name,
        );
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|it| format!("{it:02x}")).collect()
}

/// The bytes that an accepted input comes to, or the name of its error.
fn answer(result: Result<Vec<u8>, QueryError>) -> String {
    match result {
        Ok(bytes) => hex(&bytes),
        Err(error) => {
            assert!(error != QueryError::Allocation);
            format!("{error:?}")
        }
    }
}

/// Only canonical bytes are a plan.
fn plan_answer(bytes: &[u8]) -> String {
    let g = grant();
    let got = QUERY_HEAP
        .check(bytes.len(), || decode_plan_binding(bytes, &g))
        .and_then(|plan| {
            let track = match authorized_name(&plan) {
                Ok(track) => track,
                Err(QueryError::Limit) => return authorized_encode(&plan),
                Err(other) => panic!("{other:?}"),
            };
            let again = QUERY_HEAP
                .check(track.broadcast.len() + track.track.len(), || {
                    decode_track_binding(&track.broadcast, &track.track, &g)
                })
                .unwrap();
            assert_eq!(authorized_encode(&again).unwrap(), bytes);
            authorized_encode(&plan)
        });
    if let Ok(encoded) = &got {
        assert_eq!(encoded, bytes);
    }
    answer(got)
}

fn track_answer(broadcast: &str, track: &str) -> String {
    let got = QUERY_HEAP
        .check(broadcast.len() + track.len(), || {
            decode_track_binding(broadcast, track, &grant())
        })
        .and_then(|plan| {
            let pair = authorized_name(&plan).unwrap();
            assert_eq!(
                (pair.broadcast.as_str(), pair.track.as_str()),
                (broadcast, track)
            );
            authorized_encode(&plan)
        });
    if let Ok(encoded) = &got {
        plan_answer(encoded);
    }
    answer(got)
}

fn text_answer(text: &[u8]) -> String {
    let got = QUERY_HEAP
        .check(text.len(), || metrics_query::parse_bytes(text))
        .and_then(|plan| encode_plan(&plan));
    if let Ok(encoded) = &got {
        let root = Grant::root();
        assert_eq!(
            canonical_round_trip_binding(encoded, &root).unwrap(),
            *encoded
        );
    }
    answer(got)
}

/// Sends mutations of every vector to each reader.
fn mutated(rng: &mut fuzz::Rng, mut send: impl FnMut(&'static str, &[u8], String)) {
    let query = *rng.pick(&queries().collect::<Vec<_>>());
    match rng.below(3) {
        0 => {
            let bytes = fuzz::mutate(rng, &encoded(query));
            send("plan", &bytes, plan_answer(&bytes));
        }
        1 => {
            let track = name_plan(&parse(query).unwrap()).unwrap();
            let (broadcast, track) = if rng.below(2) == 0 {
                (fuzz::mutate_text(rng, &track.broadcast), track.track)
            } else {
                (track.broadcast, fuzz::mutate_text(rng, &track.track))
            };
            let input = [broadcast.as_bytes(), &[0xff], track.as_bytes()].concat();
            send("track", &input, track_answer(&broadcast, &track));
        }
        _ => {
            let text = fuzz::mutate(rng, query.as_bytes());
            send("text", &text, text_answer(&text));
        }
    }
}

#[test]
fn mutated_plans_tracks_and_queries_fail_or_round_trip() {
    let mut accepted = 0;
    fuzz::cases("query mutations", 3000, |rng| {
        mutated(rng, |_, _, answer| {
            accepted += u32::from(answer.starts_with("03"))
        });
    });
    assert!(accepted > 0 || std::env::var("METRICS_FUZZ_SEED").is_ok());
}

#[test]
fn records_answers_for_wasm32() {
    let mut parity = fuzz::Parity::new();
    for query in queries() {
        let bytes = encoded(query);
        for end in 0..=bytes.len() {
            parity.add("plan", &bytes[..end], &plan_answer(&bytes[..end]));
        }
    }
    let rng = &mut fuzz::Rng::new(1);
    for _ in 0..fuzz::iterations(1500) {
        mutated(rng, |question, input, answer| {
            parity.add(question, input, &answer)
        });
    }
    parity.write();
}

#[test]
fn prepared_globs_match_the_scalar_automaton_for_labels_and_descendants() {
    for n in 0..625 {
        let pattern: String = (0..4)
            .map(|i| ['*', '?', '/', 'a', '🌍'][(n / 5usize.pow(i)) % 5])
            .collect();
        for prefix in [0, 59, 60, 61] {
            let head = "a".repeat(prefix);
            let source = format!("{head}{pattern}");
            let glob = metrics_query::Glob::new(&source).unwrap();
            for tail in ["a", "🌍", "aa", "a/", "🌍/🌍", "a/a/a"] {
                let value = format!("{head}{tail}");
                for descendant in [false, true] {
                    assert_eq!(
                        glob.matches(&value, descendant),
                        metrics_query::glob(&source, &value, descendant),
                        "{source} {value} {descendant}"
                    );
                }
            }
        }
    }
}
