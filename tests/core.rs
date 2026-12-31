#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_core::{
    CoreError, DataQuality, Finite, Grant, HashSeed, NonNegativeFinite, PrincipalRole, Scope,
    ScopeKind, ScopeSelector, SeededState, TimeRange, decode_varint, encode_varint, unzigzag,
    valid_peer_label_key, valid_scope, valid_text, zigzag,
};

#[test]
fn finite_is_bit_exact() {
    for bits in [
        0,
        1,
        2,
        3,
        4,
        f64::MIN_POSITIVE.to_bits(),
        f64::MAX.to_bits(),
    ] {
        for bits in [bits, bits | (1 << 63)] {
            let value = f64::from_bits(bits);
            assert_eq!(Finite::new(value).unwrap().bits(), bits);
            assert_eq!(Finite::from_bits(bits).unwrap().get().to_bits(), bits);
        }
    }
    for bits in [
        f64::INFINITY.to_bits(),
        f64::NAN.to_bits(),
        0x7ff0000000000001,
        u64::MAX,
    ] {
        for bits in [bits, bits | (1 << 63)] {
            assert!(Finite::new(f64::from_bits(bits)).is_none());
            assert!(Finite::from_bits(bits).is_none());
        }
    }
}

#[test]
fn seeded_hash_is_domain_separated_and_length_prefixed() {
    assert!(HashSeed::new(0, 0).is_none());
    let seed = HashSeed::new(0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210).unwrap();
    let state = SeededState::new(seed);
    assert_eq!(state.pair("a", "bc"), state.pair("a", "bc"));
    assert_ne!(state.pair("a", "bc"), state.pair("ab", "c"));
    assert_ne!(state.pair("a", "bc"), state.symbol("abc"));
    assert_ne!(state.bytes(b"abc"), state.bytes(b"abcd"));
    assert_ne!(state.epoch(0), 0);
}

#[test]
fn validation_counts_segments_and_bytes_not_escaped_slashes() {
    for text in [
        "",
        ".",
        "..",
        "*",
        "**",
        ".overflow",
        ".metrics",
        ".metrics/a",
        "tenant/.metrics",
        "tenant/.metrics/q/evil",
        "a//b",
        "a/",
        "/a",
        r"a\",
        r"a\q",
        "a\n",
        "a\x7f",
        "a\u{85}",
    ] {
        assert!(
            matches!(Scope::parse(text), Err(CoreError::Invalid)),
            "{text:?}"
        );
        assert!(matches!(
            ScopeSelector::new(ScopeKind::Exact, text),
            Err(CoreError::Invalid)
        ));
        assert!(matches!(Grant::parse(text), Err(CoreError::Invalid)));
    }
    for text in [r"a\/b", r"a\\/b", r"a\/**", "中/.overflow1", "a/b"] {
        assert_eq!(Scope::parse(text).unwrap().as_str(), text);
    }
    assert!(!valid_text("\u{9f}", 2));
    assert!(!valid_text("é", 1));
    assert!(valid_text("é", 2));
    assert!(Scope::parse(&"a".repeat(4096)).is_ok());
    assert!(matches!(
        Scope::parse(&"a".repeat(4097)),
        Err(CoreError::Invalid)
    ));
    assert!(Scope::parse(&["a"; 32].join("/")).is_ok());
    assert!(matches!(
        Scope::parse(&["a"; 33].join("/")),
        Err(CoreError::Invalid)
    ));
}

#[test]
fn escaped_boundaries_and_overflow_are_distinct() {
    use ScopeKind::*;
    let parent = r"a\/b/c\\";
    for (name, overflow, expected) in [
        (parent, false, [true, false, true, false]),
        (parent, true, [false, true, true, true]),
        (r"a\/b/c\\/d\/e", false, [false, true, true, false]),
        (r"a\/b/c\\/d", true, [false, false, true, false]),
        (r"a\/b/c\\/d/e", false, [false, false, true, false]),
        (r"a\/b/c\\x", false, [false; 4]),
    ] {
        let child = Scope::parse(name).unwrap();
        for (kind, want) in [Exact, Direct, Recursive, Overflow]
            .into_iter()
            .zip(expected)
        {
            let selector = ScopeSelector::new(kind, parent).unwrap();
            assert_eq!(selector.prefix(), parent);
            assert_eq!(
                selector.matches(name, overflow),
                want,
                "{name} overflow={overflow}"
            );
            assert_eq!(selector.matches_scope(&child, overflow), want);
            assert!(!selector.matches(r"a\/b/c\\/*", overflow));
            if want {
                let grant = Grant::parse(parent).unwrap();
                assert!(grant.allows(&child));
            }
        }
    }
}

