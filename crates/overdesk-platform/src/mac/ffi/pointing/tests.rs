use super::*;

#[test]
fn reading_the_registry_does_not_crash_and_only_sets_known_bits() {
    assert_eq!(pointing_features() & !(FEATURE_MAGIC_MOUSE | FEATURE_TRACKPAD), 0);
}
