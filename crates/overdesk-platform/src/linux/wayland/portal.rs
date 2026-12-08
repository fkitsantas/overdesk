// SPDX-License-Identifier: AGPL-3.0-only
//! The portal tasks: D-Bus sessions with the desktop portals and the EIS stream from the
//! compositor. Only raw portal and libei calls live here, which need a Wayland session and the
//! user's consent, so no test runs them; what a request or event means is in the parent module
//! and `wayland_core`.

use super::*;

/// Registers this unsandboxed process with the portal under [`APP_ID`], so the portal can
/// key permissions and restore tokens to Overdesk. At most once per connection and only for
/// unsandboxed apps: a repeat or a refusal (older portals) is harmless and ignored.
pub(super) async fn register() {
    if let Ok(id) = AppID::try_from(APP_ID) {
        let _ = ashpd::register_host_app(id).await;
    }
}

/// Reads the portal zones, sets barriers on the union's outer edges that have a neighbour (none
/// without a session; see [`plan_barriers`]) and enables capture.
pub(super) async fn arm(
    ic: &InputCapture,
    session: &ashpd::desktop::Session<InputCapture>,
    neighbours: Neighbours,
) -> Result<Vec<Rect>, String> {
    let zones = within(ic.zones(session, Default::default()))
        .await?
        .map_err(|e| e.to_string())?
        .response()
        .map_err(|e| e.to_string())?;
    let mut list: Vec<Rect> = zones
        .regions()
        .iter()
        .map(|r| Rect {
            x: r.x_offset(),
            y: r.y_offset(),
            w: r.width(),
            h: r.height(),
        })
        .collect();
    drop_empty(&mut list);
    let primary = desk_bounds(&list).ok_or("the compositor reported no screens")?;
    let barriers: Vec<Barrier> = plan_barriers(&list, neighbours)
        .into_iter()
        .filter_map(|b| {
            let id = std::num::NonZeroU32::new(b.id)?;
            Some(Barrier::new(id, (b.x1, b.y1, b.x2, b.y2)))
        })
        .collect();
    let done = within(ic.set_pointer_barriers(session, &barriers, zones.zone_set(), Default::default()))
        .await?
        .map_err(|e| e.to_string())?
        .response()
        .map_err(|e| e.to_string())?;
    // The outermost monitor's edge is always free as a whole, which every compositor takes, so KDE's
    // denial of the part edges alone never gets here.
    if !barriers.is_empty() && done.failed_barriers().len() >= barriers.len() {
        return Err("the compositor denied every pointer barrier".into());
    }
    // Before the barriers work, so no injected move meets one it does not know of.
    with_pointer(|p| p.set_desk(&list, neighbours));
    within(ic.enable(session, Default::default()))
        .await?
        .map_err(|e| e.to_string())?;
    *PRIMARY.lock().unwrap_or_else(PoisonError::into_inner) = Some((primary.w, primary.h));
    *MONITORS.lock().unwrap_or_else(PoisonError::into_inner) = box_relative(&list);
    Ok(list)
}

/// Maps one EIS event to a machine input, binding the seat's capabilities when it appears.
fn convert(event: EiEvent, context: &ei::Context) -> Option<Input> {
    Some(match event {
        EiEvent::SeatAdded(s) => {
            s.seat.bind_capabilities(
                DeviceCapability::Pointer
                    | DeviceCapability::Keyboard
                    | DeviceCapability::Scroll
                    | DeviceCapability::Button,
            );
            let _ = context.flush();
            return None;
        }
        EiEvent::PointerMotion(m) => Input::Motion(f64::from(m.dx), f64::from(m.dy)),
        EiEvent::Button(b) => Input::Button(b.button, b.state == ei::button::ButtonState::Press),
        EiEvent::KeyboardKey(k) => Input::Key(k.key, k.state == ei::keyboard::KeyState::Press),
        EiEvent::ScrollDelta(s) => Input::ScrollSmooth(f64::from(s.dx), f64::from(s.dy)),
        EiEvent::ScrollDiscrete(s) => Input::ScrollDiscrete(s.discrete_dx, s.discrete_dy),
        EiEvent::Disconnected(_) => Input::Failed,
        _ => return None,
    })
}