#[test]
fn canonical_leb128_and_zigzag() {
    for n in (0..64)
        .flat_map(|i| [1u64 << i, (1u64 << i) - 1])
        .chain([u64::MAX])
    {
        let mut bytes = encode_varint(n).unwrap();
        let length = bytes.len();
        assert_eq!(
            length,
            ((64 - n.leading_zeros()).max(1) as usize).div_ceil(7)
        );
        for (i, byte) in bytes.iter().enumerate() {
            assert_eq!(
                *byte,
                ((n >> (7 * i)) & 127) as u8 | if i + 1 < length { 128 } else { 0 }
            );
        }
        assert!(decode_varint(&bytes[..length - 1]).is_none());
        bytes.push(42);
        let got = decode_varint(&bytes).unwrap();
        assert_eq!((got.value, got.length), (n, length));
        let signed = n as i64;
        assert_eq!(zigzag(signed), ((signed << 1) ^ (signed >> 63)) as u64);
        assert_eq!(unzigzag(zigzag(signed)), signed);
    }
    for bytes in [
        &[128, 0][..],
        &[255, 128, 0],
        &[128; 10],
        &[255; 10],
        &[128, 128, 128, 128, 128, 128, 128, 128, 128, 2],
    ] {
        assert!(decode_varint(bytes).is_none());
    }
}

#[test]
fn magnitudes_only_accept_finite_nonnegative_numbers_and_canonicalize_zero() {
    for exp in 0..=0x7ffu64 {
        for fraction in [0, 1, (1u64 << 52) - 1] {
            for sign in [0, 1u64 << 63] {
                let bits = sign | exp << 52 | fraction;
                let x = f64::from_bits(bits);
                let want = (x.is_finite() && x >= 0.0).then(|| x.abs().to_bits());
                assert_eq!(NonNegativeFinite::new(x).map(|v| v.bits()), want);
                assert_eq!(
                    NonNegativeFinite::from_bits(bits).map(|v| v.get().to_bits()),
                    want
                );
            }
        }
    }
}

#[test]
fn grant_covers_only_its_own_subtree_and_root_covers_overflow() {
    let root = Grant::root();
    assert!(root.allows_root_overflow());
    for (prefix, path, allowed) in [
        ("a", "a", true),
        ("a", "a/b", true),
        ("a/b", "a", false),
        ("a", "aa/b", false),
        ("a", r"a\/b", false),
        (r"a\\", r"a\\/b", true),
        (r"a\/b", r"a\/b/中", true),
        ("root", ".self", false),
    ] {
        let grant = Grant::parse(prefix).unwrap();
        assert!(!grant.allows_root_overflow());
        let scope = Scope::parse(path).unwrap();
        assert_eq!(grant.allows(&scope), allowed);
        assert!(root.allows(&scope));
        use ScopeKind::*;
        for kind in [Exact, Direct, Recursive, Overflow] {
            let selector = ScopeSelector::new(kind, path).unwrap();
            assert_eq!(selector.prefix(), path);
            assert_eq!(grant.allows_selector(&selector), allowed);
            assert!(root.allows_selector(&selector));
        }
    }
}

#[test]
fn write_roles_and_peer_keys_respect_namespace_boundaries() {
    use PrincipalRole::*;
    for (path, system) in [
        (".self", true),
        (".self/cam", true),
        (".selfish", false),
        (r".self\/cam", false),
        ("acme/.self", false),
        ("acme/.hidden/cam", false),
        ("acme/.metrics2", false),
        (r"acme\/.metrics", false),
    ] {
        let scope = Scope::parse(path).unwrap();
        assert_eq!(scope.is_system_scope(), system);
        for (name, reserved) in [
            ("moq", true),
            ("moq.", true),
            ("moq.session", true),
            ("moqs", false),
            ("x.moq", false),
        ] {
            assert_eq!(Tenant.allows_write(&scope, name), !system && !reserved);
            assert_eq!(Relay.allows_write(&scope, name), !system);
            assert!(System.allows_write(&scope, name));
        }
    }
    for key in ["name", "kind", "_", "_x", "a__b", "é"] {
        assert!(valid_peer_label_key(key, key.len()));
        assert!(!valid_peer_label_key(key, key.len() - 1));
    }
    for key in ["", "__", "__name__", "a\n", "a\u{9f}"] {
        assert!(!valid_peer_label_key(key, key.len()));
    }
}

