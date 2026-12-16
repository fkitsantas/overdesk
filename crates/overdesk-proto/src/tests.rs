use super::*;

const PEER: PeerId = PeerId([7; 16]);

/// Decode one stream frame from the front of `buf`.
/// `Ok(None)` means more bytes are needed; `Ok(Some((msg, consumed)))` otherwise.
/// Production reads the length first and uses [`decode_payload`], so this is for tests.
fn decode_frame<T: DeserializeOwned>(buf: &[u8]) -> Result<Option<(T, usize)>, FrameError> {
    let Some(prefix) = buf.first_chunk::<LEN_PREFIX>() else {
        return Ok(None);
    };
    let len = u32::from_be_bytes(*prefix) as usize;
    if len > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge(len));
    }
    let Some(payload) = buf.get(LEN_PREFIX..LEN_PREFIX + len) else {
        return Ok(None);
    };
    Ok(Some((decode_payload(payload)?, LEN_PREFIX + len)))
}

fn all_controls() -> Vec<Control> {
    vec![
        Control::Hello {
            version: PROTOCOL_VERSION,
            peer: PEER,
            name: "mac-mini".into(),
            os: Os::MacOs,
            width: 2560,
            height: 1440,
            features: FEATURE_KEY_TEXT,
        },
        Control::Focus {
            peer: PEER,
            x: 0,
            y: 540,
            seq: 7,
        },
        Control::Button {
            button: Button::Left,
            pressed: true,
            x: 10,
            y: -3,
        },
        Control::Scroll {
            dx: 0,
            dy: -120,
            unit: ScrollUnit::Notch120,
            phase: Phase::None,
        },
        Control::Scroll {
            dx: -3,
            dy: 17,
            unit: ScrollUnit::Pixel,
            phase: Phase::Momentum,
        },
        Control::Gesture {
            gesture: Gesture::Magnify { milli: -250 },
            phase: Phase::Changed,
        },
        Control::Gesture {
            gesture: Gesture::SmartZoom,
            phase: Phase::None,
        },
        Control::Gesture {
            gesture: Gesture::TwoFingerDoubleTap,
            phase: Phase::None,
        },
        Control::Gesture {
            gesture: Gesture::TwoFingerSwipe { right: true },
            phase: Phase::None,
        },
        Control::Key {
            code: 0x04,
            pressed: false,
        },
        Control::Clipboard {
            text: "héllo 🌍".into(),
        },
        Control::ClipOffer {
            id: [9; 16],
            kind: ClipKind::Files,
            items: vec![ClipItem {
                name: "a.txt".into(),
                size: u64::MAX,
            }],
        },
        Control::ClipOffer {
            id: [1; 16],
            kind: ClipKind::Image,
            items: vec![],
        },
        Control::ClipGet { id: [2; 16] },
        Control::ClipCancel { id: [3; 16] },
        Control::KeyText {
            code: 0x1F,
            text: "é€ж".into(),
        },
        Control::Lease(vec![0xAB; MAX_LEASE_LEN]),
        Control::Phone(vec![0xCD; MAX_PHONE_LEN]),
    ]
}

#[test]
fn every_control_round_trips() {
    for msg in all_controls() {
        let frame = encode_frame(&msg).unwrap();
        assert_eq!(decode_frame::<Control>(&frame), Ok(Some((msg, frame.len()))));
    }
}

