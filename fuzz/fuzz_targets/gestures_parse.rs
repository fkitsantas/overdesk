#![no_main]
//! The saved gesture settings: no panic, and render then parse is stable.
use libfuzzer_sys::fuzz_target;
use overdeskd::gestures::Settings;

fuzz_target!(|text: &str| {
    let s = Settings::parse(text);
    assert_eq!(Settings::parse(&s.render()), s);
});
