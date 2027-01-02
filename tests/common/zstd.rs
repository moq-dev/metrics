// libzstd 1.6.0 fixtures. See tests/fixtures/zstd/README.md for the inputs.
pub fn hex(text: &str) -> Vec<u8> {
    let text = text.trim();
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
        .collect()
}
