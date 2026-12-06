// SPDX-License-Identifier: AGPL-3.0-only
//! Design review only (`--features preview`): render one fixed state, save a screenshot
//! of the window to `OVERDESK_SHOT`, exit; or, with `OVERDESK_PREVIEW_FILM`, play several states in
//! turn with motion on, for recording the window. Never part of a shipped build.

use std::time::Duration;

use iced::Task;
use iced::theme::Mode as ThemeMode;
use overdesk_proto::Rect;
use overdesk_proto::{Os, PeerId};
use overdeskd::Mode;
use overdeskd::controller::{AppState, BlockView, DeskView, NearbyDevice, PeerView, Phase};
use overdeskd::{Block, Placement, Side};

use crate::Message;

/// The fixed state named by `which`, and the permission flags to show (if the
/// permissions screen is wanted instead).
pub fn state(which: &str) -> (AppState, Option<(bool, bool)>) {
    let peer = PeerId([2; 16]);
    let r = |x, y, w, h| Rect { x, y, w, h };
    // This computer: a laptop screen and a larger monitor beside it. The other: two monitors, above them.
    let mine = Block::new(vec![r(0, 0, 1512, 982), r(1512, -229, 2560, 1440)]).unwrap();
    let theirs = Block::new(vec![r(0, 0, 1920, 1080), r(1920, 0, 1920, 1080)]).unwrap();
    let place = Placement {
        mine: 1,
        side: Side::Above,
        theirs: 0,
        offset: 320,
    };
    let at = place.origin(&mine, &theirs).unwrap();
    let moved = |b: &Block, by: (i32, i32)| {
        b.monitors()
            .iter()
            .map(|m| r(m.x + by.0, m.y + by.1, m.w, m.h))
            .collect::<Vec<_>>()
    };
    let block = |id, name: &str, os, monitors, online, placement| BlockView {
        id,
        name: name.into(),
        os: Some(os),
        monitors,
        online,
        placement,
    };
    let lone = block(
        PeerId([1; 16]),
        "MacBook Pro",
        Os::MacOs,
        moved(&mine, (0, 0)),
        true,
        None,
    );
    let desk_with = |id, name, os, online| DeskView {
        me: lone.clone(),
        other: Some(block(id, name, os, moved(&theirs, at), online, Some(place))),
    };
    let desk = desk_with(peer, "DESKTOP-7Q2K4LM", Os::Windows, true);
    let connected = |mode| Phase::Connected {
        peer: PeerView {
            id: peer,
            name: "DESKTOP-7Q2K4LM".into(),
            os: Os::Windows,
            features: 0,
        },
        mode,
    };
    let (phase, desk, perms) = match which {
        "permissions" => (Phase::Idle, None, Some((true, false))),
        "connecting" => (Phase::Connecting { host: "192.168.1.50".into(), inbound: false }, None, None),
        "pairing" => (Phase::Pairing { peer: "192.168.1.50".into(), code: 382930 }, None, None),
        "local" => (connected(Mode::Local), Some(desk), None),
        "idle-three" => {
            // Three monitors beside a small laptop that is paired but away.
            let big = Block::new(vec![r(0, 0, 1920, 1080), r(1920, 0, 2560, 1440), r(4480, 0, 1920, 1080)]).unwrap();
            let laptop = Block::new(vec![r(0, 0, 1440, 900)]).unwrap();
            let p = Placement { mine: 1, side: Side::Below, theirs: 0, offset: 400 };
            let at = p.origin(&big, &laptop).unwrap();
            let me = block(PeerId([1; 16]), "Workstation", Os::Windows, moved(&big, (0, 0)), true, None);
            let other = block(PeerId([3; 16]), "MacBook Air", Os::MacOs, moved(&laptop, at), true, Some(p));
            (Phase::Idle, Some(DeskView { me, other: Some(other) }), None)
        }
        "idle-alone" => (Phase::Idle, Some(DeskView { me: lone.clone(), other: None }), None),
        "idle" | "idle-desk" => (Phase::Idle, Some(desk_with(PeerId([3; 16]), "Mac Studio", Os::MacOs, false)), None),
        "driving" => (connected(Mode::Driving), Some(desk), None),
        "driven" => (connected(Mode::Driven), Some(desk), None),
        "lost" => (Phase::Lost { peer: "DESKTOP-7Q2K4LM".into() }, None, None),
        "error" => (Phase::Error("Couldn't connect: timed out. Check that Overdesk is open on the other computer and that both are on the same network.".into()), None, None),
        _ => (Phase::Idle, None, None),
    };
    let state = AppState {
        address: Some("0.0.0.0:24801".parse().unwrap()),
        phase,
        desk,
        pairing_open: which == "pairing-open",
        nearby: if which == "idle" {
            vec![
                NearbyDevice {
                    id: PeerId([3; 16]),
                    name: "Mac Studio".into(),
                    os: Os::MacOs,
                    address: "192.168.1.20:24801".parse().unwrap(),
                    paired: true,
                },
                NearbyDevice {
                    id: PeerId([4; 16]),
                    name: "DESKTOP-7Q2K4LM".into(),
                    os: Os::Windows,
                    address: "192.168.1.50:24801".parse().unwrap(),
                    paired: false,
                },
                NearbyDevice {
                    id: PeerId([5; 16]),
                    name: "Living room TV".into(),
                    os: Os::Android,
                    address: "192.168.1.60:24801".parse().unwrap(),
                    paired: true,
                },
                NearbyDevice {
                    id: PeerId([6; 16]),
                    name: "Projector".into(),
                    os: Os::Android,
                    address: "192.168.1.61:24801".parse().unwrap(),
                    paired: false,
                },
            ]
        } else {
            vec![]
        },
        ..AppState::new("MacBook Pro".into(), Os::MacOs)
    };
    (state, perms)
}

