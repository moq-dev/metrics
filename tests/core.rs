use metrics_core::{
    Finite, Scope, ScopeKind, ScopeSelector, boundary_prefix, decode_varint, encode_varint,
    unzigzag, valid_text, zigzag,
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