#[test]
fn existing_variants_keep_their_encoding() {
    // Captured before ClipOffer/ClipGet/ClipCancel were appended; variant indices must not move.
    let enc = |m: &Control| encode_frame(m).unwrap();
    assert_eq!(enc(&Control::Key { code: 4, pressed: true }), [0, 0, 0, 3, 5, 4, 1]);
    let mut focus = vec![0, 0, 0, 21, 1];
    focus.extend([7; 16]);
    focus.extend([0, 184, 8, 7]);
    assert_eq!(
        enc(&Control::Focus {
            peer: PEER,
            x: 0,
            y: 540,
            seq: 7
        }),
        focus
    );
    let scroll = Control::Scroll {
        dx: 0,
        dy: -120,
        unit: ScrollUnit::Notch120,
        phase: Phase::None,
    };
    assert_eq!(enc(&scroll), [0, 0, 0, 6, 3, 0, 239, 1, 1, 0]);
    let button = Control::Button {
        button: Button::Right,
        pressed: true,
        x: 10,
        y: -3,
    };
    assert_eq!(enc(&button), [0, 0, 0, 5, 2, 1, 1, 20, 5]);
    let offer = Control::ClipOffer {
        id: [9; 16],
        kind: ClipKind::Files,
        items: vec![ClipItem {
            name: "a.txt".into(),
            size: 300,
        }],
    };
    let mut expected = vec![0, 0, 0, 27, 8];
    expected.extend([9; 16]);
    expected.extend([1, 1, 5, 97, 46, 116, 120, 116, 172, 2]);
    assert_eq!(enc(&offer), expected);
    assert_eq!(
        enc(&Control::Clipboard { text: "hi".into() }),
        [0, 0, 0, 4, 7, 2, 104, 105]
    );
    let desk = Control::Desk(Desk {
        version: 1,
        author: PEER,
        screens: vec![],
    });
    let mut expected = vec![0, 0, 0, 19, 6, 1];
    expected.extend([7; 16]);
    expected.push(0);
    assert_eq!(enc(&desk), expected);
    // The new variants follow the last old one.
    assert_eq!(enc(&Control::ClipGet { id: [0; 16] })[4], 9);
    assert_eq!(enc(&Control::ClipCancel { id: [0; 16] })[4], 10);
    assert_eq!(
        enc(&Control::KeyText {
            code: 4,
            text: "a".into()
        }),
        [0, 0, 0, 4, 11, 4, 1, 97]
    );
    assert_eq!(enc(&Control::Lease(vec![1, 2, 200])), [0, 0, 0, 5, 12, 3, 1, 2, 200]);
}

#[test]
fn the_neutral_gestures_follow_the_old_ones_on_the_wire() {
    // Frame: 4-byte length, Control::Gesture (4), the gesture's index, its fields, the phase.
    let enc = |g| {
        encode_frame(&Control::Gesture {
            gesture: g,
            phase: Phase::None,
        })
        .unwrap()[4..]
            .to_vec()
    };
    // Old peers number SmartZoom 2; the new variants must not move any old index.
    assert_eq!(enc(Gesture::SmartZoom), [4, 2, 0]);
    assert_eq!(enc(Gesture::TwoFingerDoubleTap), [4, 3, 0]);
    assert_eq!(enc(Gesture::TwoFingerSwipe { right: true }), [4, 4, 1, 0]);
    assert_eq!(enc(Gesture::TwoFingerSwipe { right: false }), [4, 4, 0, 0]);
    assert_eq!((FEATURE_GESTURES, FEATURE_MAGIC_MOUSE, FEATURE_TRACKPAD), (4, 8, 16));
}

#[test]
fn lease_size_is_capped_on_both_sides() {
    assert!(encode_frame(&Control::Lease(vec![])).is_err());
    assert!(encode_frame(&Control::Lease(vec![0; MAX_LEASE_LEN + 1])).is_err());
    // A hand-built frame that claims an over-long lease is refused on decode.
    let mut payload = vec![12];
    payload.extend([0x81, 0x08]); // varint 1025
    payload.extend(vec![0; MAX_LEASE_LEN + 1]);
    let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
    frame.extend(payload);
    assert!(matches!(decode_frame::<Control>(&frame), Err(FrameError::Malformed(_))));
    assert!(matches!(
        decode_frame::<Control>(&[0, 0, 0, 2, 12, 0]),
        Err(FrameError::Malformed(_))
    ));
}

/// The payload of `empty` (a message whose last field is an empty list) with that list replaced by
/// `list`: how a peer that ignores the caps would write it, since our own encoder refuses to.
fn forged<T: Serialize>(empty: &impl Serialize, list: &[T]) -> Vec<u8> {
    let mut p = postcard::to_allocvec(empty).unwrap();
    p.pop();
    p.extend(postcard::to_allocvec(list).unwrap());
    p
}

#[test]
fn list_and_name_caps_hold_on_encode_as_on_decode() {
    let item = ClipItem {
        name: "a".into(),
        size: 1,
    };
    let rect = Rect::whole(1, 1);
    let screen = |name: String| DeskScreen {
        peer: PeerId([0; 16]),
        name,
        x: 0,
        y: 0,
        w: 1,
        h: 1,
    };
    let desk = |screens| Desk {
        version: 1,
        author: PeerId([0; 16]),
        screens,
    };
    let offer = |n| Control::ClipOffer {
        id: [0; 16],
        kind: ClipKind::Files,
        items: vec![item.clone(); n],
    };
    let mons = |n| Control::Monitors { list: vec![rect; n] };
    assert!(encode_frame(&offer(MAX_CLIP_ITEMS)).is_ok());
    assert!(encode_frame(&offer(MAX_CLIP_ITEMS + 1)).is_err());
    assert!(encode_frame(&mons(MAX_MONITORS)).is_ok());
    assert!(encode_frame(&mons(MAX_MONITORS + 1)).is_err());
    assert!(encode_frame(&desk(vec![screen("a".into()); MAX_DESK_SCREENS])).is_ok());
    assert!(encode_frame(&desk(vec![screen("a".into()); MAX_DESK_SCREENS + 1])).is_err());
    assert!(encode_frame(&desk(vec![screen("n".repeat(MAX_SCREEN_NAME_LEN))])).is_ok());
    assert!(encode_frame(&desk(vec![screen("n".repeat(MAX_SCREEN_NAME_LEN + 1))])).is_err());
}