#[test]
fn half_open_ranges_agree_with_their_sets_of_timestamps() {
    let points = [0, 1, 2, 3, u64::MAX - 1, u64::MAX];
    let mut ranges = Vec::new();
    for start in points {
        for end in points {
            let r = TimeRange::closed(start, end);
            assert_eq!(r.is_some(), start < end);
            if let Some(r) = r {
                ranges.push((r, start, Some(end)));
            }
        }
        ranges.push((TimeRange::live(start), start, None));
    }
    // All possible starts are in points, so a nonempty intersection contains a witness.
    let members =
        |start, end: Option<u64>| points.map(|ts| ts >= start && end.is_none_or(|e| ts < e));
    for (r, start, end) in &ranges {
        assert_eq!((r.start_ms(), r.end_ms()), (*start, *end));
        let timestamps = members(*start, *end);
        assert_eq!(points.map(|t| r.contains(t)), timestamps);
        for (other, s, e) in &ranges {
            let intersect = timestamps
                .into_iter()
                .zip(members(*s, *e))
                .any(|(a, b)| a && b);
            assert_eq!(r.overlaps(other), intersect);
        }
    }
}

#[test]
fn quality_union_keeps_every_reason_and_rejects_unknown_bits() {
    use DataQuality as Q;
    assert_eq!(
        [
            Q::exact(),
            Q::overflow_folded(),
            Q::overflow_excluded(),
            Q::cardinality_shed(),
            Q::late_or_lagged(),
            Q::type_mismatch_skipped()
        ]
        .map(|q| q.bits()),
        [0, 1, 2, 4, 8, 16]
    );
    for a in 0..=u8::MAX {
        let q = Q::from_bits(a);
        assert_eq!(q.is_some(), a < 32);
        if let Some(q) = q {
            assert_eq!(q.is_exact(), a == 0);
            for b in 0..32 {
                let mask = Q::from_bits(b).unwrap();
                assert_eq!(q.union(mask).bits(), a | b);
                assert_eq!(q.contains(mask), (a | b) == a);
            }
        }
    }
}

#[test]
fn refused_allocations_are_errors_that_leak_nothing() {
    let refused = |error: &CoreError| *error == CoreError::Allocation;
    let text = r"tenant\/a/room";
    alloc::sweep(
        "Scope::parse",
        || (),
        || (),
        |_, _| Scope::parse(text),
        refused,
        |_, scope| scope.map(|it| it.as_str().to_owned()),
    );
    alloc::sweep(
        "Grant::parse",
        || (),
        || (),
        |_, _| Grant::parse(text),
        refused,
        |_, grant| grant.map(|it| it.allows(&Scope::parse(text).unwrap())),
    );
    alloc::sweep(
        "ScopeSelector::new",
        || (),
        || (),
        |_, _| ScopeSelector::new(ScopeKind::Direct, text),
        refused,
        |_, selector| selector.map(|it| it.prefix().to_owned()),
    );
    alloc::sweep(
        "encode_varint",
        || (),
        || (),
        |_, _| encode_varint(u64::MAX).ok_or(()),
        |_: &()| true,
        |_, bytes| bytes,
    );
}

/// What the README says of a scope, apart from the crate's own scan of its bytes.
fn is_scope(text: &str) -> bool {
    if text.is_empty() || text.len() > 4096 || text.chars().any(char::is_control) {
        return false;
    }
    let mut parts = vec![String::new()];
    let mut chars = text.chars();
    while let Some(it) = chars.next() {
        let part = parts.last_mut().unwrap();
        match it {
            '/' => parts.push(String::new()),
            '\\' => match chars.next() {
                Some(escaped @ ('/' | '\\')) => part.extend(['\\', escaped]),
                _ => return false,
            },
            _ => part.push(it),
        }
    }
    let reserved = ["", ".", "..", "*", "**", ".overflow", ".metrics"];
    parts.len() <= 32 && !parts.iter().any(|it| reserved.contains(&it.as_str()))
}

fn scope_answer(text: &str) -> String {
    let scope = Scope::parse(text);
    assert_eq!(scope.is_ok(), is_scope(text), "{text:?}");
    assert_eq!(valid_scope(text), is_scope(text), "{text:?}");
    let Ok(scope) = scope else {
        assert!(Grant::parse(text).is_err());
        return "none".into();
    };
    assert_eq!(scope.as_str(), text);
    assert!(Grant::parse(text).unwrap().allows(&scope));
    let exact = ScopeSelector::new(ScopeKind::Exact, text).unwrap();
    assert!(exact.matches(text, false) && !exact.matches(text, true));
    format!("{} {text}", scope.is_system_scope())
}

