// SPDX-License-Identifier: AGPL-3.0-only
//! What the app draws: the screens, their rows and buttons, and the banners above them.

use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::OnceLock;

use crate::host::HostMsg;
use iced::theme::Mode as ThemeMode;
use iced::widget::{Space, canvas, column, container, image, row, scrollable, stack, text, text_input};
use iced::{Alignment, Element, Fill, Length, Padding, Theme};
use overdesk_proto::{Os, PeerId};
use overdeskd::Mode;
use overdeskd::controller::{AppState, BlockView, Command, DeskView, PeerView, Phase};
use overdeskd::gestures::GestureAction;
use overdeskd::gestures::{self, Trigger};

use super::form::Activation;
use super::{App, Extension, Message, Permission, Screen, backdrop, moves::Moves, style};
use crate::ext::{Ctx, Msg, Request, Slot};
use crate::kit::{
    Arranger, Fade, Motion, aside, banner, big, bold, button, cancel, device_card, digits, dot, field, forget_row,
    forgot_line, keyed_column, live, muted, named, named_quiet, nudges, os_word, row_fx, small, subtitle, ticked,
    title, wide,
};
use crate::motion::Fx;
use crate::rows::Listed;
use crate::sys::mid;

/// The wordmark lockup for light backdrops, cut from `04_light_lockup.png` with its card
/// background removed (`assets/brand/lockup-light.png`).
const LOCKUP_LIGHT: &[u8] = include_bytes!("../../../assets/brand/lockup-light.png");
/// The wordmark lockup for dark backdrops, cut from `05_dark_lockup.png` with its card
/// background removed (`assets/brand/lockup-dark.png`).
const LOCKUP_DARK: &[u8] = include_bytes!("../../../assets/brand/lockup-dark.png");
/// Decoded lockups (light, dark), shared across frames.
static LOCKUPS: [OnceLock<image::Handle>; 2] = [OnceLock::new(), OnceLock::new()];
/// How far content is pushed down to clear the macOS traffic lights in the merged title bar.
const TITLE_BAR: f32 = 30.0;