#[test]
fn a_list_field_of_the_wrong_shape_says_what_it_expects() {
    use serde::de::value::{Error, U8Deserializer};
    let e = capped::<_, u8, 3>(U8Deserializer::<Error>::new(1)).unwrap_err();
    assert!(e.to_string().contains("a list of at most 3 items"), "{e}");
}

#[test]
fn list_lengths_are_capped_on_decode() {
    let offer = |n| Control::ClipOffer {
        id: [0; 16],
        kind: ClipKind::Files,
        items: (0..n)
            .map(|i| ClipItem {
                name: format!("f{i}"),
                size: 1,
            })
            .collect(),
    };
    let desk = |n: usize| {
        Control::Desk(Desk {
            version: 1,
            author: PEER,
            screens: (0..n)
                .map(|i| DeskScreen {
                    peer: PEER,
                    name: i.to_string(),
                    x: 0,
                    y: 0,
                    w: 1,
                    h: 1,
                })
                .collect(),
        })
    };
    let back = |c: &Control| decode_frame::<Control>(&encode_frame(c).unwrap());
    assert!(matches!(back(&offer(MAX_CLIP_ITEMS)), Ok(Some(_))));
    assert!(matches!(back(&desk(MAX_DESK_SCREENS)), Ok(Some(_))));
    let items = |n| match offer(n) {
        Control::ClipOffer { items, .. } => items,
        _ => unreachable!(),
    };
    let screens = |n| match desk(n) {
        Control::Desk(d) => d.screens,
        _ => unreachable!(),
    };
    let bad = |p: Vec<u8>| matches!(decode_payload::<Control>(&p), Err(FrameError::Malformed(_)));
    assert!(bad(forged(&offer(0), &items(MAX_CLIP_ITEMS + 1))));
    assert!(bad(forged(&desk(0), &screens(MAX_DESK_SCREENS + 1))));
}

#[test]
fn a_long_screen_name_is_refused_on_decode() {
    let screen = |n: usize| DeskScreen {
        peer: PeerId([1; 16]),
        name: "a".repeat(n),
        x: 0,
        y: 0,
        w: 1,
        h: 1,
    };
    let ok = encode_frame(&screen(MAX_SCREEN_NAME_LEN)).unwrap();
    assert_eq!(
        decode_payload::<DeskScreen>(&ok[LEN_PREFIX..]),
        Ok(screen(MAX_SCREEN_NAME_LEN))
    );
    // Forged: our encoder refuses the long name, so write it as a peer that did not check would.
    let mut long = postcard::to_allocvec(&screen(0)).unwrap();
    long.splice(
        16..17,
        postcard::to_allocvec(&screen(MAX_SCREEN_NAME_LEN + 1).name).unwrap(),
    );
    assert!(matches!(
        decode_payload::<DeskScreen>(&long),
        Err(FrameError::Malformed(_))
    ));
}

#[test]
fn hello_encoding_ends_with_the_feature_bits() {
    let hello = |features| Control::Hello {
        version: PROTOCOL_VERSION,
        peer: PEER,
        name: "a".into(),
        os: Os::Linux,
        width: 1,
        height: 2,
        features,
    };
    let mut expected = vec![0, 0, 0, 24, 0, PROTOCOL_VERSION as u8];
    expected.extend([7; 16]);
    expected.extend([1, 97, 2, 1, 2, 1]); // name "a", Linux, 1x2, features 1
    let frame = encode_frame(&hello(FEATURE_KEY_TEXT)).unwrap();
    assert_eq!(frame, expected);
    assert_eq!(frame.last(), Some(&1), "features is the last field");
    assert_eq!(encode_frame(&hello(0)).unwrap().last(), Some(&0));
    // Unknown bits survive the wire; whoever reads them ignores what it does not know.
    let all = encode_frame(&hello(u64::MAX)).unwrap();
    assert!(matches!(
        decode_frame::<Control>(&all),
        Ok(Some((Control::Hello { features: u64::MAX, .. }, _)))
    ));
}

