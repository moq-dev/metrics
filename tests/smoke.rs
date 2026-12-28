#[test]
fn every_byte_has_a_successor() {
    for value in u8::MIN..=u8::MAX {
        assert_eq!(metrics_smoke::increment(value), u16::from(value) + 1);
    }
}