/// The capture task: owns the session and the EIS stream and drives the state machine.
/// Returns when the adapter is dropped, the engine is gone or the session fails.
pub(super) async fn capture(tx: &Sink, mut cmds: watch::Receiver<Cmds>, ready: &mut Ready) -> Result<(), String> {
    register().await;
    let ic = InputCapture::new().await.map_err(|e| e.to_string())?;
    let (session, _caps) = ic
        .create_session(
            None,
            CreateSessionOptions::default().set_capabilities(Capabilities::KEYBOARD | Capabilities::POINTER),
        )
        .await
        .map_err(|e| e.to_string())?;
    let result = capture_session(tx, &mut cmds, ready, &ic, &session).await;
    let _ = within(session.close()).await;
    result
}

/// The body of [`capture`], split out so the session is always closed afterwards.
pub(super) async fn capture_session(
    tx: &Sink,
    cmds: &mut watch::Receiver<Cmds>,
    ready: &mut Ready,
    ic: &InputCapture,
    session: &ashpd::desktop::Session<InputCapture>,
) -> Result<(), String> {
    let (context, events) = open_eis(ic, session).await?;
    let mut events = pin!(events);
    // Subscribe before enabling so no activation is missed.
    let mut activated = pin!(ic.receive_activated().await.map_err(|e| e.to_string())?);
    let mut deactivated = pin!(ic.receive_deactivated().await.map_err(|e| e.to_string())?);
    let mut disabled = pin!(ic.receive_disabled().await.map_err(|e| e.to_string())?);
    let mut zones_changed = pin!(ic.receive_zones_changed().await.map_err(|e| e.to_string())?);

    let mut machine = Machine::default();
    let mut neighbours = cmds.borrow().1;
    machine.step_into(0, Input::Armed(arm(ic, session, neighbours).await?), &mut Vec::new());
    if let Some(r) = ready.take() {
        let _ = r.send(Ok(()));
    }
    let start = Instant::now();
    let mut pending = Vec::new();
    loop {
        // Only an unclaimed activation times out; otherwise the loop sleeps until an event.
        let deadline = machine.next_deadline().map(|ms| start + Duration::from_millis(ms));
        // What the engine asked for, when that is what woke the loop.
        let mut asked = None;
        let input = tokio::select! {
            ev = events.next() => match ev {
                Some(Ok(ev)) => convert(ev, &context),
                _ => Some(Input::Failed),
            },
            Some(a) = activated.next() => a.activation_id().map(|id| Input::Activated {
                id,
                pos: a.cursor_position().unwrap_or((0.0, 0.0)),
                barrier: match a.barrier_id() {
                    Some(ActivatedBarrier::Barrier(b)) => Some(b.get()),
                    _ => None,
                },
            }),
            Some(d) = deactivated.next() => Some(Input::Deactivated(d.activation_id())),
            Some(_) = disabled.next() => Some(Input::Disabled),
            Some(_) = zones_changed.next() => Some(Input::ZonesChanged),
            changed = cmds.changed() => match changed {
                Ok(()) => {
                    let (on, edges) = *cmds.borrow_and_update();
                    asked = Some(wishes(on, edges != neighbours));
                    neighbours = edges;
                    None
                }
                Err(_) => return Ok(()),
            },
            () = async {
                match deadline {
                    Some(at) => tokio::time::sleep_until(at.into()).await,
                    None => std::future::pending().await,
                }
            } => Some(Input::Tick),
        };
        for input in input.into_iter().chain(asked.into_iter().flatten()) {
            let failed = input == Input::Failed;
            // Only this computer's own mouse crosses to another one, as on the other systems.
            let refused =
                matches!(input, Input::Activated { .. }) && with_pointer(|p| p.stepped_lately(Instant::now()));
            let now = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            machine.step_into(now, input, &mut pending);
            if refused {
                machine.refuse(&mut pending);
            }
            if !carry_out(&mut machine, &mut pending, tx, ic, session, neighbours, now).await? {
                return Ok(());
            }
            if failed {
                return Err("the portal session or EIS connection closed".into());
            }
        }
    }
}