#[test]
fn key_text_rejects_invisible_and_bidi_trickery() {
    for bad in [
        '\u{202A}',
        '\u{202B}',
        '\u{202C}',
        '\u{202D}',
        '\u{202E}',
        '\u{2066}',
        '\u{2067}',
        '\u{2068}',
        '\u{2069}',
        '\u{2028}',
        '\u{2029}',
        '\u{FEFF}',
        '\u{200B}',
        '\u{E0000}',
        '\u{E0041}',
        '\u{E007F}',
        '\u{FDD0}',
        '\u{FDEF}',
        '\u{FFFE}',
        '\u{FFFF}',
        '\u{1FFFE}',
        '\u{10FFFF}',
        '\u{10FFFE}',
    ] {
        assert!(!key_text_is_valid(&bad.to_string()), "{:X}", bad as u32);
        assert!(
            !key_text_is_valid(&format!("a{bad}")),
            "{:X} after a letter",
            bad as u32
        );
    }
    for good in [
        '\u{200D}',
        '\u{200C}',
        '\u{FE00}',
        '\u{FE0F}',
        '\u{E0100}',
        '\u{E01EF}',
        '\u{FDCF}',
        '\u{FDF0}',
    ] {
        assert!(key_text_is_valid(&format!("a{good}")), "{:X}", good as u32);
    }
}

#[test]
fn key_text_rejects_marks_and_format_characters_that_hide_or_reorder() {
    for u in [
        0x200E, 0x200F, 0x061C, 0x2060, 0x2061, 0x2062, 0x2063, 0x2064, 0xAD, 0x180E, 0xFFF9, 0xFFFA, 0xFFFB, 0xFFF0,
        0xFFF8, 0x1BCA0, 0x1BCA3, 0x1D173, 0x1D17A,
    ] {
        let c = char::from_u32(u).unwrap();
        assert!(!key_text_is_valid(&format!("a{c}")), "{u:X}");
    }
}

#[test]
fn hidden_set_covers_tags_noncharacters_and_fillers_and_matches_key_text() {
    for u in [
        0xE0000, 0xE0041, 0xE007F, 0xE0080, 0xE00FF, 0xE01F0, 0xE0FFF, 0x13430, 0x1343F, 0xFDD0, 0xFDEF, 0xFFFE,
        0x1FFFF, 0x10FFFF, 0x34F, 0x115F, 0x1160, 0x3164, 0xFFA0, 0x17B4, 0x17B5,
    ] {
        let c = char::from_u32(u).unwrap();
        assert!(is_invisible(c), "{u:X}");
        assert!(!key_text_is_valid(&format!("a{c}")), "{u:X}");
    }
    // The joiners differ on purpose: allowed in key text, rejected in names.
    for c in ['\u{200C}', '\u{200D}'] {
        assert!(is_invisible(c) && key_text_is_valid(&format!("a{c}")));
    }
    assert!(!is_invisible('\u{FE0F}') && !is_invisible('a'));
}

#[test]
fn clip_names_reject_windows_hazards() {
    for bad in [
        "a:b",
        "a<b",
        "a>b",
        "a\"b",
        "a|b",
        "a?b",
        "a*b",
        "C:",
        "name.",
        "name ",
        "CON",
        "con",
        "Nul.txt",
        "aux.tar.gz",
        "COM1",
        "lpt9.txt",
        "COM0",
        "prn ",
        "CON .txt",
        "CONIN$",
        "conout$.txt",
        "CLOCK$",
        "COM\u{B9}",
        "lpt\u{B2}.log",
        ".",
        "a\u{200D}b",
        "a\u{3164}",
        "\u{E0041}x",
    ] {
        assert!(!clip_name_is_valid(bad), "{bad:?}");
    }
    for good in ["console.txt", "COM10", "comma", "LPT", "a b.txt", "conx"] {
        assert!(clip_name_is_valid(good), "{good:?}");
    }
}

#[test]
fn clip_names_must_be_plain_file_names() {
    for good in ["a.txt", "photo (1).png", "日本語.md", ".hidden", "a.b", "a..b"] {
        assert!(clip_name_is_valid(good), "{good:?}");
    }
    let long = "x".repeat(MAX_CLIP_NAME_BYTES + 1);
    for bad in [
        "",
        "..",
        "a/b",
        "a\\b",
        "../x",
        "a\0b",
        "a\nb",
        "a\u{202E}b",
        "a\u{200B}",
        "\u{FEFF}a",
        &long,
    ] {
        assert!(!clip_name_is_valid(bad), "{bad:?}");
    }
    assert!(clip_name_is_valid(&"x".repeat(MAX_CLIP_NAME_BYTES)));
}