/// LEB128 in 128 bits, where nothing can overflow.
fn varint_oracle(bytes: &[u8]) -> Option<(u64, usize)> {
    let length = 1 + bytes.iter().take_while(|it| **it > 127).count();
    if length > 10 || length > bytes.len() || (length > 1 && bytes[length - 1] == 0) {
        return None;
    }
    let value = bytes[..length]
        .iter()
        .rev()
        .fold(0u128, |value, byte| value << 7 | u128::from(byte & 127));
    Some((u64::try_from(value).ok()?, length))
}

fn varint_answer(bytes: &[u8]) -> String {
    let got = decode_varint(bytes).map(|it| (it.value, it.length));
    assert_eq!(got, varint_oracle(bytes), "{bytes:?}");
    let Some((value, length)) = got else {
        return "none".into();
    };
    assert_eq!(encode_varint(value).unwrap(), bytes[..length]);
    assert_eq!(fuzz::varint(value), bytes[..length]);
    format!("{value} {length}")
}

const SCOPES: [&str; 6] = [
    "tenant/service",
    ".self/cam",
    r"a\/b/c\\/d",
    "中/.overflow1/é",
    "a/.metrics/b",
    "1/2/3/4/5/6/7/8/9/10/11/12/13/14/15/16/17/18/19/20/21/22/23/24/25/26/27/28/29/30/31/32",
];

#[test]
fn mutated_scopes_and_varints_agree_with_their_oracles() {
    fuzz::cases("core scopes", 5000, |rng| {
        let golden = *rng.pick(&SCOPES);
        scope_answer(&fuzz::mutate_text(rng, golden));
    });
    fuzz::cases("core varints", 5000, |rng| {
        let value = rng.wide();
        let mut bytes = fuzz::varint(value);
        varint_answer(&bytes);
        bytes = match rng.below(2) {
            0 => fuzz::mutate(rng, &bytes),
            _ => fuzz::boundary_varint(rng),
        };
        varint_answer(&bytes);
    });
}

#[test]
fn records_answers_for_wasm32() {
    let mut parity = fuzz::Parity::new();
    let mut scope = |text: &str| parity.add("scope", text.as_bytes(), &scope_answer(text));
    for golden in SCOPES {
        (0..=golden.len())
            .filter_map(|end| golden.get(..end))
            .for_each(&mut scope);
    }
    let rng = &mut fuzz::Rng::new(1);
    for _ in 0..fuzz::iterations(1000) {
        let golden = *rng.pick(&SCOPES);
        scope(&fuzz::mutate_text(rng, golden));
    }
    for _ in 0..fuzz::iterations(1000) {
        let bytes = match rng.below(2) {
            0 => {
                let golden = fuzz::varint(rng.wide());
                fuzz::mutate(rng, &golden)
            }
            _ => fuzz::boundary_varint(rng),
        };
        parity.add("varint", &bytes, &varint_answer(&bytes));
    }
    parity.write();
}

/// The sweep has to notice each fault that it is there for.
mod broken {
    use super::alloc;

    /// Reserves room and says whether that worked.
    fn reserve(list: &mut Vec<u8>) -> Result<(), ()> {
        list.try_reserve_exact(1000).map_err(|_| ())
    }

    fn sweep(call: impl Fn(&mut Vec<u8>) -> Result<(), ()>) {
        alloc::sweep(
            "a broken call",
            Vec::new,
            || (),
            |list, _| call(list),
            |_| true,
            |list, _| list.clone(),
        );
    }

    #[test]
    fn a_right_call_passes() {
        sweep(|list| {
            reserve(list)?;
            list.push(1);
            Ok(())
        });
    }

    #[test]
    #[should_panic(expected = "Once: changed")]
    fn a_change_before_the_error() {
        sweep(|list| {
            let mut other = std::mem::take(list);
            reserve(&mut other)?;
            other.push(1);
            *list = other;
            reserve(&mut Vec::new()).inspect_err(|_| list.push(2))
        });
    }

    #[test]
    #[should_panic(expected = "succeeded without memory")]
    fn an_ignored_refusal() {
        sweep(|list| {
            let _ = reserve(list);
            Ok(())
        });
    }

    #[test]
    #[should_panic(expected = "leaked bytes")]
    fn a_leak_on_the_way_out() {
        sweep(|_| {
            let mut first = Vec::new();
            reserve(&mut first)?;
            reserve(&mut Vec::new()).inspect_err(|_| std::mem::forget(first))
        });
    }
}
