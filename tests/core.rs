#[path = "common/alloc.rs"]
mod alloc;
#[path = "common/fuzz.rs"]
mod fuzz;

use metrics_core::{
    CoreError, DataQuality, Finite, Grant, HashSeed, NonNegativeFinite, PrincipalRole, ReadGrant,
    Scope, ScopeKind, ScopeSelector, SeededState, TimeRange, decode_varint, encode_varint,
    unzigzag, valid_peer_label_key, valid_scope, valid_text, zigzag,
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
    assert_eq!(Scope::parse(&["a"; 32].join("/")).unwrap().depth(), 32);
    assert_eq!(Scope::parse(r"a\/b/c\\/d").unwrap().depth(), 3);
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
        let selector = ScopeSelector::new(ScopeKind::Recursive, path).unwrap();
        assert_eq!(scope.is_system_scope(), system);
        assert_eq!(Tenant.allows_read(&scope), !system);
        assert_eq!(Relay.allows_read(&scope), !system);
        assert!(System.allows_read(&scope));
        // ReadGrant enforces the same policy at construction and at every scope check.
        assert_eq!(
            ReadGrant::new(Grant::parse(path).unwrap(), Tenant).is_some(),
            !system
        );
        assert_eq!(
            ReadGrant::new(Grant::parse(path).unwrap(), Relay).is_some(),
            !system
        );
        assert!(ReadGrant::new(Grant::parse(path).unwrap(), System).is_some());
        let relay_root = ReadGrant::new(Grant::root(), Relay).unwrap();
        let system_root = ReadGrant::new(Grant::root(), System).unwrap();
        assert!(!relay_root.allows_system());
        assert!(system_root.allows_system());
        assert!(relay_root.allows_root_overflow());
        assert!(system_root.allows_root_overflow());
        assert_eq!(relay_root.allows(&scope), !system);
        assert_eq!(relay_root.allows_selector(&selector), !system);
        assert_eq!(relay_root.allows_prom_scope(path), !system);
        assert!(system_root.allows(&scope));
        assert!(system_root.allows_selector(&selector));
        assert!(system_root.allows_prom_scope(path));
        let tenant_acme = ReadGrant::new(Grant::parse("acme").unwrap(), Tenant).unwrap();
        assert!(!tenant_acme.allows_system());
        assert!(!tenant_acme.allows_root_overflow());
        assert!(tenant_acme.allows_prom_scope(path));
        assert!(ReadGrant::new(Grant::root(), Tenant).is_none());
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

#[test]
fn malformed_inputs_are_invalid_even_without_memory() {
    let long = "a".repeat(4097);
    let deep = ["a"; 33].join("/");
    for text in [
        "",
        "a//b",
        "a/",
        r"a\q",
        "a\u{85}",
        "a/.metrics",
        &long,
        &deep,
    ] {
        alloc::needs_no_memory(|| {
            assert!(matches!(Scope::parse(text), Err(CoreError::Invalid)));
            assert!(matches!(Grant::parse(text), Err(CoreError::Invalid)));
            assert!(matches!(
                ScopeSelector::new(ScopeKind::Recursive, text),
                Err(CoreError::Invalid)
            ));
        });
    }
}

/// SipHash-1-3 as its paper states it, over whole bytes.
fn siphash(key0: u64, key1: u64, message: &[u8]) -> u64 {
    fn round(v: &mut [u64; 4]) {
        for (a, b, turn) in [(0, 1, 13), (2, 3, 16)] {
            v[a] = v[a].wrapping_add(v[b]);
            v[b] = v[b].rotate_left(turn) ^ v[a];
        }
        v[0] = v[0].rotate_left(32);
        for (a, b, turn) in [(2, 1, 17), (0, 3, 21)] {
            v[a] = v[a].wrapping_add(v[b]);
            v[b] = v[b].rotate_left(turn) ^ v[a];
        }
        v[2] = v[2].rotate_left(32);
    }
    let name = b"somepseudorandomlygeneratedbytes";
    let mut v: [u64; 4] = std::array::from_fn(|at| {
        let word = u64::from_be_bytes(name[at * 8..][..8].try_into().unwrap());
        word ^ [key0, key1][at % 2]
    });
    let mut padded = message.to_vec();
    padded.resize(message.len() / 8 * 8 + 7, 0);
    padded.push(message.len() as u8);
    for word in padded.chunks(8) {
        let word = u64::from_le_bytes(word.try_into().unwrap());
        v[3] ^= word;
        round(&mut v);
        v[0] ^= word;
    }
    v[2] ^= 0xff;
    (0..3).for_each(|_| round(&mut v));
    v[0] ^ v[1] ^ v[2] ^ v[3]
}

#[test]
fn the_siphash_oracle_is_the_one_of_the_standard_library() {
    use std::hash::Hasher;
    for length in 0..40u8 {
        let message: Vec<u8> = (0..length).collect();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        hasher.write(&message);
        assert_eq!(siphash(0, 0, &message), hasher.finish());
    }
}

/// Every keyed hash of two keys, a number and two texts. The first text takes `input[24]` bytes of the rest.
fn hash_answer(input: &[u8]) -> String {
    let word = |at: usize| u64::from_le_bytes(input[at * 8..][..8].try_into().unwrap());
    let (key0, key1, number) = (word(0), word(1), word(2));
    let rest = std::str::from_utf8(&input[25..]).unwrap();
    let (first, second) = rest.split_at(usize::from(input[24]));
    let state = SeededState::new(HashSeed::new(key0, key1).unwrap());

    let hash = |domain: u64, number: Option<u64>, parts: &[&str]| {
        let mut message = domain.to_le_bytes().to_vec();
        message.extend(number.iter().flat_map(|it| it.to_le_bytes()));
        for part in parts {
            message.extend((part.len() as u64).to_le_bytes());
            message.extend(part.as_bytes());
            // Each part ends at a whole word, with its last bytes as one big-endian number.
            let tail = message.len() - part.len() % 8;
            message[tail..].reverse();
            message.resize(message.len().next_multiple_of(8), 0);
        }
        siphash(key0, key1, &message)
    };
    let got = [
        state.pair(first, second),
        state.prefix(number, second),
        state.emitter(number),
        state.symbol(rest),
        state.bytes(rest.as_bytes()),
    ];
    let expected = [
        hash(4, None, &[first, second]),
        hash(3, Some(number), &[second]),
        hash(6, Some(number), &[]),
        hash(7, None, &[rest]),
        hash(10, None, &[rest]),
    ];
    assert_eq!(got, expected, "{input:?}");
    let epoch = state.epoch(number);
    let halves = [8, 9].map(|domain| u128::from(hash(domain, Some(number), &[])));
    assert_eq!(epoch, (halves[0] << 64 | halves[1]).max(1), "{input:?}");
    format!("{got:?} {epoch}")
}

fn hash_input(rng: &mut fuzz::Rng) -> Vec<u8> {
    let mut text = || {
        let length = rng.below(20);
        (0..length)
            .map(|_| *rng.pick(&['a', 'é', '/', '\0']))
            .collect::<String>()
    };
    let (first, second) = (text(), text());
    let mut input = Vec::new();
    for word in [rng.wide(), rng.wide() | 1, rng.wide()] {
        input.extend(word.to_le_bytes());
    }
    input.push(first.len() as u8);
    input.extend(first.as_bytes());
    input.extend(second.as_bytes());
    input
}

#[test]
fn seeded_hashes_are_siphash() {
    fuzz::cases("core hashes", 5000, |rng| {
        hash_answer(&hash_input(rng));
    });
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
    for _ in 0..fuzz::iterations(500) {
        let input = hash_input(rng);
        parity.add("hash", &input, &hash_answer(&input));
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

    fn sweep_opaque<V: PartialEq + std::fmt::Debug>(
        call: impl Fn(&mut Vec<u8>) -> Result<(), ()>,
        view: impl Fn(Vec<u8>) -> V,
    ) {
        alloc::sweep_opaque("a broken call", Vec::new, call, |_| true, view);
    }

    #[test]
    fn a_right_opaque_call_passes() {
        let call = |list: &mut Vec<u8>| reserve(list).map(|()| list.push(1));
        sweep_opaque(call, |list| list);
    }

    #[test]
    #[should_panic(expected = "Once: changed")]
    fn an_opaque_change_before_the_error() {
        let call = |list: &mut Vec<u8>| {
            reserve(list)?;
            list.push(1);
            reserve(&mut Vec::new())
        };
        sweep_opaque(call, |list| list);
    }

    #[test]
    #[should_panic(expected = "the view doesn't show the change")]
    fn an_opaque_view_of_nothing() {
        sweep_opaque(|list| reserve(list).map(|()| list.push(1)), |_| ());
    }
}