#[test]
fn key_text_is_bounded_and_printable() {
    assert!(key_text_is_valid("a") && key_text_is_valid("e\u{301}") && key_text_is_valid("€"));
    assert!(!key_text_is_valid(""));
    assert!(!key_text_is_valid("\n") && !key_text_is_valid("a\u{7f}"));
    assert!(key_text_is_valid(&"x".repeat(MAX_KEY_TEXT_CHARS)));
    assert!(!key_text_is_valid(&"x".repeat(MAX_KEY_TEXT_CHARS + 1)));
}

#[test]
fn partial_frame_needs_more_bytes() {
    let frame = encode_frame(&Control::Key { code: 4, pressed: true }).unwrap();
    for cut in 0..frame.len() {
        assert_eq!(decode_frame::<Control>(&frame[..cut]), Ok(None), "cut at {cut}");
    }
}

#[test]
fn back_to_back_frames_decode_in_order() {
    let a = Control::Key {
        code: 0xE3,
        pressed: true,
    };
    let b = Control::Key {
        code: 0xE3,
        pressed: false,
    };
    let mut buf = encode_frame(&a).unwrap();
    buf.extend(encode_frame(&b).unwrap());
    let (first, used): (Control, usize) = decode_frame(&buf).unwrap().unwrap();
    assert_eq!(first, a);
    assert_eq!(decode_frame::<Control>(&buf[used..]).unwrap().unwrap().0, b);
}

#[test]
fn oversized_length_rejected_without_payload() {
    let len = (MAX_FRAME_LEN as u32 + 1).to_be_bytes();
    assert_eq!(
        decode_frame::<Control>(&len),
        Err(FrameError::TooLarge(MAX_FRAME_LEN + 1))
    );
}

#[test]
fn oversized_message_refuses_to_encode() {
    let msg = Control::Clipboard {
        text: "x".repeat(2 * MAX_FRAME_LEN),
    };
    assert!(matches!(encode_frame(&msg), Err(FrameError::TooLarge(_))));
}

#[test]
fn garbage_payload_is_malformed() {
    assert!(matches!(
        decode_frame::<Control>(&[0, 0, 0, 1, 0xFF]),
        Err(FrameError::Malformed(_))
    ));
}

#[test]
fn trailing_bytes_inside_frame_are_malformed() {
    let mut frame = encode_frame(&Control::Key { code: 4, pressed: true }).unwrap();
    frame.push(0);
    let len = (frame.len() - LEN_PREFIX) as u32;
    frame[..LEN_PREFIX].copy_from_slice(&len.to_be_bytes());
    assert!(matches!(decode_frame::<Control>(&frame), Err(FrameError::Malformed(_))));
}

#[test]
fn motion_round_trips_and_fits_one_small_datagram() {
    let m = Motion {
        seq: u32::MAX,
        x: -1,
        y: 4319,
    };
    let d = encode_motion(&m);
    assert!(d.len() <= 16, "motion datagram is {} bytes", d.len());
    assert_eq!(decode_motion(&d), Some(m));
}

#[test]
fn the_largest_motion_fits_its_one_allocation() {
    let big = Motion {
        seq: u32::MAX,
        x: i32::MIN,
        y: i32::MIN,
    };
    let d = encode_motion(&big);
    assert_eq!((d.len(), d.capacity()), (MAX_MOTION_LEN, MAX_MOTION_LEN));
    assert_eq!(decode_motion(&d), Some(big));
}

#[test]
fn motion_with_trailing_or_missing_bytes_is_malformed() {
    let mut d = encode_motion(&Motion { seq: 1, x: 2, y: 3 });
    assert_eq!(decode_motion(&d[..d.len() - 1]), None);
    d.push(0);
    assert_eq!(decode_motion(&d), None);
}

#[test]
fn seq_gate_drops_stale_and_duplicate() {
    let mut g = SeqGate::default();
    assert!(g.accept(10));
    assert!(!g.accept(10));
    assert!(!g.accept(9));
    assert!(g.accept(12));
    assert!(!g.accept(11));
}

#[test]
fn seq_gate_survives_wraparound() {
    let mut g = SeqGate::default();
    assert!(g.accept(u32::MAX - 1));
    assert!(g.accept(u32::MAX));
    assert!(g.accept(0));
    assert!(g.accept(1));
    assert!(!g.accept(u32::MAX));
}

#[test]
fn pairing_messages_round_trip() {
    for msg in [
        Pairing::Commit { digest: [1; 32] },
        Pairing::Nonce { nonce: [2; 32] },
        Pairing::Reveal { nonce: [3; 32] },
        Pairing::Confirm,
        Pairing::Reject,
    ] {
        let frame = encode_frame(&msg).unwrap();
        assert_eq!(decode_frame::<Pairing>(&frame), Ok(Some((msg, frame.len()))));
    }
}

