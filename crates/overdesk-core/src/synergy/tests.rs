use super::*;

const SAMPLE: &str = "# my desk\nsection: screens\n\tdesktop:\n\t\thalfDuplexCapsLock = false\n\tlaptop:\n\ttv:\nend\n\nsection: aliases\n\tlaptop:\n\t\tLaptop.local # the long name\nend\n\nsection: links\n\tdesktop:\n\t\tright(0,50) = laptop(50,100)\n\t\tup = tv\n\tlaptop:\n\t\tleft = desktop\nend\n\nsection: options\n\tswitchDelay = 250\nend\n";

#[test]
fn a_real_shaped_file_gives_screens_aliases_and_links() {
    let s = parse(SAMPLE.as_bytes()).unwrap();
    assert_eq!(s.screens, ["desktop", "laptop", "tv"]);
    assert_eq!(s.aliases, [("Laptop.local".to_owned(), "laptop".to_owned())]);
    assert_eq!(s.links.len(), 3);
    assert_eq!(s.links[0].side, Side::Right);
    assert_eq!(s.links[0].to, "laptop");
}

#[test]
fn the_other_computer_is_matched_by_name_ignoring_case_and_the_rest_is_ignored() {
    let s = parse(SAMPLE.as_bytes()).unwrap();
    let m = s.place("DESKTOP", "Laptop").unwrap();
    assert_eq!((m.side, m.ignored), (Side::Right, vec!["tv".to_owned()]));
}

#[test]
fn an_alias_counts_as_the_name() {
    let s = parse(SAMPLE.as_bytes()).unwrap();
    assert_eq!(s.place("desktop", "laptop.LOCAL").unwrap().side, Side::Right);
}

#[test]
fn a_link_set_on_the_other_screen_is_turned_round() {
    let s = parse(SAMPLE.as_bytes()).unwrap();
    assert_eq!(s.place("laptop", "desktop").unwrap().side, Side::Left);
    assert_eq!(s.place("tv", "desktop").unwrap().side, Side::Below);
}

#[test]
fn names_not_in_the_file_or_not_linked_say_which() {
    let s = parse(SAMPLE.as_bytes()).unwrap();
    assert_eq!(s.place("nobody", "laptop"), Err(NoMatch::NoMe));
    assert_eq!(s.place("desktop", "nobody"), Err(NoMatch::NoOther));
    assert_eq!(s.place("laptop", "tv"), Err(NoMatch::NoLink));
}

#[test]
fn malformed_files_are_errors_with_the_line() {
    let bad = |t: &str| parse(t.as_bytes());
    assert_eq!(bad("junk\n"), Err(ImportError::Malformed(1)));
    assert_eq!(bad("section: screens\n a:\n"), Err(ImportError::Malformed(2)));
    assert_eq!(
        bad("section: screens\n a:\nend\nsection: links\n a:\n  sideways = b\nend"),
        Err(ImportError::Malformed(6))
    );
    assert_eq!(
        bad("section: screens\n a:\nend\nsection: links\n a:\n  right\nend"),
        Err(ImportError::Malformed(6))
    );
    assert_eq!(bad("section: links\n right = b\nend"), Err(ImportError::Malformed(2)));
    assert_eq!(bad("section: screens\nend\n"), Err(ImportError::NoScreens));
    assert_eq!(bad(""), Err(ImportError::NoScreens));
}

#[test]
fn bytes_that_are_not_text_or_too_many_are_refused() {
    assert_eq!(parse(&[0xff, 0xfe, 0x00]), Err(ImportError::NotText));
    assert_eq!(parse(&vec![b' '; MAX_BYTES + 1]), Err(ImportError::TooBig));
    assert_eq!(parse(&vec![b' '; MAX_BYTES]), Err(ImportError::NoScreens));
}

#[test]
fn a_byte_order_mark_an_odd_option_line_and_a_hash_in_a_value_are_fine() {
    let file = "\u{feff}section: options\n :\n keystroke(#) = x\nend\nsection: screens\n a:\n b:\nend\nsection: links\n a:\n  right = b # note\nend\n";
    let setup = parse(file.as_bytes()).unwrap();
    assert_eq!(setup.place("a", "b").unwrap().side, Side::Right);
}

#[test]
fn a_link_set_on_this_computer_wins_over_a_turned_round_one() {
    let file = "section: screens\n a:\n b:\nend\nsection: links\n b:\n  left = a\n a:\n  up = b\nend\n";
    assert_eq!(
        parse(file.as_bytes()).unwrap().place("a", "b").unwrap().side,
        Side::Above
    );
}

#[test]
fn a_name_over_the_limit_is_refused_wherever_it_is() {
    let file = |screen: &str, alias: &str, to: &str| {
        let text = format!(
            "section: screens\n {screen}:\nend\nsection: aliases\n {screen}:\n  {alias}\nend\nsection: links\n {screen}:\n  right = {to}\nend\n"
        );
        parse(text.as_bytes()).map(|_| ())
    };
    let (fits, long) = ("a".repeat(MAX_NAME_BYTES), "a".repeat(MAX_NAME_BYTES + 1));
    assert_eq!(file(&fits, &fits, &fits), Ok(()));
    assert_eq!(file(&long, "b", "c"), Err(ImportError::Malformed(2)));
    assert_eq!(file("a", &long, "c"), Err(ImportError::Malformed(6)));
    assert_eq!(file("a", "b", &long), Err(ImportError::Malformed(10)));
}

#[test]
fn too_many_screens_aliases_or_links_are_refused() {
    let screens = |count: usize| {
        let text = format!("section: screens\n{}end\n", " a:\n".repeat(count));
        parse(text.as_bytes()).map(|s| s.screens.len())
    };
    assert_eq!(screens(MAX_SCREENS), Ok(MAX_SCREENS));
    // The header is line 1, so the screen one too many is on the line after the last that fits.
    assert_eq!(screens(MAX_SCREENS + 1), Err(ImportError::Malformed(MAX_SCREENS + 2)));

    for (section, entry) in [("aliases", "  b\n"), ("links", "  right = a\n")] {
        let entries = |count: usize| {
            let text = format!(
                "section: screens\n a:\nend\nsection: {section}\n a:\n{}end\n",
                entry.repeat(count)
            );
            parse(text.as_bytes()).map(|s| s.aliases.len() + s.links.len())
        };
        assert_eq!(entries(MAX_ENTRIES), Ok(MAX_ENTRIES));
        // Five lines come before the first entry.
        assert_eq!(entries(MAX_ENTRIES + 1), Err(ImportError::Malformed(MAX_ENTRIES + 6)));
    }
}