impl App {
    /// The backdrop, with the current screen on top: the logo as hero, or on the connected
    /// screen a compact header above the Desk map.
    pub(super) fn view(&self) -> Element<'_, Message> {
        let body: Element<'_, Message> = match &self.screen {
            Screen::Permissions {
                input_monitoring,
                accessibility,
            } => permissions_view(*input_monitoring, *accessibility, self.late_start),
            Screen::Starting => live(Motion::new(text("Starting…").style(muted)).heading(1)),
            Screen::Failed(e) => column![
                live(
                    column![
                        title("Something went wrong"),
                        text(e.as_str()).style(muted).align_x(Alignment::Center),
                    ]
                    .spacing(10)
                    .align_x(Alignment::Center)
                ),
                Space::new().height(12),
                row![
                    big("Try again")
                        .id(RETRY_BUTTON)
                        .style(style::primary)
                        .on_press(Message::Retry),
                    big("Quit").style(style::secondary).on_press(Message::Quit),
                ]
                .spacing(10),
                // A downloaded update may be what mends the start, so its button is here too.
                self.status_line(),
                help_buttons(),
            ]
            .spacing(10)
            .align_x(Alignment::Center)
            .into(),
            Screen::Running { state, .. } => {
                let view = self.running_view(state);
                column![
                    banner_slot(self.ext_view(Slot::Banner, state, None)),
                    banner_slot(
                        state
                            .notice
                            .as_ref()
                            .map(|n| banner(n, Message::Send(Command::DismissNotice)))
                    ),
                    view
                ]
                .into()
            }
        };
        let body: Element<'_, Message> = column![
            banner_slot(self.notice.as_ref().map(|n| banner(n, Message::DismissNotice))),
            body
        ]
        .into();
        let connected = matches!(
            &self.screen,
            Screen::Running {
                state: AppState {
                    phase: Phase::Connected { .. },
                    ..
                },
                ..
            }
        );
        // The brand lockup crowns every screen, at its native size so it reads as the logo
        // it is: the light lockup on light backdrops, the dark lockup on dark ones.
        let (lockup, (w, h)) = lockup(self.theme);
        let mark = image(lockup).width(w).height(h);
        // Pro says so beside the logo, so the user always knows which edition is running.
        let top: Element<'_, Message> = if self.pro {
            let pro = text("PRO").size(12).font(bold()).style(|t: &Theme| text::Style {
                color: Some(style::accent(t)),
            });
            container(
                row![mark, container(pro).padding([2, 8]).style(style::badge)]
                    .spacing(12)
                    .align_y(Alignment::Center),
            )
            .center_x(Fill)
            .into()
        } else {
            container(mark).center_x(Fill).into()
        };
        // The page scrolls under the fixed logo when it is taller than the window. The scroll area spans
        // the window, so its bar sits in the right margin, clear of the content, and stays visible
        // (an affordance for everyone, not hidden for looks).
        let body = scrollable(container(container(body).max_width(560)).center_x(Fill))
            .id(crate::focus::PAGE)
            .on_scroll(|v| Message::Scrolled(v.absolute_offset().y))
            .width(Fill)
            .direction(scrollable::Direction::Vertical(
                scrollable::Scrollbar::new().width(6).scroller_width(6),
            ))
            .style(style::scrollbar);
        let page = column![top, Space::new().height(if connected { 20 } else { 22 }), body]
            .width(Fill)
            .align_x(Alignment::Center);
        // A change of screen fades in over the backdrop, with a short slide.
        let fade = self.changed.map(|since| Fade {
            since,
            out: false,
            slide: 6.0,
            scroll: 0.0,
        });
        let page = container(page)
            .padding(iced::Padding {
                top: TITLE_BAR + 6.0,
                right: 32.0,
                bottom: 24.0,
                left: 32.0,
            })
            .center_x(Fill)
            .height(Fill)
            .align_y(iced::alignment::Vertical::Center);
        stack![
            canvas(backdrop::Backdrop).width(Fill).height(Fill),
            Motion::new(page).fade(fade)
        ]
        .into()
    }

    /// The screen for each controller phase.
    fn running_view<'a>(&'a self, state: &'a AppState) -> Element<'a, Message> {
        let me = mid(&state.name);
        // The page of a connected session carries the gesture choices; no other page has them.
        let gestures = match &state.phase {
            Phase::Connected { peer, .. } => self
                .gestures_mac(Some(peer))
                .map(|mac| self.gestures_section(Some(mac))),
            _ => None,
        };
        if let Some(page) = self.ext_view(Slot::Page, state, gestures) {
            return page;
        }
        match &state.phase {
            Phase::Idle => self.idle_view(state),
            // By address only, for the reason Pairing gives below: a paired device's announced address is
            // no proof either.
            Phase::Connecting { host, .. } => status_page(
                format!("Connecting to the other computer ({host})…"),
                "Waiting for the other computer to answer.",
                cancel(big("Cancel").id(STATUS_ACTION)),
            ),
            // By address only: a stranger can announce a paired device's address, so no name is matched to it.
            Phase::Pairing { peer, code } => self.pairing_view(&format!("the other computer ({peer})"), *code),
            Phase::Connected { peer, mode } => self.connected_view(state, peer, *mode),
            Phase::Lost { peer } => status_page(
                format!("Lost connection to {peer}"),
                format!("Your keyboard and mouse are back on {me}. Overdesk will keep trying."),
                cancel(big("Done").id(STATUS_ACTION)),
            ),
            Phase::Error(message) => status_page(
                "That didn't work",
                message.as_str(),
                big("OK")
                    .id(STATUS_ACTION)
                    .style(style::primary)
                    .on_press(Message::Send(Command::Disconnect)),
            ),
        }
    }

    /// What the build's extension shows in `slot`, if it shows anything there. `gestures` are the page's
    /// gesture choices, which the extension's page places.
    fn ext_view<'a>(
        &'a self,
        slot: Slot,
        state: &'a AppState,
        gestures: Option<Element<'a, Message>>,
    ) -> Option<Element<'a, Message>> {
        let ui = self.ext_ui()?;
        let mut cx = Ctx::new(state, self.ext_state.as_deref(), self.phase);
        if let Some(g) = gestures {
            cx = cx.with_gestures(g.map(Msg));
        }
        ui.view(slot, &cx).map(|e| e.map(|m| m.0))
    }

    /// Whether the build's extension shows a page of its own in place of the app's.
    pub(super) fn on_ext_page(&self) -> bool {
        matches!(&self.screen, Screen::Running { state, .. } if self.ext_view(Slot::Page, state, None).is_some())
    }

    /// The pairing code both screens must show, and the user's answer to it.
    fn pairing_view<'a>(&self, peer: &str, code: u32) -> Element<'a, Message> {
        let answer = |matches| Message::Send(Command::Answer { code, matches });
        column![
            // Live: the screen replaces the one in front of the user, who must be told a code needs checking.
            live(
                column![
                    title("Check the code"),
                    subtitle(format!("Make sure {peer} shows the same code before you continue.")),
                    Space::new().height(18),
                    digits(text(code_text(code)).size(56).font(bold()), &code_text(code)),
                ]
                .spacing(6)
                .align_x(Alignment::Center)
            ),
            Space::new().height(18),
            if self.answered == Some(code) {
                // Cancel stays: the other person may never answer.
                Element::from(
                    column![
                        live(subtitle(format!("Waiting for {peer} to confirm…"))),
                        cancel(wide("Cancel").id(STATUS_ACTION)),
                    ]
                    .spacing(10)
                    .align_x(Alignment::Center),
                )
            } else {
                row![
                    wide("Codes match").style(style::primary).on_press(answer(true)),
                    wide("Cancel")
                        .id(STATUS_ACTION)
                        .style(style::secondary)
                        .on_press(answer(false)),
                ]
                .spacing(10)
                .into()
            },
        ]
        .spacing(6)
        .align_x(Alignment::Center)
        .into()
    }

    /// The Desk map with its status line and Disconnect.
    fn connected_view<'a>(&'a self, state: &'a AppState, peer: &'a PeerView, mode: Mode) -> Element<'a, Message> {
        let me = mid(&state.name);
        let name = peer.name.as_str();
        let (status, hint) = crate::kit::status_lines(me, name, mode, overdeskd::escape_chord(state.os));
        let mac = self.gestures_mac(Some(peer));
        column![
            // Leaves room for the gesture choices.
            self.desk_view(state, mode, if mac.is_some() { 150 } else { 220 }, false),
            Space::new().height(16),
            live(Motion::new(text(status).size(17).font(bold())).heading(2)),
            live(text(hint).style(muted)),
            Space::new().height(12),
            self.gestures_section(mac),
            Space::new().height(6),
            row![
                column![
                    named_quiet(Some(peer.os), text(name).font(bold())),
                    row![
                        dot::<Message>(),
                        text(format!("{}, connected", os_word(peer.os))).style(muted)
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                ]
                .spacing(2)
                // What Disconnect leaves: a long name wraps instead of squeezing it.
                .width(Fill),
                cancel(big("Disconnect")),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        ]
        .spacing(4)
        .into()
    }

    /// The Mac the gesture choices are about, if the section shows now.
    fn gestures_mac<'a>(&'a self, peer: Option<&'a PeerView>) -> Option<&'a str> {
        let connected = peer
            .filter(|p| gestures::reports_pointing(p.os, p.features))
            .map(|p| p.name.as_str());
        // Borrowed, so the name is not copied every frame.
        gestures::has_picker()
            .then(|| connected.or(self.gestures.seen.as_deref()))
            .flatten()
    }

    /// "Gestures from <Mac>": what each gesture of its Magic Mouse or trackpad does here. Free
    /// only says it needs Pro, because the Mac's Pro link is what sends gestures.
    fn gestures_section<'a>(&'a self, mac: Option<&'a str>) -> Element<'a, Message> {
        let Some(mac) = mac else {
            return Space::new().into();
        };
        // The picker exists only for a Mac's gestures, so the mark is Apple's.
        let title = named(
            Some(Os::MacOs),
            Motion::new(text(format!("Gestures from {mac}")).size(14).font(bold())).heading(2),
        );
        if !self.pro {
            return column![title, aside("Gestures need Overdesk Pro.")].spacing(2).into();
        }
        let desktop = gestures::desktop();
        // Built once for the run (the desktop never changes), shared by every frame.
        static CHOICES: OnceLock<Vec<GestureAction>> = OnceLock::new();
        let choices = CHOICES.get_or_init(|| desktop.actions());
        let mut section = column![title, aside("Press a choice to change it.")].spacing(4);
        for t in Trigger::ALL {
            let open = self.picking == Some(t);
            let action = self.gestures.map.get(t, desktop).label(desktop);
            section = section.push(
                row![
                    aside(t.label()).width(170),
                    small(action)
                        .id(gesture_id(t))
                        .named(format!("{}: {action}", t.label()))
                        .expanded(open)
                        .style(style::segment(open))
                        .on_press(Message::PickGesture((!open).then_some(t))),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
            if open {
                // Every choice is a button, so the list works from the keyboard as well as the mouse.
                let current = self.gestures.map.get(t, desktop);
                let options = choices.iter().map(|&a| {
                    let label = a.label(desktop);
                    small(ticked(label, a == current))
                        .style(style::segment(a == current))
                        .selected(a == current)
                        .on_press(Message::Gesture(t, a))
                        .into()
                });
                section = section.push(row(options).spacing(6).wrap());
            }
        }
        section.into()
    }

    /// A quiet line, only while the build's extension publishes one; said politely when its text changes. It is always
    /// one child of the page, with the 8 px above and below it in the slot, so the controls after it keep their keyboard
    /// focus when it appears.
    fn status_line(&self) -> Element<'_, Message> {
        let Some(line) = &self.status else {
            return Space::new().height(8).into();
        };
        let mut status = row![live(aside(line.text.as_str()))]
            .spacing(10)
            .align_y(Alignment::Center);
        if let Some((label, enabled)) = &line.button {
            status = status.push(
                small(label.as_str())
                    .style(style::secondary)
                    .on_press_maybe((*enabled).then_some(Message::Host(HostMsg::ExtensionButton))),
            );
        }
        column![Space::new().height(8), status, Space::new().height(8)]
            .spacing(6)
            .align_x(Alignment::Center)
            .into()
    }

    /// "Pair a device": the desk, the computers found on the network, and a collapsed fallback for typing an address.
    fn idle_view<'a>(&'a self, state: &'a AppState) -> Element<'a, Message> {
        let me = mid(&state.name);
        let mut page = column![
            title("Pair a device"),
            subtitle(format!("Share {me}'s keyboard and mouse with another computer.")),
            if let Some(name) = self.forget.said() {
                // Said once the row is gone, so a screen reader hears that the Forget worked; the slot is the same one.
                live(aside(forgot_line(name)))
            } else if state.pairing_open {
                // Pairing is only open while this window is focused: say so, so a code prompt is no surprise.
                live(text("Ready to pair").size(13).style(style::teal))
            } else {
                Space::new().height(16).into() // the line's height, so the page does not jump
            },
            Space::new().height(10),
            self.desk_view(state, Mode::Local, 180, true),
            Space::new().height(6),
            column![
                row![
                    Motion::new(text("Nearby devices").font(bold())).heading(2),
                    self.found_line()
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                self.nearby_view(state)
            ]
            .spacing(8)
            .width(Fill),
            self.paired_view(state),
            self.address_view(state),
            // Always one child each, so a slot that comes and goes moves nothing after it and the focus stays put.
            self.ext_view(Slot::Phones, state, None)
                .unwrap_or_else(|| Space::new().into()),
            self.licence_row(),
        ]
        .spacing(6)
        .align_x(Alignment::Center);
        page = page.push(self.status_line());
        // Quiet and last: a setting, not part of pairing.
        let login = if self.login {
            "Open at login: On"
        } else {
            "Open at login: Off"
        };
        let mut settings = row![
            small(login)
                .named(login) // as shown, so a spoken "click Open at login: Off" finds it
                .id("login") // the name changes with the state, the control stays one
                .switch(self.login)
                .style(style::segment(self.login))
                .on_press(Message::Host(HostMsg::ToggleLogin))
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        settings = settings.push(help_buttons());
        if let Some(e) = &self.login_error {
            settings = settings.push(live(aside(e.as_str())));
        }
        // The extension's row (Pro's proxy) joins the settings in one child, so its coming and going moves nothing.
        let slot = self.ext_view(Slot::Settings, state, None);
        page = page.push(
            column![
                settings,
                slot.map_or_else(
                    || Element::from(Space::new()),
                    |e| column![Space::new().height(6), e].align_x(Alignment::Center).into()
                )
            ]
            .align_x(Alignment::Center),
        );
        page = page.push(self.gestures_section(self.gestures_mac(None)));
        page.into()
    }

    /// The licence row of a build that has one, else an empty space.
    fn licence_row<'a>(&'a self) -> Element<'a, Message> {
        // Previews of the Pro app are for showing Pro in use, so they leave out the licence row.
        let pro_preview = cfg!(feature = "preview") && self.ext.as_ref().is_some_and(|e| e.ui().is_some());
        match self.ext.as_deref().filter(|e| e.licensing() && !pro_preview) {
            Some(ext) => self.licence_view(ext),
            None => Space::new().into(),
        }
    }

    /// How many devices are nearby, as a live line beside the heading: a screen reader says when the computer the user
    /// is waiting for appears. Nothing (but the same slot) while there is none.
    fn found_line<'a>(&self) -> Element<'a, Message> {
        match self.shown.iter().filter(|l| !l.leaving).count() {
            0 => Space::new().into(),
            1 => live(aside("1 device found")),
            n => live(aside(format!("{n} devices found"))),
        }
    }

    /// The computers heard on the network, one row each, or a waiting message; then the extension's row.
    fn nearby_view<'a>(&'a self, state: &'a AppState) -> Element<'a, Message> {
        // Keyed by device: iced matches focus state by position, so a device appearing or leaving above
        // would otherwise hand its focus ring to the next one. The extension's row has the `None` key.
        let mut rows: Vec<(Option<PeerId>, Element<'a, Message>)> = self
            .shown
            .iter()
            .map(|l| (Some(l.dev.id), self.nearby_row(l, state)))
            .collect();
        rows.extend(self.ext_view(Slot::Nearby, state, None).map(|e| (None, e)));
        // The message keeps its place when it is empty: the rows below hold on to their focus by position.
        let waiting: Element<'a, Message> = if self.shown.is_empty() {
            column![
                text("Looking for computers on your network…").font(bold()),
                text("Open Overdesk on your other computer. It will appear here.").style(muted),
            ]
            .spacing(4)
            .padding(Padding::ZERO.bottom(if rows.is_empty() { 0.0 } else { 10.0 }))
            .width(Fill)
            .align_x(Alignment::Center)
            .into()
        } else {
            Space::new().into()
        };
        column![waiting, keyed_column(rows, 10.0)].width(Fill).into()
    }

    /// One nearby device: its glyph, name, state, and Connect or Pair (and Forget when paired).
    fn nearby_row<'a>(&'a self, l: &'a Listed, state: &AppState) -> Element<'a, Message> {
        let d = &l.dev;
        // One that is fading in or out; a leaving one offers nothing to press.
        let fade = Fade {
            since: l.since,
            out: l.leaving,
            slide: 0.0,
            scroll: self.scroll,
        };
        let confirming = self.forget.asking() == Some(d.id) && !l.leaving;
        let (verb, key) = (if d.paired { "Connect" } else { "Pair" }, d.id.to_hex());
        let go = button(text(verb))
            .id(format!("{}:{key}", verb.to_lowercase()))
            .named(format!("{verb}, {}", d.name))
            .padding([8, 20])
            .style(style::primary)
            .on_press_maybe((!l.leaving).then(|| {
                Message::Send(Command::Connect {
                    address: d.address,
                    side: None, // the saved place, or the default for a computer not placed yet
                    // Hold a paired device to its pinned identity; a first pairing has none.
                    expect: d.paired.then_some(d.id),
                })
            }));
        // A paired device can be forgotten: unpaired and taken off the Desk.
        let forget = (d.paired && !l.leaving).then(|| forget_row(&d.name, confirming, d.id, forget_messages(d.id)));
        let initial = match d.os {
            Os::Windows => 'W',
            Os::MacOs => 'M',
            _ => d.name.chars().next().map_or(' ', |c| c.to_ascii_uppercase()),
        };
        device_card(
            initial,
            named_quiet(Some(d.os), text(d.name.as_str()).font(bold())),
            os_word(d.os),
            d.paired,
            forget,
            // Asking first: the row offers only the answer to the question.
            (!confirming).then(|| match d.paired && !l.leaving {
                // Not on a leaving row: it is offline by now, so the paired list may draw the same id.
                true => row![show_button(state, d.id, &d.name), go].spacing(8).into(),
                false => go.into(),
            }),
            Some(fade),
        )
    }

    /// The collapsed "Enter an address instead" fallback and, when open, the address field.
    fn address_view<'a>(&'a self, state: &'a AppState) -> Element<'a, Message> {
        let connect = button(text("Connect")).padding([9, 22]).style(style::primary);
        let typed = !self.form.address.trim().is_empty();
        // An extension may read more than this app does (it is asked on Connect), so any text enables it.
        let readable = self.form.target().is_some() || (typed && self.ext_ui().is_some());
        let connect = if readable {
            connect.on_press(Message::Connect)
        } else {
            connect
        };
        let mut fallback = column![
            small(if self.form.open {
                "Hide address"
            } else {
                "Enter an address instead"
            })
            .id(ADDRESS_TOGGLE)
            .expanded(self.form.open)
            .style(style::secondary)
            .on_press(Message::ToggleAddress)
        ]
        .spacing(10)
        .align_x(Alignment::Center);
        if self.form.open {
            if let Some(line) = address_line(state.address, self.form.lan_ip) {
                fallback = fallback.push(aside(line));
            }
            fallback = fallback.push(aside("Address of the other computer"));
            fallback = fallback.push(
                row![
                    field(
                        text_input("192.168.1.50", &self.form.address)
                            .on_submit(Message::Connect)
                            .padding(10)
                            .style(style::field),
                        &self.form.address,
                        Message::Address
                    ),
                    connect
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
            // Text that is not an address (and that no extension took): say what is expected.
            if typed && self.form.target().is_none() && (self.ext_ui().is_none() || self.form.declined) {
                fallback = fallback.push(live(aside("Type an IPv4 address like 192.168.1.50")));
            }
            fallback = fallback.extend(self.ext_view(Slot::Address, state, None));
        }
        fallback.into()
    }
}

impl App {
    /// "Paired devices": the paired ones that are neither nearby nor connected, collapsed by
    /// default, each with a Forget that asks first. Empty when there are none.
    fn paired_view<'a>(&'a self, state: &'a AppState) -> Element<'a, Message> {
        let connected = |id| matches!(&state.phase, Phase::Connected { peer, .. } if peer.id == id);
        let away: Vec<_> = state.paired.iter().filter(|d| !d.online && !connected(d.id)).collect();
        if away.is_empty() {
            return Space::new().into();
        }
        let toggle = small(format!(
            "{} paired devices ({})",
            if self.show_paired { "Hide" } else { "Show" },
            away.len()
        ))
        .id(PAIRED_TOGGLE)
        .expanded(self.show_paired)
        .style(style::secondary)
        .on_press(Message::TogglePaired);
        let mut section = column![toggle].spacing(8).align_x(Alignment::Center).width(Fill);
        if self.show_paired {
            // Keyed: a device that comes online leaves this list, and would otherwise hand its focus to the next one.
            let rows = away.into_iter().map(|d| {
                let action = forget_row(&d.name, self.forget.asking() == Some(d.id), d.id, forget_messages(d.id));
                let action = row![show_button(state, d.id, &d.name), action]
                    .spacing(8)
                    .align_y(Alignment::Center);
                let row = row_fx(
                    container(
                        row![
                            // Fills, so the buttons are measured first and a long name wraps in what they leave.
                            row![
                                named_quiet(d.os, text(d.name.as_str()).font(bold())),
                                text(d.os.map_or("", os_word)).style(muted),
                            ]
                            .spacing(14)
                            .align_y(Alignment::Center)
                            .width(Fill)
                            .wrap(),
                            action
                        ]
                        .spacing(14)
                        .align_y(Alignment::Center),
                    )
                    .padding([10, 16])
                    .width(Fill)
                    .style(style::panel),
                    None,
                );
                (d.id, row)
            });
            section = section.push(keyed_column(rows, 8.0));
        }
        section.into()
    }

    /// The "Overdesk Pro" row: the licensee, a restart prompt after activating, the wait for the
    /// browser, or the Activate Pro button.
    fn licence_view<'a>(&'a self, ext: &'a dyn Extension) -> Element<'a, Message> {
        // Every row wraps: a button the words leave no room for goes below them, at its full size.
        let pair = |a: Element<'a, Message>, b: Element<'a, Message>| -> Element<'a, Message> {
            row![a, b]
                .spacing(10)
                .align_y(Alignment::Center)
                .wrap()
                .align_x(Alignment::Center)
                .into()
        };
        let saving = matches!(self.licence, Activation::Waiting { saving: true, .. });
        let (waiting, failed, link, copied) = match &self.licence {
            Activation::Activated => {
                return pair(
                    live(aside("Overdesk Pro is activated")),
                    small("Restart to finish")
                        .id(LICENCE_BUTTON)
                        .style(style::primary)
                        // Not `Relaunch`: the controller first saves what was just moved and says goodbye.
                        .on_press(Message::Host(HostMsg::Request(Request::Restart)))
                        .into(),
                );
            }
            // While saving the browser is done with, so its link goes.
            Activation::Waiting { link, copied, .. } => {
                (true, None, (!saving).then_some(link.as_str()), *copied && !saving)
            }
            Activation::Failed(e) => (false, Some(e.as_str()), None, false),
            Activation::Idle => (false, None, None, false),
        };
        let main: Element<'a, Message> = match (waiting, ext.licensed_to()) {
            (true, _) => row![
                live(aside(if saving {
                    "Saving your licence. This can no longer be cancelled."
                } else {
                    "Finish in your browser: sign in and approve this computer."
                })),
                small("Cancel")
                    .id(LICENCE_BUTTON)
                    .style(style::secondary)
                    .on_press_maybe((!saving).then_some(Message::CancelActivate)),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .wrap()
            .align_x(Alignment::Center)
            .into(),
            // Pro on: nothing to do here. Another account means removing this computer on overdesk.org first.
            (false, Some(_)) if ext.pro() => aside("Overdesk Pro is active").into(),
            // Activate again: a licence that is not running, such as a computer removed from it.
            (false, Some(_)) => pair(
                aside("Overdesk Pro isn't active on this computer").into(),
                small("Activate again")
                    .id(LICENCE_BUTTON)
                    .style(style::secondary)
                    .on_press(Message::Activate)
                    .into(),
            ),
            (false, None) => pair(
                small("Activate Pro")
                    .id(LICENCE_BUTTON)
                    .style(style::primary)
                    .on_press(Message::Activate)
                    .into(),
                aside("Sign in with the email you bought Pro with").into(),
            ),
        };
        // Always a column, so a failed activation does not swap the row's kind and drop its focus.
        let lines: Vec<Element<'a, Message>> = [
            failed.map(|e| live(aside(e))),
            link.map(|url| {
                row![
                    // What the button leaves; a link is one long word, which breaks between any two letters.
                    live(
                        aside(format!("If the browser did not open, open {url} to activate."))
                            .width(Fill)
                            .wrapping(text::Wrapping::WordOrGlyph)
                    ),
                    small("Copy link")
                        .style(style::secondary)
                        .on_press(Message::CopyLink(url.to_owned())),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into()
            }),
            copied.then(|| live(aside("Link copied"))),
        ]
        .into_iter()
        .flatten()
        .collect();
        let gap = if lines.is_empty() { 0 } else { 4 };
        column![main, column(lines).spacing(4)].spacing(gap).into()
    }
}

/// "Show on desk" for the paired computer `id`: the idle desk shows it, ticked when it is the one shown.
fn show_button<'a>(state: &AppState, id: PeerId, name: &str) -> Element<'a, Message> {
    let on = state
        .desk
        .as_ref()
        .and_then(|d| d.other.as_ref())
        .is_some_and(|o| o.id == id);
    small(ticked(if on { "On the desk" } else { "Show on desk" }, on))
        .named(format!("{}, {name}", if on { "On the desk" } else { "Show on desk" }))
        .id(format!("show:{}", id.to_hex())) // its name changes when it is pressed, and a reader must keep its place
        .selected(on)
        .style(style::segment(on))
        .on_press(Message::Send(Command::ShowDesk(Some(id))))
        .into()
}

/// The id of the Move button: the keyboard focus goes back to it after a step or Escape while a computer is picked up.
pub(crate) const MOVE_BUTTON: &str = "move-computer";

impl App {
    /// The desk: this computer's monitors and the other computer's, drawn to scale and numbered, a Move
    /// button for the other computer (the way to arrange it without a pointer) and the live line that says where it sits.
    /// With no paired computer to show, only this computer's monitors and a hint. `height` is the map's, in pixels;
    /// `heading` puts "Your desk" above it (the connected page has its own heading, the status line).
    pub(super) fn desk_view<'a>(
        &'a self,
        state: &'a AppState,
        mode: Mode,
        height: u32,
        heading: bool,
    ) -> Element<'a, Message> {
        if let Some(own) = self.ext_view(Slot::Desk, state, None) {
            return own;
        }
        let Some(desk) = state.desk.as_ref() else {
            return column![desk_heading(heading), aside(DESK_HINT)]
                .spacing(8)
                .align_x(Alignment::Center)
                .into();
        };
        let blocks = self.moves.blocks(desk);
        let reading = crate::arranger::reading(&blocks);
        let mut map = Arranger::new(blocks, Message::Arrange);
        map.on_tap = Some(Box::new(Message::Move));
        // The cursor is on the other computer only while it drives; light runs while the cursor is away from this one.
        map.focus = Some(match (mode, desk.other.as_ref()) {
            (Mode::Driving, Some(o)) => o.id,
            _ => desk.me.id,
        });
        (map.flowing, map.phase, map.grabbed) = (mode != Mode::Local, self.phase, self.moves.held());
        let (line, control) = match desk.other.as_ref() {
            Some(o) => (self.moves.line(desk), self.move_button(desk, o)),
            None => (DESK_HINT.to_owned(), Space::new().into()),
        };
        column![
            desk_heading(heading),
            container(Fx::new(canvas(map).width(Fill).height(height)).says(reading))
                .padding(6)
                .style(style::panel),
            live(aside(line)),
            control,
            self.import_view(desk.other.is_some()),
        ]
        .spacing(8)
        .align_x(Alignment::Center)
        .into()
    }

    /// "Import a Synergy, Deskflow, Barrier or Input Leap setup": a path field and a button, with a live line for the
    /// result. Nothing, in the same slot, while no other computer is on the desk.
    fn import_view<'a>(&'a self, shown: bool) -> Element<'a, Message> {
        if !shown {
            return Space::new().into();
        }
        let go = small("Import setup…")
            .named("Import setup from a Synergy, Deskflow, Barrier or Input Leap file")
            .style(style::secondary)
            .on_press_maybe((!self.import.path.trim().is_empty()).then_some(Message::Import));
        column![
            aside("Import a Synergy, Deskflow, Barrier or Input Leap setup: type the path of its config file"),
            row![
                field(
                    text_input("synergy.conf", &self.import.path)
                        .on_submit(Message::Import)
                        .padding(10)
                        .style(style::field),
                    &self.import.path,
                    Message::ImportPath
                ),
                go
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            live(aside(&self.import.said)),
        ]
        .spacing(6)
        .align_x(Alignment::Center)
        .into()
    }

    /// "Move {name}": picks the other computer up for the arrow keys and the step buttons under it, and drops it.
    /// Named by where it sits. Hidden until Tab reaches it or the computer is picked up: the pointer drags, or clicks the computer.
    fn move_button<'a>(&self, desk: &DeskView, o: &BlockView) -> Element<'a, Message> {
        let held = self.moves.held() == Some(o.id);
        let movable = Moves::placement_of(desk, o).is_some();
        let go = small(ticked(&format!("Move {}", o.name), held))
            .id(MOVE_BUTTON)
            .named(format!("Move {}", crate::arranger::sits(o, desk.me.monitors.len())))
            .switch(held)
            .focus_only(!held)
            .style(style::segment(held))
            .on_press_maybe(movable.then_some(Message::Move(o.id)));
        column![go, nudges(&o.name, held).map(|m| m.0)]
            .spacing(6)
            .align_x(Alignment::Center)
            .into()
    }
}

