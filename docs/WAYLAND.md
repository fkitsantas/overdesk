# Wayland backend: design note

Status: built, compiled and unit-tested (on macOS, with the Linux cross checks of `scripts/check-cross.sh`; no Docker), not yet hand-tested on a real GNOME or Plasma desktop. Code:
`crates/overdesk-platform/src/linux/{wayland.rs, wayland_core.rs}`; `ffi.rs` picks X11 or Wayland at run time. Clean
room: portal, libei and crate documentation only.

## How Wayland differs

Wayland gives an app no view of the pointer outside its own windows, and no way to grab input. Overdesk uses the
desktop portals instead, per user and without root (no evdev or uinput):

- **Capture**: [`org.freedesktop.portal.InputCapture`](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.InputCapture.html).
  The app sets *pointer barriers* on screen edges. The compositor starts capture when the pointer crosses one and
  sends `Activated` (activation id, cursor position, barrier id). While active, input arrives over an EIS connection
  (libei receiver). `Release(activation_id, cursor_position)` ends it; the position is a hint. `Disabled` and
  `ZonesChanged` mean barriers must be set and capture enabled again.
- **Injection**: [`org.freedesktop.portal.RemoteDesktop`](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html)
  through its `Notify*` methods (see Injection below). Keys and buttons use evdev codes, scroll is smooth or discrete.
  Consent is asked once and kept with `persist_mode = 2` and the single-use `restore_token`.

## Engine contract: no change needed

The engine decides crossings from `LocalMove { dx, dy, x, y }` in `Mode::Local`: it moves only when the cursor sits on
an edge pixel (`x >= w-1 && dx > 0`, and so on) and the delta pushes outward. So no `Entered` variant and no
`set_edges` are needed:

- An InputCapture `Activated` becomes one ordinary `Captured::Moved { dx, dy, x, y }`: a unit push outward across the
  barrier's edge, with `x, y` on the edge of the zone that barrier lies on, relative to the desk box (the bounding box
  of all zones, in the compositor's logical units).
- Barriers go on the outer edges of the union of all zones that have a neighbouring screen: along each zone's own
  edge, where no other zone lies directly across. Beside a taller monitor that includes the notch a shorter one
  leaves, so a computer placed there is reached from both. The portal denies a barrier that spans two zones, so each
  zone has its own (ids per edge: left 1, right 2, top 3, bottom 4; each further barrier on the same edge adds 4). The
  session says which edges those are (`set_neighbours`) and withdraws them when it ends; with no session there is no
  barrier, so the pointer stops at an edge as usual. The engine may still ignore a crossing: the neighbour covers only
  part of the edge, it is at another monitor (the session names the side, not the monitor, so that side is guarded on
  all of them), or a local button is held. It never says so, so the adapter gives an activation 400 ms
  (`ARBITRATION_MS`) to be claimed by `set_swallow(true)`; otherwise it calls `Release`.
- Once claimed, EIS motion is forwarded as `Moved` with relative `dx, dy` and a dead-reckoned `x, y` clamped to the
  zones (the engine dead-reckons by itself while driving and ignores `x, y`).
- `set_swallow(false)` (return crossing, `Escape`, peer lost) maps to `Release(activation_id, position)`, with the
  position one pixel inside the entry edge. A `set_swallow(true)` with nothing captured, a compositor-side
  `Deactivated`/`Disabled`/`ZonesChanged` while claimed, and any portal or EIS failure all emit `Captured::Escape`.
  A drop guard also emits it when the capture task ends for any reason, so local input always comes back.
- `Disabled`, `ZonesChanged` and new neighbours re-arm (disable, zones, barriers, enable; GNOME 46 needs the disable to
  change barriers). With new neighbours a running capture is released first, so the cursor comes back inside the edge.
- The escape chord is read from EIS keys (evdev code to Overdesk code through `keymap.rs`), also before the engine
  has claimed the activation.

The engine's screen is the desk box, and it knows each zone as a monitor. Where two zones touch there is no barrier (the
portal denies one there anyway).

What each desktop accepts (read in the sources, not tried: Mutter's `check_barrier`, and `checkAndMakeBarrier` of
xdg-desktop-portal-kde):

- GNOME takes a barrier along any part of one monitor's edge, if it is longer than one pixel and touches no other
  monitor. It denies a horizontal one that touches the empty space right of the last monitor in the primary monitor's row.