/// Connects to the session's EIS socket and does the handshake; returns the context and its events.
pub(super) async fn open_eis(
    ic: &InputCapture,
    session: &ashpd::desktop::Session<InputCapture>,
) -> Result<(ei::Context, reis::tokio::EiConvertEventStream), String> {
    // Timed like every portal call after the consent dialog: a compositor that accepts the socket
    // but never answers must not park the starting thread for good.
    let fd = within(ic.connect_to_eis(session, Default::default()))
        .await?
        .map_err(|e| e.to_string())?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(true).map_err(|e| e.to_string())?;
    let context = ei::Context::new(stream).map_err(|e| e.to_string())?;
    let _ = context.flush();
    let (_connection, events) = within(context.handshake_tokio("overdesk", ei::handshake::ContextType::Receiver))
        .await?
        .map_err(|e| e.to_string())?;
    Ok((context, events))
}

/// Does what the machine asked for after one input (`pending`, drained here). `Ok(false)` when the
/// engine is gone and the task should end quietly. A release that stays refused or a portal call
/// that times out is an `Err`: the guard then tells the engine to take input back.
pub(super) async fn carry_out(
    machine: &mut Machine,
    pending: &mut Vec<Out>,
    tx: &Sink,
    ic: &InputCapture,
    session: &ashpd::desktop::Session<InputCapture>,
    neighbours: Neighbours,
    now: u64,
) -> Result<bool, String> {
    for out in pending.drain(..) {
        match out {
            Out::Emit(c) => {
                if tx.send(c).is_err() {
                    return Ok(false);
                }
            }
            Out::Landing(at) => with_pointer(|p| p.set(at)),
            Out::Release { id, at } => {
                // The state machine is idle now, so a release that stays refused would leave the
                // compositor redirecting input with the escape chord dead: retry once, then end the session.
                let mut released = false;
                for _ in 0..2 {
                    let opts = ReleaseOptions::default().set_activation_id(id).set_cursor_position(at);
                    if within(ic.release(session, opts)).await?.is_ok() {
                        released = true;
                        break;
                    }
                }
                if !released {
                    return Err("the compositor refused to release the capture".into());
                }
            }
            Out::Rearm => {
                // GNOME needs the session disabled before barriers can change. A refusal means it already is.
                let _ = within(ic.disable(session, Default::default())).await?;
                // Arming again produces no output, only the new zones.
                machine.step_into(now, Input::Armed(arm(ic, session, neighbours).await?), &mut Vec::new());
            }
        }
    }
    Ok(true)
}

/// The injection task: creates the RemoteDesktop session and replays requests until the
/// adapter is dropped or the session fails.
pub(super) async fn inject(
    mut rx: MsgRx<Msg>,
    ready: &mut Ready,
    dir: &Path,
    warnings: &Warnings,
) -> Result<(), String> {
    register().await;
    let rd = RemoteDesktop::new().await.map_err(|e| e.to_string())?;
    let session = rd.create_session(Default::default()).await.map_err(|e| e.to_string())?;
    let result = inject_session(&mut rx, ready, dir, warnings, &rd, &session).await;
    let _ = within(session.close()).await;
    result
}

