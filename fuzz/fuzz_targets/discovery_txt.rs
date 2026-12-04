#![no_main]
//! An mDNS announcement built from `key=value` lines: no panic, and a name that is already clean.
use libfuzzer_sys::fuzz_target;
use overdesk_net::{discovery::parse_txt, text::sanitize_name};

fuzz_target!(|text: &str| {
    let txt: Vec<(&str, &str)> = text.lines().filter_map(|l| l.split_once('=')).collect();
    if let Some(a) = parse_txt(&txt) {
        assert_eq!(a.name, sanitize_name(&a.name));
        assert!(a.name.chars().count() <= 64);
    }
});
