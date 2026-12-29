use metrics_core::{
    DataQuality, Finite, Grant, NonNegativeFinite, PrincipalRole, Scope, ScopeKind, ScopeSelector,
    TimeRange, boundary_prefix, decode_varint, encode_varint, unzigzag, valid_peer_label_key,
    valid_text, zigzag,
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
        assert!(Scope::parse(text).is_none(), "{text:?}");
        assert!(ScopeSelector::new(ScopeKind::Exact, text).is_none());
        assert!(!boundary_prefix(text, text));
        assert!(Grant::parse(text).is_none());
    }
    for text in [r"a\/b", r"a\\/b", r"a\/**", "中/.overflow1", "a/b"] {
        assert_eq!(Scope::parse(text).unwrap().as_str(), text);
    }
    assert!(!valid_text("\u{9f}", 2));
    assert!(!valid_text("é", 1));
    assert!(valid_text("é", 2));
    assert!(Scope::parse(&"a".repeat(4096)).is_some());
    assert!(Scope::parse(&"a".repeat(4097)).is_none());
    assert!(Scope::parse(&["a"; 32].join("/")).is_some());
    assert!(Scope::parse(&["a"; 33].join("/")).is_none());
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
        (r"a\/b/c\\/*", false, [false; 4]),
    ] {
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
            if want {
                assert!(boundary_prefix(parent, name));
            }
        }
    }
    assert!(!boundary_prefix("a", r"a\/b"));
    assert!(!boundary_prefix(r"a\", r"a\/b"));
    assert!(boundary_prefix(r"a\\", r"a\\/b"));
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
            for b in 0..32 {
                assert_eq!(q.union(Q::from_bits(b).unwrap()).bits(), a | b);
            }
        }
    }
}