/// The body of [`inject`], split out so the session is closed on every path.
pub(super) async fn inject_session(
    rx: &mut MsgRx<Msg>,
    ready: &mut Ready,
    dir: &Path,
    warnings: &Warnings,
    rd: &RemoteDesktop,
    session: &ashpd::desktop::Session<RemoteDesktop>,
) -> Result<(), String> {
    consent(dir, warnings, rd, session).await?;
    if let Some(r) = ready.take() {
        let _ = r.send(Ok(()));
    }
    // A message taken from the queue while folding that turned out not to fold.
    let mut carry = None;
    loop {
        let mut msg = match carry.take() {
            Some(m) => m,
            None => match rx.recv().await {
                Some(m) => m,
                None => return Ok(()),
            },
        };
        // If the portal falls behind, a run of motion or smooth-scroll messages is one
        // message with the summed delta: fewer round trips, the same distance.
        while let Ok(next) = rx.try_recv() {
            if let Some(other) = merge(&mut msg, next) {
                carry = Some(other);
                break;
            }
        }
        // A hung portal call ends the task (and `is_alive`), so the caller builds a new injector.
        within(notify(rd, session, msg)).await?.map_err(|e| e.to_string())?;
    }
}

/// Selects keyboard and pointer, starts the session (the first run shows the consent dialog; a
/// saved restore token makes later runs silent) and keeps the fresh token.
pub(super) async fn consent(
    dir: &Path,
    warnings: &Warnings,
    rd: &RemoteDesktop,
    session: &ashpd::desktop::Session<RemoteDesktop>,
) -> Result<(), String> {
    let wanted = DeviceType::KEYBOARD | DeviceType::POINTER;
    let token = load_token(dir);
    rd.select_devices(
        session,
        SelectDevicesOptions::default()
            .set_devices(wanted)
            .set_persist_mode(PersistMode::ExplicitlyRevoked)
            .set_restore_token(token.as_deref()),
    )
    .await
    .map_err(|e| e.to_string())?
    .response()
    .map_err(|e| e.to_string())?;
    let started = rd
        .start(session, None, Default::default())
        .await
        .map_err(|e| e.to_string())?
        .response()
        .map_err(|e| e.to_string())?;
    // A partial grant must not be kept: it would restore silently and fail on every start.
    if !started.devices().contains(wanted) {
        let _ = std::fs::remove_file(token_path(dir));
        return Err("consent was given without keyboard and pointer control".into());
    }
    // Single use: the token just spent is dead, so keep the fresh one.
    if let Some(t) = started.restore_token()
        && let Err(e) = save_token(dir, t)
    {
        warnings.raise(Warning::RestoreTokenNotSaved(e.to_string()));
    }
    Ok(())
}

/// Sends one request to the RemoteDesktop portal.
pub(super) async fn notify(
    rd: &RemoteDesktop,
    session: &ashpd::desktop::Session<RemoteDesktop>,
    msg: Msg,
) -> Result<(), ashpd::Error> {
    let state = |p: bool| if p { KeyState::Pressed } else { KeyState::Released };
    match msg {
        Msg::Motion(dx, dy) => rd.notify_pointer_motion(session, dx, dy, Default::default()).await,
        Msg::Button(b, p) => rd.notify_pointer_button(session, b, state(p), Default::default()).await,
        Msg::Key(k, p) => {
            rd.notify_keyboard_keycode(session, k, state(p), Default::default())
                .await
        }
        Msg::Keysym(k, p) => {
            rd.notify_keyboard_keysym(session, k, state(p), Default::default())
                .await
        }
        Msg::Smooth(dx, dy) => {
            rd.notify_pointer_axis(
                session,
                dx,
                dy,
                ashpd::desktop::remote_desktop::NotifyPointerAxisOptions::default(),
            )
            .await
        }
        Msg::Steps(horizontal, steps) => {
            let axis = if horizontal { Axis::Horizontal } else { Axis::Vertical };
            rd.notify_pointer_axis_discrete(session, axis, steps, Default::default())
                .await
        }
    }
}