/// "Your desk", a heading a screen reader can jump to; nothing (but the same slot) when `shown` is not.
fn desk_heading<'a>(shown: bool) -> Element<'a, Message> {
    if shown {
        Motion::new(text("Your desk").size(17).font(bold())).heading(2).into()
    } else {
        Space::new().into()
    }
}

/// What the desk says when no paired computer is on it.
const DESK_HINT: &str = "A paired computer appears here. Drag it to where it sits.";

/// A page that says what happened (a live title and line) and offers one `action` below it.
fn status_page<'a>(
    head: impl text::IntoFragment<'a>,
    line: impl text::IntoFragment<'a>,
    action: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    column![
        live(
            column![title(head), subtitle(line)]
                .spacing(8)
                .align_x(Alignment::Center)
        ),
        Space::new().height(18),
        action.into(),
    ]
    .spacing(8)
    .align_x(Alignment::Center)
    .into()
}

/// A notice banner with its gap, or an empty slot: the page column always has the same children, so
/// iced keeps keyboard focus on the same control when a banner appears or goes.
fn banner_slot<'a>(b: Option<Element<'a, Message>>) -> Element<'a, Message> {
    match b {
        Some(b) => column![b, Space::new().height(12)].into(),
        None => Space::new().into(),
    }
}

/// "Report a bug…" and "Save diagnostics file": the tray's items, for desktops with no tray.
fn help_buttons<'a>() -> Element<'a, Message> {
    let action = |label: &'static str, a| {
        small(label)
            .style(style::secondary)
            .on_press(Message::Host(HostMsg::Tray(a)))
    };
    row![
        action("Report a bug…", crate::tray::Action::Report),
        action("Save diagnostics file", crate::tray::Action::SaveDiagnostics),
    ]
    .spacing(8)
    .into()
}