#[test]
fn seq_gate_new_focus_period_drops_stale_motion() {
    let mut g = SeqGate::default();
    assert!(g.accept(100));
    g.start_at(200);
    assert!(!g.accept(150), "datagram from the previous focus period");
    assert!(g.accept(200));
    assert!(g.accept(201));
}

#[test]
fn seq_gate_start_at_works_on_fresh_gate_and_across_wrap() {
    let mut g = SeqGate::default();
    g.start_at(0);
    assert!(!g.accept(u32::MAX));
    assert!(g.accept(0));
}

/// One frame of every `Control` variant (the shared list plus a `Desk`), each variant at least once.
fn one_of_every_control() -> Vec<Control> {
    let mut all = all_controls();
    all.push(Control::Monitors {
        list: vec![Rect::whole(10, 20)],
    });
    all.push(Control::Desk(Desk {
        version: 3,
        author: PEER,
        screens: vec![DeskScreen {
            peer: PEER,
            name: "main".into(),
            x: -5,
            y: 0,
            w: 10,
            h: 20,
        }],
    }));
    // No wildcard: adding a variant stops this compiling until the list above covers it.
    let index = |c: &Control| match c {
        Control::Hello { .. } => 0,
        Control::Focus { .. } => 1,
        Control::Button { .. } => 2,
        Control::Scroll { .. } => 3,
        Control::Gesture { .. } => 4,
        Control::Key { .. } => 5,
        Control::Desk(_) => 6,
        Control::Clipboard { .. } => 7,
        Control::ClipOffer { .. } => 8,
        Control::ClipGet { .. } => 9,
        Control::ClipCancel { .. } => 10,
        Control::KeyText { .. } => 11,
        Control::Lease(_) => 12,
        Control::Monitors { .. } => 13,
        Control::Phone(_) => 14,
    };
    let seen: std::collections::BTreeSet<_> = all.iter().map(index).collect();
    assert_eq!(seen.len(), 15, "a Control variant has no sample frame");
    all
}

#[test]
fn every_prefix_of_every_frame_needs_more_bytes_and_the_whole_round_trips() {
    for msg in one_of_every_control() {
        let frame = encode_frame(&msg).unwrap();
        for n in 0..frame.len() {
            assert_eq!(decode_frame::<Control>(&frame[..n]), Ok(None), "{msg:?} cut at {n}");
        }
        assert_eq!(decode_frame::<Control>(&frame), Ok(Some((msg, frame.len()))));
    }
}

#[test]
fn a_corrupted_prefix_of_every_frame_never_panics() {
    // Same frames with every payload byte flipped in turn: any outcome but a panic is fine.
    for msg in one_of_every_control()
        .iter()
        .filter(|m| !matches!(m, Control::Lease(_) | Control::Phone(_)))
    {
        let frame = encode_frame(msg).unwrap();
        for i in LEN_PREFIX..frame.len() {
            let mut bad = frame.clone();
            bad[i] ^= 0xFF;
            for n in 0..=bad.len() {
                let _ = decode_frame::<Control>(&bad[..n]);
            }
        }
    }
}

#[test]
fn a_length_above_the_cap_is_refused_even_with_a_short_buffer() {
    for len in [MAX_FRAME_LEN as u32 + 1, u32::MAX] {
        let mut buf = len.to_be_bytes().to_vec();
        buf.extend([0xAA; 7]);
        assert_eq!(
            decode_frame::<Control>(&buf),
            Err(FrameError::TooLarge(len as usize)),
            "len {len}"
        );
    }
    let at_cap = (MAX_FRAME_LEN as u32).to_be_bytes();
    assert_eq!(
        decode_frame::<Control>(&at_cap),
        Ok(None),
        "exactly the cap waits for its payload"
    );
}

#[test]
fn seq_gate_accepts_forward_and_refuses_back_around_the_wrap() {
    let bases = (u32::MAX - 3..=u32::MAX).chain(0..=3);
    for a in bases {
        for d in 1..=3u32 {
            let mut g = SeqGate::default();
            assert!(g.accept(a));
            assert!(g.accept(a.wrapping_add(d)), "{a} then +{d}");
            let mut g = SeqGate::default();
            assert!(g.accept(a));
            assert!(!g.accept(a.wrapping_sub(d)), "{a} then -{d}");
        }
        let mut g = SeqGate::default();
        assert!(g.accept(a));
        assert!(
            g.accept(a.wrapping_add(i32::MAX as u32)),
            "just under half the space is ahead"
        );
        let mut g = SeqGate::default();
        assert!(g.accept(a));
        assert!(
            !g.accept(a.wrapping_add(1 << 31)),
            "exactly half the space is ambiguous: refused"
        );
    }
}