/// An edition that is only a licence row, to preview.
struct Licence(Option<String>);

impl crate::Extension for Licence {
    fn licensing(&self) -> bool {
        true
    }
    fn licensed_to(&self) -> Option<&str> {
        self.0.as_deref()
    }
    fn activate(&self) -> Option<crate::ActivationStart> {
        Some(crate::ActivationStart {
            url: "https://overdesk.org/activate".into(),
            code: "AB12-CD34".into(),
            done: Box::pin(std::future::pending()),
        })
    }
    fn pro(&self) -> bool {
        std::env::var_os("OVERDESK_PREVIEW_PRO").is_some()
    }
}

/// The licence row to preview for `which`, if it is a licence state.
pub fn edition(which: &str) -> Option<std::sync::Arc<dyn crate::Extension>> {
    (matches!(which, "licence" | "licence-error" | "licensed") || std::env::var_os("OVERDESK_PREVIEW_PRO").is_some())
        .then(|| {
            std::sync::Arc::new(Licence((which == "licensed").then(|| "ada@example.org".into()))) as std::sync::Arc<_>
        })
}

/// Light, or dark when `OVERDESK_PREVIEW_THEME=dark`.
pub fn theme() -> ThemeMode {
    if std::env::var("OVERDESK_PREVIEW_THEME").as_deref() == Ok("dark") {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    }
}

/// Waits for the first frames, screenshots the window, writes a PNG, exits. With
/// `OVERDESK_PREVIEW_TABS=n`, presses Tab n times first, to show where the focus ring lands.
pub fn shoot() -> Task<Message> {
    let tabs: usize = std::env::var("OVERDESK_PREVIEW_TABS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    // Give the window time to lay out and paint before capturing it.
    Task::batch((0..tabs).map(|_| Task::done(Message::Tab(false)))).chain(
        Task::future(tokio::time::sleep(Duration::from_millis(900)))
            .then(|_| iced::window::latest())
            .then(|id| match id {
                Some(id) => iced::window::screenshot(id).map(Message::Shot),
                None => Task::none(),
            }),
    )
}

/// `OVERDESK_PREVIEW_FILM="state:seconds,..."`: the states to show in turn and how long each is held.
/// A malformed step is left out.
pub fn film() -> Option<Vec<(String, Duration)>> {
    let spec = std::env::var("OVERDESK_PREVIEW_FILM").ok()?;
    let steps = spec.split(',').filter_map(|step| {
        let (which, secs) = step.trim().split_once(':')?;
        Some((which.to_owned(), Duration::try_from_secs_f64(secs.parse().ok()?).ok()?))
    });
    Some(steps.collect())
}

/// Waits out step `i` of `film`, then asks for the next one.
pub fn next(film: &[(String, Duration)], i: usize) -> Task<Message> {
    let hold = film.get(i).map_or(Duration::ZERO, |(_, d)| *d);
    Task::future(tokio::time::sleep(hold)).map(move |()| Message::Film(i + 1))
}

/// Writes the screenshot as a PNG to `OVERDESK_SHOT` and exits.
pub fn save(shot: iced::window::Screenshot) -> ! {
    let path = std::env::var("OVERDESK_SHOT").unwrap_or_else(|_| "overdesk-preview.png".into());
    let file = std::fs::File::create(&path).expect("create screenshot");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), shot.size.width, shot.size.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .expect("png header")
        .write_image_data(&shot.rgba)
        .expect("png data");
    std::process::exit(0)
}
