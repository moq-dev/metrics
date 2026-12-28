use metrics_wire::{
    decode_batch_id, encode_bytes, finite_case, hostile_case, rich_bytes, wire_cases,
};

const MAX_DECODED_BYTES: usize = 1024 * 1024;

fn corpus() -> Vec<Vec<u8>> {
    let mut cases = vec![Vec::new(), vec![0], b"MW01".to_vec(), b"MW01\x01".to_vec()];
    cases.push(vec![0xff; MAX_DECODED_BYTES + 1]);
    let mut state = 0x6d2b_79f5_u32;
    for length in (0..128).map(|it| (it * 37) % 1025) {
        let mut bytes = Vec::with_capacity(length);
        for _ in 0..length {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            bytes.push((state >> 24) as u8);
        }
        cases.push(bytes);
    }
    let encoded = encode_bytes(&[]);
    for cut in [0usize, 1, 5, 16, 32, 64, 128] {
        if cut < encoded.len() {
            cases.push(encoded[..cut].to_vec());
        }
    }
    for index in [0usize, 4, 17, 31, 63] {
        if index < encoded.len() {
            let mut mutated = encoded.clone();
            mutated[index] ^= 0x5a;
            cases.push(mutated);
        }
    }
    cases
}

#[test]
fn recorded_interpreter_cases_match() {
    assert_eq!(wire_cases(&[]), 2);
    assert_eq!(wire_cases(&[0]), 1);
    assert_eq!(hostile_case(&[0]), 1);
    assert_eq!(finite_case(&[0; 8]), 1);
}

#[test]
fn translated_rust_handles_adversarial_corpus() {
    let cases = corpus();
    for data in &cases {
        let wire = wire_cases(data);
        let hostile = hostile_case(data);
        assert!(
            hostile <= 8 || hostile & 0x100 != 0,
            "unknown result {hostile} for {} bytes",
            data.len()
        );
        assert!(
            wire > 0,
            "valid fixed-batch round trip failed for {} bytes",
            data.len()
        );
    }
}

#[test]
fn finite_boundary_cases_are_rejected_or_accepted_explicitly() {
    assert_eq!(finite_case(&[0]), 1);
    assert_eq!(finite_case(&[1]), 0);
    assert_eq!(finite_case(&[2]), 0);
    assert_eq!(finite_case(&[3]), 0);
    assert_eq!(finite_case(&[4]), 1);
}

#[test]
fn generated_byte_adapters_exercise_the_codec() {
    let encoded = encode_bytes(&[]);
    assert!(!encoded.is_empty());
    assert_eq!(decode_batch_id(&encoded), 9);
}

#[test]
fn generated_rich_adapter_covers_all_sample_tags() {
    let encoded = rich_bytes(&[]);
    assert!(!encoded.is_empty());
    assert_eq!(decode_batch_id(&encoded), 10);
}