/// The lockup for the current theme and its native size in pixels.
fn lockup(theme: ThemeMode) -> (image::Handle, (u32, u32)) {
    let (bytes, size, cell) = if theme == ThemeMode::Dark {
        (LOCKUP_DARK, (424, 60), &LOCKUPS[1])
    } else {
        (LOCKUP_LIGHT, (430, 58), &LOCKUPS[0])
    };
    (cell.get_or_init(|| image::Handle::from_bytes(bytes)).clone(), size)
}

/// The macOS permissions screen: one row per permission, then a button to reopen.
fn permissions_view<'a>(input_monitoring: bool, accessibility: bool, reopen: bool) -> Element<'a, Message> {
    let item = |granted: bool, name: &'a str, why: &'a str, which: Permission| {
        let state: Element<'a, Message> = if granted {
            // Seen beside its row, but said alone: the spoken words name the permission.
            let seen = Fx::new(text("Granted").style(style::teal)).decorative();
            live(Fx::new(seen).says(format!("Granted, {name}")))
        } else {
            button(text("Open Settings"))
                .named(format!("Open Settings, {name}"))
                .padding([8, 14])
                .style(style::secondary)
                .on_press(Message::OpenSettings(which))
                .into()
        };
        container(
            row![
                column![text(name).font(bold()), text(why).style(muted)]
                    .spacing(2)
                    .width(Fill),
                state
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .padding([12, 16])
        .style(style::panel)
    };
    column![
        title("Overdesk needs two permissions"),
        subtitle("macOS asks you to approve these once. Overdesk never records or stores what you type."),
        Space::new().height(8),
        item(
            input_monitoring,
            "Input Monitoring",
            "Lets Overdesk see your keyboard and mouse so they can drive your other computers.",
            Permission::InputMonitoring
        ),
        item(
            accessibility,
            "Accessibility",
            "Lets your other computers type and click on this Mac.",
            Permission::Accessibility
        ),
        Space::new().height(8),
        row![
            live(
                text(if reopen {
                    "Reopen Overdesk to finish."
                } else {
                    "Overdesk starts by itself once both are granted. If it doesn't, reopen it."
                })
                .style(muted)
                // What the button leaves: the line wraps instead of squeezing it.
                .width(Fill)
            ),
            big("Reopen Overdesk").style(style::primary).on_press(Message::Relaunch),
        ]
        .spacing(12)
        .align_y(Alignment::Center),
    ]
    .spacing(10)
    .width(Length::Fill)
    .align_x(Alignment::Center)
    .into()
}

/// What a device's Forget button asks, the question's Forget confirms and its Cancel sends.
fn forget_messages(id: PeerId) -> [Message; 3] {
    [Message::AskForget(id), Message::ConfirmForget, Message::CancelForget]
}

/// What to tell the user to type on the other computer: this computer's address with the port
/// it listens on. `bound` is the listening socket, often the unspecified address; `lan` fills it in.
fn address_line(bound: Option<SocketAddrV4>, lan: Option<Ipv4Addr>) -> Option<String> {
    let bound = bound?;
    let ip = if bound.ip().is_unspecified() { lan? } else { *bound.ip() };
    Some(format!("This computer: {}", SocketAddrV4::new(ip, bound.port())))
}

/// The id of the licence row's one button, whichever state the row is in, so the focus can follow it.
pub const LICENCE_BUTTON: &str = "licence-button";
/// The id of Try again on the page for a start that failed, so a second failure hands the focus to the new one.
pub(crate) const RETRY_BUTTON: &str = "retry";
/// The id of the main way on from each status page: Cancel while connecting or pairing (also the Cancel that
/// waits for the other side's answer to the code), Done once a link is lost, OK on an error. The focus lands
/// here when an extension's strip above the page goes and the control it named is not on this page.
pub const STATUS_ACTION: &str = "status-action";

/// The id of the button that shows or hides the paired devices: where the focus goes when a Forget removes the row it was on.
pub(crate) const PAIRED_TOGGLE: &str = "paired-toggle";

/// The id of the button that shows or hides the address field: always on screen, so a focus that lost its target can land here.
pub const ADDRESS_TOGGLE: &str = "address-toggle";

/// The id of the button that opens a gesture's list of choices.
pub(crate) fn gesture_id(t: Trigger) -> String {
    format!("gesture:{}", t.label())
}

/// A pairing code as the screen and the tray show it: "123 456".
pub(crate) fn code_text(code: u32) -> String {
    format!("{:03} {:03}", code / 1000, code % 1000)
}

#[cfg(test)]
mod tests;