#[test]
fn a_desk_screen_converts_to_its_rect() {
    let screen = DeskScreen {
        peer: PeerId([1; 16]),
        name: "a".into(),
        x: -5,
        y: 7,
        w: 30,
        h: 40,
    };
    assert_eq!(
        Rect::from(&screen),
        Rect {
            x: -5,
            y: 7,
            w: 30,
            h: 40
        }
    );
}

#[test]
fn an_os_id_reads_back_to_the_same_os_and_nothing_else_does() {
    for os in [Os::MacOs, Os::Windows, Os::Linux, Os::Android] {
        assert_eq!(Os::from_id(os.id()), Some(os));
    }
    assert_eq!(Os::Linux.id(), "linux");
    assert_eq!(Os::from_id("MacOS"), None, "ids are exact");
}

#[test]
fn a_deleted_suffix_is_dropped_only_when_the_live_file_exists() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("overdesk");
    let gone = dir.path().join("overdesk (deleted)");
    assert_eq!(
        without_deleted(gone.clone()),
        gone,
        "nothing at the plain path: keep it"
    );
    std::fs::write(&live, b"").unwrap();
    assert_eq!(without_deleted(gone), live);
    assert_eq!(without_deleted(live.clone()), live, "no suffix: unchanged");
}

#[test]
fn scroll_units_become_pixels_and_waits_double_to_a_cap() {
    assert_eq!(ScrollUnit::Pixel.pixels(-7), -7);
    assert_eq!(ScrollUnit::Notch120.pixels(120), PX_PER_NOTCH);
    assert_eq!(ScrollUnit::Notch120.pixels(-60), -PX_PER_NOTCH / 2);
    assert_eq!(
        ScrollUnit::Notch120.pixels(i32::MAX),
        i32::MAX,
        "saturates, never wraps"
    );
    assert_eq!(
        ScrollUnit::Notch120.pixels(-12_000_000),
        -100_000 * PX_PER_NOTCH,
        "exact while it fits"
    );
    let (s, cap) = (std::time::Duration::from_secs, std::time::Duration::from_secs(60));
    assert_eq!(
        [0, 1, 2, 3, 4].map(|n| doubled(s(5), n, cap)),
        [s(5), s(10), s(20), s(40), s(60)]
    );
    assert_eq!(doubled(s(5), 99, cap), cap, "a huge step stays at the cap");
}

#[test]
fn monitors_are_pinned_on_the_wire_and_the_version_and_bit_are_new() {
    let monitors = |list| Control::Monitors { list };
    let r = |x, y, w, h| Rect { x, y, w, h };
    // Frame: 4-byte length, variant 13 (after Lease at 12), the count, then x y w h as varints (x, y zigzag).
    assert_eq!(
        encode_frame(&monitors(vec![r(0, -1, 1920, 1080)])).unwrap(),
        [0, 0, 0, 8, 13, 1, 0, 1, 0x80, 0x0F, 0xB8, 0x08]
    );
    assert_eq!(encode_frame(&monitors(vec![])).unwrap(), [0, 0, 0, 2, 13, 0]);
    assert_eq!((PROTOCOL_VERSION, FEATURE_ARRANGE, MAX_MONITORS), (3, 64, 16));
}

#[test]
fn the_monitor_list_is_capped_on_decode() {
    let list = |n: usize| vec![Rect::whole(1, 1); n];
    let c = Control::Monitors {
        list: list(MAX_MONITORS),
    };
    assert!(matches!(
        decode_frame::<Control>(&encode_frame(&c).unwrap()),
        Ok(Some(_))
    ));
    let empty = Control::Monitors { list: vec![] };
    let p = forged(&empty, &list(MAX_MONITORS + 1));
    assert!(matches!(decode_payload::<Control>(&p), Err(FrameError::Malformed(_))));
}

#[test]
fn the_higher_version_then_the_higher_author_outranks() {
    let desk = |version, author: u8| Desk {
        version,
        author: PeerId([author; 16]),
        screens: vec![],
    };
    assert!(desk(2, 1).outranks(&desk(1, 9)), "version first");
    assert!(!desk(1, 9).outranks(&desk(2, 1)));
    assert!(desk(1, 2).outranks(&desk(1, 1)), "then author");
    assert!(!desk(1, 1).outranks(&desk(1, 2)));
    assert!(!desk(1, 1).outranks(&desk(1, 1)), "equal does not outrank");
}