- KDE takes only a barrier that fills the whole edge of a monitor. So an edge that is partly covered by another monitor
  is not guarded there: a computer in the notch above a laptop is reached from the laptop, whose top edge is free, but
  not from the side of the taller display.

## Injection

RemoteDesktop with `persist_mode = 2`; the `Notify*` D-Bus methods carry the input (the design's `ConnectToEIS`
sender is not used, to avoid the sender-side device handshake; revisit if latency shows). Keys use evdev codes
(X11 keycode minus 8). Wheel notches go as discrete steps, trackpad pixels as smooth axis. The portal only moves
the pointer relatively here (absolute needs a ScreenCast stream), so absolute targets from the engine become deltas
from a tracked position. The tracker learns the release position when a capture starts, before the engine can send a
move home. `ReleaseAll` makes it forget, because local use of the mouse is not seen; with no known position the pointer
is first homed into a corner of the desk box.

`MoveBy`, a step from wherever the pointer is, goes out as that same relative motion and never uses the tracker, which
may be out of date. The tracker forgets its position then, so the next absolute target homes first.

With one monitor, homing is one long move along each axis, and the compositor clamps it at the edges. With several, one
long move is not enough (read in the sources, not tried: Mutter's `meta-seat-impl.c`, KWin's `pointer_input.cpp`, GNOME
Shell's `layout.js`):

- GNOME clamps a move that ends outside every monitor to the monitor it started on. So a step of one unit follows each
  long move: it takes the pointer over the edge, whatever the size and scale of the monitors, and the next long move
  takes it to the far side.
- KDE goes for the nearest monitor, but holds the pointer back at the border between two until it was pushed 100 units
  further, or 2000 near a corner. So homing pushes five times along an axis.
- Both axes are repeated once per monitor, because the way on may open only after the other axis, as in a staircase.
  That makes 18 portal calls per monitor and 2 more: 38 with two monitors, 56 with three (at most 182). They are queued
  whole or not at all.
- GNOME's hot corner and top bar have barriers of their own at the top of the primary monitor. They stop a move to the
  next monitor there, and a long move into the hot corner opens the overview. So homing prefers the bottom right corner,
  then the bottom left, also with one monitor.

Known limits: on GNOME the pointer does not arrive from a monitor whose own corner towards the homing corner has no
other monitor beside it, as on the far side of a U, or when a short monitor stands between two that reach past it both
above and below. On KDE a few uneven layouts of three or more monitors fail too. No layout whose box has no monitor in
any corner (a plus shape) can work. In all of these the pointer is off until a capture tells its position again. When
homing has to use a top corner (a computer below, or no monitor in a bottom corner), GNOME's own barriers can stop it,
and the top left one opens the overview. On KDE every later move from one monitor to another also loses those 100 units
or more, which the tracker does not know.

Compositors count injected motion against our own barriers, so the injector keeps off them (read in the sources, not
tried: Mutter's `meta-barrier-native.c` and `meta-input-capture-session.c`, KWin's `eisinputcapturemanager.cpp`):

- Homing runs along one axis and then the other: Mutter's barriers stop a move from either side, so a diagonal one
  could leave a monitor and run into the edge of another from behind. The homing corner is one that lies on a zone,
  and of those the one with the fewest guarded edges. With neighbours on two opposite edges every corner has a guarded
  one, so homing can start a capture there, which ends after 400 ms.
- A left or top barrier lies on the first pixel itself, and Mutter starts a capture for a move that only ends on it. So
  across a guarded left or top edge, injected moves stop one unit short of it.
- A fast move from one monitor to another may cut the corner of a notch. If an edge there is guarded, Mutter starts a
  capture, which ends after 400 ms.
- A `MoveBy` can run into a guarded edge, because nobody knows where it starts. On the other systems injected motion
  never crosses to another computer, so an activation within 400 ms of such a step is released at once, and the engine
  does not hear of it. A push of the user's own mouse in that time is refused too and works when repeated.

Hand-test this on multi-monitor layouts.

### Consent and restore token

The new `restore_token` is saved after every start (single use) in `<store dir>/wayland-restore-token`, mode 0600,
where the store dir is `OVERDESK_HOME` or `~/.overdesk`. A stale token is ignored by the portal, which asks again.
InputCapture consent is not persisted: its restore token exists only in portal interface v2 (`CreateSession2` and
`Start`), and GNOME 46 offers v1. Use v2 where available later.

### App id of an unsandboxed app

The portal documents `org.freedesktop.host.portal.Registry.Register(app_id)` for non-Flatpak apps: it associates the
D-Bus connection with an app id that "must be able to match the basename of a .desktop file", only once, before any
other portal call, and not for sandboxed apps. Overdesk calls it (ashpd `register_host_app`) with
`org.overdesk.Overdesk` and ignores a refusal. The portal docs do not say whether restore tokens work without an app
id, so this is a hand-test item: without it, expect the consent dialog on every start. The matching
`org.overdesk.Overdesk.desktop` is installed by the rpm, the AUR and FreeBSD and OpenBSD packages (the
source is `crates/overdesk-app/linux/org.overdesk.Overdesk.desktop`). The deb and AppImage come from
cargo-packager, which names its generated entry after the binary (`overdesk.desktop`), so there the
portal may find no match; whether that costs the consent dialog on every start is a hand-test item.

## Crates

`ashpd` 0.14.3 (features `tokio`, `input_capture`, `remote_desktop`, `settings`, plus `screencast` which remote_desktop
imports) and `reis` 0.7.1 (`tokio`; pure-Rust libei, MIT), with `tokio` and `futures-util`. One process-wide thread runs
a current-thread runtime and a `LocalSet` (the EIS streams are not `Send`); it owns every portal session and bridges to
the adapter's sync channels. ashpd keeps one D-Bus connection for the whole process, which closes with the runtime that
opened it, so only this thread may use it: the read of the desktop's reduced-motion setting (`motion.rs`), on a
short-lived runtime, opens its own. Runtime backend choice: `WAYLAND_DISPLAY` or `XDG_SESSION_TYPE=wayland` selects the
portals; if they are unavailable the error says so and that XWayland/X11 is not used (it reaches only XWayland windows).

## Support and risks

- InputCapture: GNOME 46+ (the tested floor) and Plasma 6.1+ (to confirm on hardware); no wlroots/Sway support found, so
  Sway and Hyprland only receive and share the clipboard. RemoteDesktop with EIS: GNOME and Plasma 6.0+.
- The compositor, not Overdesk, decides when capture starts; the release position is only a hint.
- Absolute pointer motion needs a ScreenCast stream; relative motion with a tracked position is used (see Injection).
- Fractional scaling: zones and motion stay in the compositor's logical units, as nothing Overdesk uses gives a zone's scale (libei's region scale comes only with an absolute-pointer device, which injecting through RemoteDesktop's `ConnectToEIS` instead of its D-Bus calls would provide). The rest of the desk is in native pixels, so a scaled Wayland screen is smaller on the desk than its pixels; see the `shortcut:` in `linux/wayland.rs`.
- The escape chord must be read from EIS keys while captured.
- Clipboard: receiving works everywhere. Sending works on KDE (6.7+), Sway (1.11+) and Hyprland, which have a
  data-control protocol (`ext-data-control-v1`, else `wlr-data-control`): the offered MIME types are read, and a copy
  marked `x-kde-passwordManagerHint` is never sent. GNOME has no such protocol for background apps, so a GNOME
  session fails closed: a password manager's copy cannot be told apart, so nothing is sent outward (receiving
  still works). The RemoteDesktop clipboard could close that gap later.

## Hand test (GNOME 46+, Plasma 6.1+, with a Mac or X11 peer)

1. First run: consent dialogs appear (RemoteDesktop, InputCapture); second run: no RemoteDesktop dialog, and
   `wayland-restore-token` has mode 0600 and a new value each start. Note whether it still asks without a `.desktop` id.
2. Push the pointer through each edge that has a peer neighbour: capture starts, local apps stop seeing input.
3. Push against an edge with no neighbour, and against every edge with nothing connected: the pointer just stops there,
   with no pause and no lost click.
4. Return crossing from the peer: pointer appears one pixel inside the entry edge; check `Release` honours the position.
5. Escape chord (Ctrl+Alt+Super+Esc) while captured: input returns at once.
6. Keys, buttons, scroll direction (wheel and trackpad), and no stuck modifier after a disconnect.
7. Plug or unplug a monitor, or change scale, while idle and while captured.
8. Kill the portal (`systemctl --user restart xdg-desktop-portal`) while captured: local input returns.
