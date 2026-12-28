use metrics_wire::{finite_case, hostile_case, wire_cases};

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
            hostile <= 8,
            "unknown error code {hostile} for {} bytes",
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