#[test]
fn phone_is_appended_last_and_capped_on_both_sides() {
    // Frame: 4-byte length, variant 14 (after Monitors at 13), the byte count, the bytes.
    assert_eq!(
        encode_frame(&Control::Phone(vec![1, 2, 200])).unwrap(),
        [0, 0, 0, 5, 14, 3, 1, 2, 200]
    );
    assert_eq!((FEATURE_PHONE, MAX_PHONE_LEN), (128, 4096));
    assert!(encode_frame(&Control::Phone(vec![])).is_err());
    assert!(encode_frame(&Control::Phone(vec![0; MAX_PHONE_LEN + 1])).is_err());
    assert!(encode_frame(&Control::Phone(vec![0; MAX_PHONE_LEN])).is_ok());
    let mut payload = vec![14, 0x81, 0x20]; // varint 4097
    payload.extend(vec![0; MAX_PHONE_LEN + 1]);
    let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
    frame.extend(payload);
    assert!(matches!(decode_frame::<Control>(&frame), Err(FrameError::Malformed(_))));
    assert!(matches!(
        decode_frame::<Control>(&[0, 0, 0, 2, 14, 0]),
        Err(FrameError::Malformed(_))
    ));
}

#[test]
fn an_old_shape_hello_is_unaffected_by_the_phone_bit() {
    let hello = |features| Control::Hello {
        version: PROTOCOL_VERSION,
        peer: PEER,
        name: "a".into(),
        os: Os::Linux,
        width: 1,
        height: 1,
        features,
    };
    let bytes = |c| encode_frame(&c).unwrap();
    // Only the features varint changes: 64 stays one byte, 128 takes two.
    let (old, new) = (
        bytes(hello(FEATURE_ARRANGE)),
        bytes(hello(FEATURE_ARRANGE | FEATURE_PHONE)),
    );
    assert_eq!(
        decode_frame::<Control>(&old).unwrap().unwrap().0,
        hello(FEATURE_ARRANGE)
    );
    assert_eq!(decode_frame::<Control>(&new).unwrap().unwrap().0, hello(192));
}

#[test]
fn an_appimage_counts_only_for_a_program_inside_its_mount_and_named_overdesk() {
    let dir = tempfile::tempdir().unwrap();
    let mount = dir.path().join("mount");
    std::fs::create_dir(&mount).unwrap();
    let inside = mount.join("overdesk");
    let image = dir.path().join("Overdesk-1.2.AppImage");
    std::fs::write(&image, b"").unwrap();
    let real = std::fs::canonicalize(&image).unwrap();
    assert_eq!(appimage_of(&inside, &image, &mount), Some(real));
    // A .deb install started from a terminal that is an AppImage sees the terminal's values.
    assert_eq!(
        appimage_of(std::path::Path::new("/usr/bin/overdesk"), &image, &mount),
        None
    );
    assert_eq!(appimage_of(&inside, &image, std::path::Path::new("")), None);
    assert_eq!(appimage_of(&inside, &image, std::path::Path::new("mount")), None);
    // Another program's AppImage, a missing file, or a link to one, is not ours.
    let other = dir.path().join("Terminal.AppImage");
    std::fs::write(&other, b"").unwrap();
    assert_eq!(appimage_of(&inside, &other, &mount), None);
    assert_eq!(
        appimage_of(&inside, &dir.path().join("Overdesk-9.AppImage"), &mount),
        None
    );
}

#[test]
fn an_appimage_needs_both_variables_to_be_set() {
    let dir = tempfile::tempdir().unwrap();
    let mount = dir.path().join("mount");
    std::fs::create_dir(&mount).unwrap();
    let image = dir.path().join("Overdesk-1.2.AppImage");
    std::fs::write(&image, b"").unwrap();
    let inside = mount.join("overdesk");
    let env = |image: bool, appdir: bool| {
        let (image, mount) = (
            image.then(|| image_os(&dir)),
            appdir.then(|| mount.clone().into_os_string()),
        );
        move |k: &str| if k == "APPIMAGE" { image.clone() } else { mount.clone() }
    };
    fn image_os(dir: &tempfile::TempDir) -> std::ffi::OsString {
        dir.path().join("Overdesk-1.2.AppImage").into_os_string()
    }
    assert_eq!(
        appimage_in(&inside, env(true, true)),
        std::fs::canonicalize(&image).ok()
    );
    assert_eq!(appimage_in(&inside, env(true, false)), None, "no mount named");
    assert_eq!(appimage_in(&inside, env(false, true)), None, "no image named");
}
