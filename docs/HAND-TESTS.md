# Hand tests (Free app, two computers)

**How to use.** These checks need real machines, so no unit test covers them. Work through one machine at a time and tick each box as you go. Every step has a *Setup* (what must be true first), exact *Steps*, an *Expected* result and *If it fails, record* (what to write down in the bug report). Always record the OS version, the Overdesk version and the exact wording of anything the app shows. Unless a section says otherwise, pair the machine under test with a Mac (see [README](../README.md)). For design background see [ARCHITECTURE.md](ARCHITECTURE.md), [PACKAGING.md](PACKAGING.md) and [WAYLAND.md](WAYLAND.md); for the evidence format of earlier hand tests see [tdd/daemon.tdd.md](tdd/daemon.tdd.md). Results go into a table like the one there (check, result, finding).

| Machine | Needed for |
|---|---|
| Windows 10/11 PC, a mouse, ideally a 150% scaled display | Section 1 |
| Linux, X11 session (also one without RandR if you can) | Section 2 |
| Linux, Wayland: KDE Plasma 6.1+, GNOME 46+, Sway or Hyprland | Section 2 |
| Mac with two displays and a trackpad (Magic Trackpad or built-in) | Section 3 |
| FreeBSD 14+ with Xorg; FreeBSD with KDE Plasma 6.1+ Wayland; OpenBSD with Xorg | Section 6 |
| Any OS, laptop plus a taller external display | Section 4 |
| macOS, Windows and Linux, plus a consumer VPN (WireGuard-style) with an "allow LAN" switch | Section 8 |
| Any two computers | Section 5 |
| macOS, Windows and Linux (a FreeBSD or OpenBSD machine if you have one), with a browser | Section 9 |

## 1. Windows PC (paired with a Mac)

- [ ] **1.1 Pair and cross.** Setup: both apps running, same network. Steps: pick the other computer under Nearby devices, match the six-digit codes, move the pointer off the shared edge and back. Expected: pointer appears on the other screen at the matching height, and returns. If it fails, record: the code shown on each side, which edge, any notice text.
- [ ] **1.2 Pointer speed 10.** Setup: Windows pointer speed at 10 of 11, "Enhance pointer precision" ON; drive the Mac from the PC mouse. Steps: move 10 cm on the mouse. Expected: Mac pointer travels about as far, relative to screen size, as a Windows pointer would. If it fails, record: speed setting, DPI of the mouse, rough distance on each screen.
- [ ] **1.3 Other speeds, precision off.** Setup: repeat 1.2 with pointer speed 6 (default), then 1 and 11, each with "Enhance pointer precision" ON and OFF. Steps: same 10 cm move. Expected: feel matches the PC's own pointer in every combination; with precision OFF the distance is linear. If it fails, record: the combination that feels wrong, and whether too fast or too slow.
- [ ] **1.4 Display scale 100% and 150%.** Setup: set the PC display to 100%, then 150%; sign out and in if Windows asks. Steps: cross to the Mac and back, then drive the Mac. Expected: crossing height is right and speed does not change with scale. If it fails, record: scale, display resolution, where the pointer landed.
- [ ] **1.5 Very slow movement.** Setup: driving the Mac from the PC mouse. Steps: push the mouse a few millimetres per second in one direction for 20 seconds, then move it back the same way. Expected: the Mac pointer ends where it started: no drift, no stuck axis. If it fails, record: direction, total drift in pixels, speed settings.
- [ ] **1.6 Clipboard to and from.** Steps: copy text on the PC, paste on the Mac; copy on the Mac, paste on the PC. Expected: both paste. If it fails, record: the text, direction, time between copy and paste.
- [ ] **1.7 Clipboard latency.** Steps: while crossed, copy text and paste on the other computer at once. Expected: arrives in about 100 ms, no polling delay. If it fails, record: the measured delay (stopwatch or phone video).
- [ ] **1.8 Password manager copy is not sent.** Setup: KeePassXC and 1Password. Steps: copy a password from each, then paste on the Mac. Expected: nothing arrives; the Mac clipboard keeps its old content. If it fails, record: which manager and its version, and whether its "clear clipboard" option is on.
- [ ] **1.9 Clipboard markers.** Setup: a tool that sets `ExcludeClipboardContentFromMonitorProcessing`, or `CanIncludeInClipboardHistory` = 0, on its copy (a password manager does this). Steps: copy with it; also copy plain text from Notepad. Expected: marked copy is not sent; plain text is, and shows in Win+V history. If it fails, record: the marker, the tool, what was sent.
- [ ] **1.10 No leftover threads.** Setup: open Task Manager, Details tab, add the Threads column, note Overdesk's count. Steps: pair, cross, copy, disconnect, repeat 5 times. Expected: thread count returns to about the first value, not rising each time. If it fails, record: counts after each round.
- [ ] **1.11 L-shaped monitors.** Setup: two PC monitors in an L (second below and to the right). Steps: see Section 4.
- [ ] **1.12 The mouse hook only exists while driving.** Setup: PC paired with a Mac, a tool that lists hooks (Process Explorer cannot; use Spy++ or just the behaviour below). Steps: (a) with the cursor on the PC, drag a window and click around, then push the cursor off the edge to the Mac and back. (b) Cross to the Mac and click at once, many times, watching the PC for a stray click or a small cursor jump at the moment of crossing. (c) Press the escape chord while driving, then click on the PC. Expected: (a) normal, a drag never carries the cursor onto the Mac; (b) at most one move or click may reach the PC in the first milliseconds after crossing (the hook is installed on the next message-loop turn), none after; (c) clicks work on the PC at once. If it fails, record: how many clicks leaked, and whether the PC cursor kept moving while driving.

## 2. Linux

### X11

- [ ] **2.1 Pair and cross.** Steps: as 1.1. Expected: same. If it fails, record: distro, desktop, `echo $XDG_SESSION_TYPE`.
- [ ] **2.2 Clipboard both ways.** Steps: copy text each way; also a long paragraph. Expected: pastes. If it fails, record: the text length and app.
- [ ] **2.3 Password manager copy not sent.** Setup: KeePassXC (sets `x-kde-passwordManagerHint`). Steps: copy a password, paste on the Mac. Expected: nothing arrives. If it fails, record: manager and version.
- [ ] **2.4 X11 without RandR.** Setup: an X server without RandR (for example `Xvfb -extension RANDR`, or Xephyr with RandR off). Steps: start Overdesk. Expected: starts and uses the whole screen size, no crash. If it fails, record: the stderr output.

### Wayland (KDE Plasma 6.1+, GNOME 46+, Sway, Hyprland)

Input capture exists on KDE Plasma and GNOME only: do 2.5, 2.6 and 2.10 there. Sway and Hyprland have no InputCapture portal, so on them do only the clipboard items 2.7 to 2.9.

Run one session at a time. Follow the numbered list under "Hand test" in [WAYLAND.md](WAYLAND.md) too; record which desktop each result belongs to.

- [ ] **2.5 Portal consent (KDE, GNOME).** Setup: fresh `OVERDESK_HOME` (empty dir). Steps: start; accept the dialogs; quit; start again. Expected: consent dialogs the first time; the second start asks for no RemoteDesktop dialog; `wayland-restore-token` has mode 0600 and a new value each start. If it fails, record: desktop, whether it asked again, `ls -l` of the token.
- [ ] **2.6 Crossing (KDE, GNOME).** Steps: push the pointer through an edge with a peer; push through an edge with none. Expected: first captures; second comes back within about half a second. If it fails, record: edge, desktop.
- [ ] **2.7 Clipboard in.** Steps: copy on the Mac, paste on Linux. Expected: pastes on all four desktops (the only Wayland check on Sway and Hyprland besides 2.8 and 2.9).
- [ ] **2.8 Clipboard out.** Steps: copy on Linux, paste on the Mac. Expected: works on KDE, Sway and Hyprland; on GNOME nothing is sent. If it fails, record: desktop and compositor version.
- [ ] **2.9 Password manager copy not sent (KDE Wayland).** Steps: copy from KeePassXC, paste on the Mac. Expected: nothing arrives. If it fails, record: manager version.
- [ ] **2.10 First move after homing (KDE, GNOME).** Setup: Wayland receiving input, pointer position unknown (just started the app). Steps: have the Mac drive it; make the first move toward the centre of the Linux screen. Expected: pointer ends where the move says, not offset by the homed corner. If it fails, record: layout, first move, where it landed.

### Tray and key store (X11 and Wayland)

- [ ] **2.11 Tray host present.** Setup: KDE, XFCE or GNOME with the AppIndicator extension. Steps: start, close the window. Expected: tray icon stays; app keeps running. If it fails, record: desktop, extensions.
- [ ] **2.12 Tray host absent.** Setup: stock GNOME without the extension. Steps: start, close the window. Expected: the app quits. If it fails, record: process still running?
- [ ] **2.13 Key created in Secret Service.** Setup: fresh `OVERDESK_HOME=<dir>`, unlocked GNOME Keyring or KWallet. Steps: start, quit, run `secret-tool search store <dir>`. Expected: one item found; no `key.der` in `<dir>`. If it fails, record: keyring, command output, `ls <dir>`.
- [ ] **2.14 Existing `key.der` migrates.** Setup: a dir with `key.der` from an older run; note the fingerprint shown in the app. Steps: start with the new build. Expected: fingerprint unchanged; `key.der` gone; item in Secret Service. If it fails, record: both fingerprints, stderr.
- [ ] **2.15 Locked or headless keyring.** Setup: lock the keyring, or run with no session bus. Steps: start. Expected: still starts; `key.der` (mode 0600) is used. Unlock and restart: key moves into the keyring, same fingerprint. If it fails, record: stderr, file mode.
- [ ] **2.16 Two stores are distinct.** Steps: start with `OVERDESK_HOME=/tmp/a`, then `/tmp/b`. Expected: two different fingerprints and two Secret Service items. If it fails, record: both fingerprints.
- [ ] **2.17 KWallet.** Setup: KDE with KWallet as Secret Service. Steps: repeat 2.13. Expected: same. If it fails, record: KDE version and wallet prompts.

## 3. Mac

- [ ] **3.1 Display plugged and unplugged.** Setup: paired and crossing. Steps: plug a second display in mid-session, cross; unplug it. Expected: no crash; crossing still lands at the right height. If it fails, record: which display, console log.
- [ ] **3.2 Double-click speed.** Setup: set System Settings, Mouse, double-click speed to fast, then slow. Steps: drive the PC from the Mac and double-click a file. Expected: the double-click follows the Mac setting. If it fails, record: setting, outcome.
- [ ] **3.3 High-resolution wheel.** Setup: a mouse with a free-spinning or high-resolution wheel. Steps: nudge the wheel by tiny steps while driving the other computer. Expected: small steps scroll small amounts; none are lost. If it fails, record: mouse model, lines scrolled per click.
- [ ] **3.4 Smart zoom probe.** Setup: Terminal, repo root. Steps: `cargo run -p overdesk-platform --example mac_probe -- listen`, then two-finger double-tap on the trackpad. Expected: the probe prints an event. Record always: the event type and every field printed (this settles the open smart-zoom item in `mac/ffi.rs`).
- [ ] **3.5 Pinch event type.** Steps: same probe, pinch in and out over Preview. Expected: it prints type 29, 30 or both. Record always: which. If both appear, the pinch is counted twice and one type must be dropped (`shortcut:` in `mac/ffi.rs`).
- [ ] **3.6 Caps Lock before crossing.** Steps: turn Caps Lock on, cross to the other computer, type letters. Expected: they come out capital there. If it fails, record: the other OS and the letters typed.
- [ ] **3.7 Display change between sessions.** Setup: paired. Steps: disconnect, change this Mac's resolution (or plug a display in), connect again, cross to the other computer and back. Expected: the Desk map shows the new size and crossing lands at the right height. A change *during* a session is only picked up at the next connection. If it fails, record: old and new resolution.
- [ ] **3.8 macOS 11 or 12 (only if you have one).** Steps: install the official build, grant Input Monitoring and Accessibility, pair and cross. Expected: it runs like on a current macOS (the build targets 11.0, see [PACKAGING.md](PACKAGING.md)). If it fails, record: macOS version, the exact error, console log.

## 4. Multi-monitor (do on each OS)

Setup: a laptop screen beside a taller external display, so there are empty areas (holes) at top-left and bottom-left of the layout. Place the peer to the left.

- [ ] **4.1 Leave off a hole-facing edge.** Steps: move the pointer off the laptop's left edge at the height of the top hole, then the bottom hole. Expected: it does not cross, and the pointer stays on screen. If it fails, record: OS, layout sizes, where it went.
- [ ] **4.2 Arrive into a hole.** Steps: cross back from the peer at heights that face each hole. Expected: pointer lands on the nearest monitor. If it fails, record: the height entered and where it appeared.
- [ ] **4.3 L-shape (Windows).** Steps: repeat 4.1 and 4.2 with monitors in an L. Expected: same.

## 5. Desk map

- [ ] **5.4 Long names.** Setup: rename a computer to a 60-character name. Steps: look at the map and the lists. Expected: the name is cut with "…" and never overflows its box. If it fails, record: screenshot.

## 6. FreeBSD and OpenBSD

Neither has been run yet: the code is cross-linted for FreeBSD from a Mac only, and OpenBSD (Rust tier 3) has never been compiled. Pair each machine with a Mac. Record the OS version, the output of `pkg info overdesk` (FreeBSD) or `pkg_info overdesk` (OpenBSD), and the driver stack (`pkg info | grep xf86-input`).

- [ ] **6.1 Build and start (FreeBSD, X11).** Setup: Xorg session with a desktop or window manager. Steps: install the port or the `.pkg`, run `overdesk`. Expected: the window opens with this computer's hostname as its name. If it fails, record: stderr, `ldd /usr/local/bin/overdesk`.
- [ ] **6.2 Crossing and typing (X11).** Steps: pair with the Mac as 1.1, cross both ways, type letters, digits, punctuation, arrows, Ctrl and Shift shortcuts. Expected: all arrive on the right keys. The key table is the evdev one; a console keyboard driver (`xf86-input-keyboard`) may number keys differently, so record which input driver is in use. If it fails, record: the keys that came out wrong and `xinput list`.
- [ ] **6.3 Clipboard both ways (X11).** Steps: copy text each way, a long paragraph, and an image from the Mac. Expected: pastes (the image only where Pro is installed). If it fails, record: text length, application.
- [ ] **6.4 Password manager copy not sent.** Steps: as 2.3. Expected: nothing arrives.
- [ ] **6.5 Tray.** Setup: a desktop with a StatusNotifier host (KDE, XFCE with the plugin). Steps: as 2.11 and 2.12. Expected: same. If it fails, record: desktop, plugins.
- [ ] **6.6 Key store.** Steps: as 2.13 to 2.15 with GNOME Keyring or KWallet from packages, then with neither running. Expected: Secret Service item when one is reachable; otherwise `key.der` with mode 0600. If it fails, record: keyring, `ls -l <dir>`, stderr.
- [ ] **6.7 Open at login.** Steps: turn "Open at login" on in the tray menu, look for `~/.config/autostart/org.overdesk.Overdesk.desktop`, log out and in. Expected: the file exists and the app starts after login on a desktop that reads XDG autostart; turning it off removes the file. If it fails, record: desktop, file content.
- [ ] **6.8 Device name and peer label.** Steps: pair with the Mac. Expected: the Mac lists this machine by its hostname, with the label "Linux" (the BSDs announce Linux on the wire). If it fails, record: the name shown.
- [ ] **6.9 Wayland on FreeBSD KDE.** Setup: FreeBSD with KDE Plasma 6.1+ and `xdg-desktop-portal` plus `xdg-desktop-portal-kde`, a Wayland session. Steps: follow 2.5 to 2.10. Expected: same as Linux. If it fails, record: portal packages and versions, `echo $XDG_SESSION_TYPE`, stderr.
- [ ] **6.10 Wayland on OpenBSD gives a clear error.** Setup: OpenBSD with any Wayland compositor (if you can run one). Steps: start. Expected: an error that says Wayland is not supported on OpenBSD and to use an X11 session; no crash. If it fails, record: the text.
- [ ] **6.11 OpenBSD build and X11 use.** Steps: `doas pkg_add rust`, `cargo build --release -p overdesk-app`, run 6.1 to 6.8 in an Xorg session. Expected: builds and behaves as FreeBSD. If it fails, record: the first compiler or linker error (note the crate), and the Rust version.
- [ ] **6.12 No self-update.** Steps: open the tray menu. Expected: only Show, Disconnect, Report a bug…, Save diagnostics file, Open at login and Quit; the app never offers a new version. If it fails, record: what it showed.

## 7. Pairing, forgetting and login (any OS)

- [ ] **7.1 Forget tells the other computer.** Setup: two paired computers, connected. Steps: on one, click Forget next to the other and confirm. Expected: the other shows "<name> forgot this computer. Pair again to reconnect.", lists nothing as paired, and does not reconnect. If it fails, record: what the other computer showed.
- [ ] **7.2 Forget asks first, from both lists.** Steps: click Forget on a row under Nearby devices, and on one under Paired devices. Expected: both ask "Forget <name>? You'll need to pair again." and Cancel changes nothing. If it fails, record: which list.
- [ ] **7.3 Open at login starts hidden.** Setup: an installed build with "Open at login" on. Steps: log out and in. Expected: no window opens; the tray icon is there (with no tray, the window opens instead); "Show Overdesk" brings the window. If it fails, record: OS and what appeared.
- [ ] **7.4 Names survive a restart.** Steps: pair, quit both apps, start only one. Expected: under Paired devices the other computer has its name, not a string of hex digits. If it fails, record: what is shown.
- [ ] **7.5 A port forward explains itself.** Setup: a Linux VM on NAT networking with a port forwarded to Overdesk on the guest (or a router port forward), paired once by typing the forwarded address. Steps: quit and restart Overdesk in the guest, then click Connect next to it under Paired devices on the other computer. Expected: an error that reads "That computer didn't recognise this connection. If you reach it through a port forward or a virtual machine, connect to its own address instead, or pair them again.", with no VPN advice. If it fails, record: the message shown and the networking mode.

## 8. VPN on one computer (macOS, Windows, Linux)

Do each check once per OS as the computer that turns the VPN on, with the other computer a Mac or any paired machine on the same Wi-Fi or cable LAN. Record the VPN product, whether "allow LAN" is on, and the output of `ifconfig` (macOS, Linux) or `ipconfig /all` (Windows). Overdesk never announces a VPN tunnel address and prefers a peer address on a subnet of one of its own non-tunnel interfaces; it cannot reach a peer that the VPN itself cuts off.

- [ ] **8.1 VPN with "allow LAN" on keeps the link.** Setup: two paired computers, connected. Steps: turn on a WireGuard-style VPN (full tunnel, "allow local network access" on) on one of them. Expected: the session stays, or if it drops it reconnects within a few seconds without touching anything; the Nearby list shows the other computer's LAN address, never a VPN one. If it fails, record: how long it took, the peer's address as shown.
- [ ] **8.2 Turning the VPN on or off redials at once.** Setup: as 8.1, with the link already dropped by a VPN change. Steps: turn the VPN off, then on. Expected: a reconnect starts within about 5 seconds of the network change (the OS interface rescan interval), not after a backoff of tens of seconds. If it fails, record: seconds from the change to "Connecting".
- [ ] **8.3 VPN with "allow LAN" off cannot be bypassed.** Setup: as 8.1, but with the VPN's "allow local network access" or kill switch set to block the LAN. Steps: turn the VPN on. Expected: the computers cannot reach each other and Overdesk does not try to route around the VPN; the screen shows the peer as lost or unreachable and never a VPN address; the notice "Your VPN may be blocking your local network. Turn on Allow LAN access (or Local network sharing) in your VPN app." appears once (not again after you dismiss it, until a connection succeeds). After turning the VPN off, they reconnect on their own within a few seconds. If it fails, record: what the app showed while the VPN was on, and whether the notice came.
- [ ] **8.4 A tunnel is not announced.** Setup: a VPN that is already on before Overdesk starts, then another one started later. Steps: on the other computer, look at the address Overdesk dials (the Connecting screen shows it). Expected: always an address of the shared LAN, for both the tunnel present at start and the one that appeared later. On Windows a renamed adapter is still recognised by its type and description (see 8.7). If it fails, record: the adapter name from `ipconfig /all` and the address dialed.
- [ ] **8.5 A typed address works over the VPN.** Setup: a VPN on that routes to a computer on another network. Steps: type that computer's address manually and connect. Expected: it connects through the VPN as before; only automatic discovery ignores tunnels. If it fails, record: the address and the error text.
- [ ] **8.6 Corporate VPN on Windows.** Setup: the Windows laptop on its office or home LAN with the other computer, paired and connected; then connect the corporate VPN (the one that routes everything or the company network). Steps: note whether the peer stays reachable (the session stays or reconnects), and whether the VPN hint above appeared. Record: the VPN product and version; whether the peer stays reachable; the output of `route print` showing the route to the peer's LAN address; `Get-NetIPInterface` and `ipconfig /all` for the VPN adapter and the physical one; whether the hint showed. Expected: the peer stays reachable, or the hint explains why not. If it fails while the route for the peer's LAN address still points at the physical adapter, or points into the tunnel, note which: this test decides whether the fix that keeps connections on the local network card is built (the roadmap item "Keep connections on the local network card under a VPN").
- [ ] **8.7 Renamed VPN adapter on Windows.** Setup: a WireGuard, OpenVPN, Tailscale or similar adapter, renamed in Network Connections to "Ethernet 9" (no VPN word in the name), the VPN connected. Steps: start Overdesk, look at the log line "VPN active" and at the address the other computer dials. Expected: the log says the VPN is active and the tunnel address is never announced or dialed. If it fails, record: the adapter's Description and type from `Get-NetAdapter | fl Name,InterfaceDescription,ifType`.
- [ ] **8.8 IPv4 and IPv6 (dual-stack, Pro).** Setup: two computers running Overdesk Pro on a LAN that has IPv6 (most home routers hand out `fe80::` and often a global `2...` address; `ifconfig` or `ipconfig` shows them). Steps: (a) start Overdesk Pro and check the log line "controller listening on [::]:24801" (on OpenBSD, or with IPv6 switched off, it says `0.0.0.0:24801` and only IPv4 works; the Free app always says `0.0.0.0:24801`); (b) under "Enter an address instead", type the other computer's IPv6 address in brackets, for example `[2001:db8::5]` or `[fd12::5]:24801`, and connect; (c) type its IPv4 address and connect; (d) on Windows, also with the Windows firewall prompt answered for "Private networks". Expected: both (b) and (c) connect and pair as usual, and automatic discovery still connects. If it fails, record: the address typed, the error text, and `netstat -an | findstr 24801` (Windows) or `netstat -an | grep 24801` (macOS, Linux).

## 9. Diagnostics and bug reports (each OS)

Do these on macOS, Windows, Linux and, if you can, FreeBSD or OpenBSD. Record the OS version Overdesk shows in the file header and compare it with the real one.

- [ ] **9.1 Log file exists and grows.** Steps: start the app, pair and connect with another computer, disconnect. Open the log file (paths in the README, "Reporting a bug"). Expected: timestamped UTC lines for the start (app version, OS and version, architecture, Free), the display, discovery, nearby computers found, the dial and its result, the session started and ended. If it fails, record: the folder listing and what stderr shows when run from a terminal.
- [ ] **9.2 Menu items on each OS.** Steps: open the menu-bar (macOS), tray (Windows) or notification-area (Linux, BSD) menu. Expected: "Report a bug…" and "Save diagnostics file" are in it, above "Open at login", in the Free app and in the Pro app. If it fails, record: OS, desktop, screenshot.
- [ ] **9.3 Report a bug.** Steps: choose "Report a bug…". Expected: the window comes forward with "Saved overdesk-diagnostics-<date>-<time>.txt to Downloads. Attach it to your report."; the file is in the Downloads folder; the default browser opens overdesk.org/support with the app version, edition, OS, OS version, architecture, the paired computers' OS and the file name filled in. If it fails, record: the address in the browser, the notice text.
- [ ] **9.4 Save diagnostics file.** Setup (Windows): a user name with a space in it, such as "Ada Lovelace". Steps: choose "Save diagnostics file" on the computer you are not reporting from. Expected: Finder (macOS), Explorer with the file selected (Windows) or the file manager on the Downloads folder (Linux, BSD) shows the file; same notice as 9.3; no browser opens. If it fails, record: what opened.
- [ ] **9.5 The file reads well and holds no secrets.** Steps: open the file in a text editor. Expected: UTF-8, under 512 KiB, header lines start with "# " (app, edition, OS version, arch, display, VPN, connection state, paired and nearby devices with OS), then log lines, newest last. While you were pairing, the six-digit code is not in it. Search it for: the pairing code, any text you typed or copied during the session, your licence key, your email address. Expected: none found (a device name or a folder path in an error line is fine). If it fails, record: the line.
- [ ] **9.6 macOS Downloads permission.** Setup: macOS, the app has never saved to Downloads. Steps: choose "Save diagnostics file". Expected: macOS may ask whether Overdesk may access the Downloads folder; allow it and the file appears. If you refuse, the file is saved in the Overdesk folder instead, and the notice says where. If it fails, record: the notice text.
- [ ] **9.7 Log rotation.** Steps: with a test build or by appending text, grow `overdesk.log` past 1 MiB, then trigger a log line (connect). Expected: `overdesk.log.1` appears and `overdesk.log` starts small; the diagnostics file holds lines from both, still under 512 KiB. If it fails, record: the folder listing.
- [ ] **9.8 No download folder.** Steps: on Linux, run with `XDG_DOWNLOAD_DIR` set to a folder that does not exist and cannot be created (for example under `/proc`). Choose "Save diagnostics file". Expected: the file is saved in the Overdesk folder and the notice names that folder, not Downloads. If it fails, record: the notice.
- [ ] **9.9 The same items in the window.** Setup: a desktop with no tray (stock GNOME without the AppIndicator extension), or any OS. Steps: look at the bottom of the main window next to "Open at login", and at the "Something went wrong" screen (for example start a second copy, so the port is taken). Expected: "Report a bug…" and "Save diagnostics file" are there and behave exactly as 9.3 and 9.4. If it fails, record: what the window showed.
- [ ] **9.10 Downloads folder moved (Windows).** Setup: in File Explorer, Downloads, Properties, Location, move it to another drive or folder (for example `D:\Files\Downloads`). Steps: choose "Save diagnostics file". Expected: the file is in that folder, not in `%USERPROFILE%\Downloads`, and the notice says Downloads. If it fails, record: where the file went.
- [ ] **9.11 Explorer selects the file (Windows).** Setup: Downloads moved to a folder with spaces and a comma in its name (for example `D:\My Files, old\Downloads`). Steps: choose "Save diagnostics file". Expected: one Explorer window opens on that folder with the file selected, not on Documents. If it fails, record: what Explorer opened.

## 10. Magic Mouse and trackpad gestures (Pro)

Setup for 10.2 onward: a MacBook with an Apple Magic Mouse (or Magic Trackpad) as the source, Overdesk Pro on both computers, a Windows PC as the receiver, paired and connected, the cursor on the PC. Gestures are a Pro feature: with a Free edition the Windows window says "Gestures need Overdesk Pro." and nothing is sent.

- [ ] **10.1 Gesture probe (one minute, do this first).** On the Mac, quit Overdesk, then in Terminal run `OVERDESK_GESTURE_PROBE=1 overdeskd` (or start the app from Terminal with that variable set; the app writes the same lines to its log, see 9.1). With the cursor on the Mac, on the Magic Mouse do: a two-finger double-tap, a two-finger swipe left and right, a one-finger swipe; on the trackpad a three- and four-finger swipe left, right and up, and a pinch. Expected: lines like `gesture probe: type=30 cgs=30 hid=23 motion=1 phase=2 progress=0.0412 vx=0.00 vy=0.00 swipe=0`. Record every distinct line shape: `type` (18, 29, 30, 31 or 32), `hid` (23 is a Dock swipe, 8 a pinch, 22 smart zoom), `motion` (1 sideways, 2 vertical, 3 pinch), the sign of `progress` for a swipe where your fingers moved left, and whether the two-finger double-tap produces any line at all. If nothing at all prints for the Dock swipes, the HID-level tap does not see them and the tap must move to the session level. If the double-tap prints nothing, Mission Control is handled below the event tap and cannot be forwarded this way.
- [ ] **10.2 Two-finger double-tap opens Task View.** Steps: on the Magic Mouse, double-tap with two fingers. Expected: Task View opens on the PC. If it fails, record: the probe line for the double-tap (10.1).
- [ ] **10.3 Two-finger swipe switches desktops.** Setup: two virtual desktops on the PC. Steps: swipe two fingers left, then right. Expected: left goes to the next desktop and right to the previous one (as macOS Spaces: fingers moving right reveal the Space on the left), once per swipe, not once per frame, and a short swipe that springs back does nothing. If the direction is reversed, record that and the sign of `progress` from 10.1.
- [ ] **10.4 The Mac does not switch Spaces meanwhile.** Steps: repeat 10.2 and 10.3 and watch the Mac. Expected: the Mac's Spaces and Mission Control do not react while the cursor is on the PC. If they do, record which gesture, and whether the Mac's Dock then stays stuck (swipe on the Mac afterwards).
- [ ] **10.5 No scroll on the PC during the swipe.** Steps: 10.3 on a page that scrolls sideways. Expected: record whether the page also scrolled sideways (the two-finger swipe also arrives as scroll).
- [ ] **10.6 Trackpad swipes.** Steps: with a trackpad, three- and four-finger swipes left and right (set "Swipe between full-screen applications" to three or four fingers in System Settings), and swipe up for Mission Control. Expected: left and right switch desktops as in 10.3; swipe up does nothing yet (vertical swipes are not forwarded). Record what the probe shows for them.
- [ ] **10.7 The picker appears and applies at once.** Steps: on the PC window, while the Mac is connected, find "Gestures from <Mac name>" with four pickers (Two-finger double-tap: Task View; Swipe left: Next desktop; Swipe right: Previous desktop; Smart zoom: Do nothing). Change Swipe left to "Show desktop (Win+D)" and swipe left on the Mac without reconnecting. Expected: the PC shows the desktop at once. Quit and start the app: the choice is kept.
- [ ] **10.8 The section needs a Mac with a Magic Mouse or trackpad.** Steps: connect another Windows or Linux computer instead of the Mac. Expected: no "Gestures from" section while it is the only peer connected and none was remembered. After a Mac has connected once, the section stays on the idle screen with that Mac's name.
- [ ] **10.9 Free edition.** Steps: with the PC on the Free edition, connect the Mac. Expected: the section says "Gestures need Overdesk Pro." and the Mac sends nothing.
- [ ] **10.10 Linux and BSD receivers, in virtual machines.** Setup: each desktop in a VM on the Windows computer, driven from the MacBook. Give every VM bridged networking (a NAT network hides it from mDNS discovery and QUIC, so the Mac would never find it), and install a build of Overdesk inside it. Where a VM's input path differs from bare metal: the hypervisor on the Windows host may capture the Windows key, Alt+Tab and Ctrl+Alt+arrows before the guest sees them, so set it to pass them through (VirtualBox: Host key combination and "Auto capture keyboard"; VMware: Preferences, Input, "Grab keyboard and mouse input on mouse click"; Hyper-V enhanced session or Virtual Machine Connection with "Apply Windows key combinations" set to "On the virtual machine"), and click into the VM first. Injection inside the guest is the normal Linux path, so a shortcut that works with the VM's own keyboard but not from Overdesk is a real failure; one that fails with both is the hypervisor. Steps: on GNOME, then KDE Plasma, then another desktop (XFCE, for example), and on FreeBSD and OpenBSD with a desktop, open the picker. Expected: GNOME lists Activities overview (Super), Show apps, Previous and Next workspace, Back, Forward, Switch apps and Close tab; KDE lists Overview (Meta+W), Present windows, Previous and Next desktop, Show desktop and the shared ones; any other desktop lists only Switch apps, Back, Forward, Close tab and Do nothing. Each chosen action works with the desktop's default shortcuts; record any that does not, with `echo $XDG_CURRENT_DESKTOP` and `echo $XDG_SESSION_TYPE` (Wayland sessions need the portal, see 2.5).
- [ ] **10.11 A Mac receives from a Mac.** Setup: a Magic Mouse on one Mac driving another Mac. Steps: two-finger double-tap, two-finger swipe left and right, smart zoom. Expected: no picker; Mission Control opens (Ctrl+Up), the Space changes (Ctrl+Left/Right) and smart zoom zooms. Note this uses the Mac's own keyboard shortcuts for Mission Control and Spaces: if you turned them off in System Settings, Keyboard, Shortcuts, Mission Control, nothing happens, and the Spaces animation does not follow the fingers.

## 11. Recovery and hot-plug (Linux VMs, added 2026-11-29)

- [ ] **11.1 Wayland portal restart.** Setup: a Wayland session (GNOME or KDE) connected to the Mac. Steps: end the portal mid-session (`systemctl --user restart xdg-desktop-portal`) or log the EIS client out. Expected: a "portal ended" warning, then sharing works again without restarting Overdesk (the consent dialog may ask again). If it fails, record: stderr and the portal version.
- [ ] **11.2 No leaked remote-desktop session.** Steps: start a connection, refuse the consent dialog, try again twice. Expected: no stale "remote desktop" indicator or session stays behind after Overdesk quits.
- [ ] **11.3 Tablet plugged in mid-session (X11).** Steps: while connected, add a USB tablet to the VM (or a graphics tablet). Expected: moving it moves the peer's cursor smoothly, no jump to an edge.
- [ ] **11.4 Resolution change mid-session (X11).** Steps: change the VM's resolution or add a monitor while connected. Expected: edges and the tablet's scale follow the new size.
- [ ] **11.5 Password managers stay private (X11).** Steps: copy a password from a password manager, then ordinary text. Expected: the password never reaches the Mac; the text does.
- [ ] **11.6 Login item with a space in the path.** Steps: run the AppImage from a folder with a space in its name (e.g. `~/My Apps`), turn on Open at login, log out and in. Expected: Overdesk starts.

## 12. Security checks (added 2026-11-29, round 3)

- [ ] **12.1 macOS secure input (Mac).** Steps: turn on Terminal, Secure Keyboard Entry (or focus a password field), then move the cursor to the other computer. Expected: input stays on the Mac and the window says why; turning Secure Keyboard Entry on while the other computer has input ends the handoff within a second.
- [ ] **12.2 Stuck keys with an administrator window (Windows).** Steps: drive the PC from the Mac; hold Ctrl while an elevated window (e.g. Task Manager) is in front; release Ctrl; click a normal window. Expected: Ctrl is not stuck afterwards.
- [ ] **12.3 Forged X11 messages (Linux VM, X11).** Steps: while connected, from another X program send a ClientMessage with data 3, then 1, to Overdesk's hidden capture window (e.g. `xdotool` or a small script). Expected: capture keeps working, nothing grabs or quits.
- [ ] **12.4 Wayland partial consent (Linux VM, Wayland).** Steps: in the portal dialog grant only the keyboard. Expected: an error, no saved token; the next start asks again; a full grant is remembered.
- [ ] **12.5 Keyring without a default collection (Linux VM).** Steps: in a session whose keyring has no default (login) collection, start Overdesk, pair, log out and in. Expected: the pairing still works (the key fell back to the private file, never the session keyring).
- [ ] **12.6 A second launch (Windows, Linux).** Steps: with Overdesk running (window or tray), start it again. Expected: no second tray icon or input hook, and the first window comes forward (see 17.1).
- [ ] **12.7 Taking control back.** Steps: while the other computer drives this one, press a key here. Expected: this computer takes over and the other one cannot pull control back for about a second, even if its cursor is still at the edge.


## 13. Concurrency checks (added 2026-11-29, round 4)

- [ ] **13.1 Wayland consent left open (Linux VM, Wayland).** Steps: while connected, end the portal (`systemctl --user restart xdg-desktop-portal`), push the cursor to the edge so the consent dialog appears, and leave it unanswered for a minute. Expected: the Mac keeps its own input and the connection stays up (no drop while the dialog waits); answering it makes sharing work again.
- [ ] **13.2 Input permission revoked mid-session (Mac).** Steps: while the Mac drives the other computer, remove Overdesk from System Settings, Privacy & Security, Input Monitoring (or Accessibility). Expected: control comes back to the Mac at once instead of the other computer staying "driven".
- [ ] **13.3 Restart after an update (Windows).** Steps: install an update from the tray (or use Restart in the app). Expected: one tray icon afterwards, no ghost icon that vanishes on hover.
- [ ] **13.4 Login start on a slow session (Linux VM).** Steps: Open at login on, log out and in. Expected: the window (or the tray) appears without a frozen blank window; on a desktop without a tray the window still opens.

## 14. Performance checks (added 2026-11-29, round 5)

- [ ] **14.1 Idle Wayland clipboard (Linux VM, Wayland).** Steps: connect, copy a long text, leave both computers idle for a minute while watching `top`. Expected: Overdesk stays near 0% CPU; copying a new text still reaches the other computer within about a second.
- [ ] **14.2 Monitor plugged in mid-session (Mac).** Steps: while connected, plug in or unplug a display, or change the resolution, then push the cursor to the shared edge. Expected: within a few seconds the session reconnects by itself and the edge follows the new layout (round 16: a display change restarts the session).
- [ ] **14.3 Busy Wayland injector (Linux VM, Wayland).** Steps: drive the VM from the Mac, move the mouse fast in circles for several seconds, then stop and point at a small target. Expected: the cursor lands where it should, with no lasting offset.

## 15. Two computers at once (added 2026-11-30, round 7)

- [ ] **15.1 Crossing right after typing on the other computer.** Steps: type a key on the PC, then within a second push the Mac's cursor onto the PC. Expected: the cursor stays on (or comes back to) the Mac and the Mac's keyboard and mouse keep working; a second later the crossing works normally.
- [ ] **15.2 Restart from the tray when started at login (Windows, Linux).** Steps: with Open at login on, log out and in so Overdesk starts in the tray, then trigger a restart (Restart after a permission change or an update). Expected: it comes back in the tray without opening its window.
- [ ] **15.3 Diagnostics twice.** Steps: choose Save diagnostics file twice. Expected: one `overdesk-diagnostics.txt` in Downloads, holding the newer report.

## 16. Final sweep (added 2026-11-30, round 10)

- [ ] **16.1 Password prompt while driving the other computer (Mac).** Steps: drive the PC from the Mac, then trigger a password prompt on the Mac (e.g. run `sudo -v` in Terminal beforehand on a timer, or open a Keychain prompt) without moving the mouse. Expected: within a moment the Mac's keyboard comes back to the Mac and the prompt can be typed into.
- [ ] **16.2 Pairing screen names the computer.** Steps: pair a new computer. Expected: the screens say the computer's name (or "the other computer"), never an IP address.
- [ ] **16.3 Escape chord held across the edge (Linux, Wayland).** Steps: hold Ctrl+Alt+Super, cross to the other computer, press Esc. Expected: control comes back at once.

## 17. Second launch brings the window forward (added 2026-11-30)

- [ ] **17.1 Window hidden in the tray (Windows, Linux).** Steps: close the window so Overdesk sits in the tray, then start Overdesk again (Start menu or launcher). Expected: the running copy's window comes forward; no second process, tray icon or input hook.
- [ ] **17.2 Window already open (Windows, Linux).** Steps: with the window open behind other windows (or minimised), start Overdesk again. Expected: the same window comes to the front.
- [ ] **17.3 After a crash (Linux).** Steps: kill Overdesk with `kill -9`, start it, then start it a second time. Expected: the first start works despite the leftover socket file, and the second brings its window forward.

## 18. Hardware-only checks (added 2026-11-30)

- [ ] **18.1 Password manager copy (Linux, X11).** Steps: copy a password from a password manager (KeePassXC), then copy plain text. Expected: the password is not sent to the other computer; the plain text is.
- [ ] **18.2 Fast mouse (Windows).** Setup: Enhance pointer precision on. Steps: drive the other computer with a 1000 Hz mouse, then with a faster one (2000 Hz or more). Expected: the pointer moves at the same speed with both. Note it if the faster one feels slower.

## 19. Review round 11 (added 2026-11-30)

- [ ] **19.1 CPU while driving (Mac).** Steps: drive the PC for a minute with the window open and visible, then check Overdesk in Activity Monitor. Expected: CPU stays low (a few percent) and the window's animation is smooth. The window now draws without the GPU.
- [ ] **19.2 Hidden cursor comes back (Mac).** Steps: drive the PC, then stop touching the Mac's mouse; also try revoking Accessibility while driving. Expected: the Mac's cursor is hidden while driving and shows again as soon as control comes back, even with no mouse movement.
- [ ] **19.3 Escape chord stays local (Mac, Windows, X11).** Steps: while driving, press the escape chord. Expected: control comes back; the other computer receives no Esc.
- [ ] **19.4 Media keys while driving (Mac).** Steps: while driving, press play, volume and brightness keys. Expected: nothing changes on the Mac; power and sleep keys still work.
- [ ] **19.5 Held modifier across the edge (Mac).** Steps: hold Shift or Cmd, cross to the other computer, release it there, come back. Expected: no key stays held on the Mac.
- [ ] **19.6 Windows hook recovery.** Steps: stall the PC briefly (heavy load) while driving it from itself, so Windows removes the hook. Expected: after recovery the escape chord works and no key is stuck.
- [ ] **19.7 X11 connection lost (Linux VM, X11).** Steps: while driving, restart the X session or kill the capture. Expected: the other computer gets its keyboard and mouse back.
- [ ] **19.8 Wayland release refused (Linux VM, Wayland).** Steps: while driving, stop the desktop portal. Expected: the session ends and local input works.
- [ ] **19.9 Both cross at once.** Steps: on both computers push the cursor across the shared edge within the same moment. Expected: neither gets stuck; both end up in control of their own computer, and the next crossing works.
- [ ] **19.10 Slow hand back.** Steps: while the other computer is in control, move this computer's mouse very slowly. Expected: control comes back to this computer.

## 20. Review round 12 (added 2026-11-30)

- [ ] **20.1 Window look and CPU (Mac).** Steps: open the window in light and dark mode, resize it, then drive the PC for a minute with the window visible. Expected: the soft background glow looks as before, resizing is smooth, and Overdesk uses only a few percent CPU in Activity Monitor.
- [ ] **20.2 Greek accents (Windows or Linux to Mac).** Steps: with a Greek layout on the computer you type on, type ά έ ή ί ό ύ ώ, ϊ ϋ and ΐ ΰ on the other computer. Expected: each arrives as one accented letter. Repeat with Czech č š ž ř.
- [ ] **20.3 Pause and Num Lock (Windows).** Steps: drive the Mac and Linux from the PC; press Pause and Num Lock. Expected: Num Lock toggles the keypad, Pause does not.
- [ ] **20.4 ISO Mac keyboard.** Steps: on a Mac with an ISO (UK/European) keyboard, type the § key and the key left of Z on the PC. Expected: the same characters appear as typing them on the PC's own keyboard.
- [ ] **20.5 Keypad with Num Lock (Linux X11).** Steps: drive Linux; with Num Lock on, type keypad digits; with it off, keypad arrows. Expected: digits and arrows respectively.
- [ ] **20.6 Escape chord twice in a row (Linux Wayland).** Steps: drive the VM, press the escape chord, cross again, press it again. Expected: one press works each time.
- [ ] **20.7 A stranger stalls pairing.** Steps: open pairing on the Mac; from another machine run a plain TLS connection to the Overdesk port and keep it open; then pair the PC. Expected: the PC pairs within a few seconds.
- [ ] **20.8 Declining strangers.** Steps: decline three pairing prompts from a stranger, then pair your own PC. Expected: pairing works at once.
- [ ] **20.9 Peer grabs focus repeatedly.** Steps: on the PC, push the cursor onto the Mac every second while you use the Mac's mouse. Expected: after a few tries the PC has to wait longer and longer before it can take over; your mouse keeps working.
- [ ] **20.10 Clipboard flood.** Steps: on the PC, copy different text many times a second for 10 s (script). Expected: the Mac stays responsive and ends with the last text.
- [ ] **20.11 Show a minimised window.** Steps: minimise the window, then use the tray's Open (or start Overdesk again). Expected: the window comes back.

## 21. Review round 13 (added 2026-11-30)

- [ ] **21.1 Window smoothness and CPU (Mac).** Steps: drive the PC with the window visible for a minute; resize the window. Expected: the ribbon moves smoothly (it now redraws 15 times a second), CPU stays low, text looks as before (the fonts are smaller files now), including Greek names such as Γιώργος.
- [ ] **21.2 Crossing back and forth.** Steps: type on the Mac, cross to the PC and back, ten times within a minute. Expected: every crossing works at once; none is refused.
- [ ] **21.3 Pushing at a refused edge.** Steps: on the PC, keep typing; on the Mac push the cursor onto the PC and keep pushing. Expected: the Mac's cursor jumps back to the middle of the Mac and stays there; no flicker.
- [ ] **21.4 Screen lock while driving (Mac, Windows).** Steps: drive the other computer for longer than this computer's screen-lock or display-sleep time. Expected: note whether this computer locks or sleeps while you are using the other one. (If it does, report it: Overdesk should keep it awake.)
- [ ] **21.5 Closing pairing.** Steps: open pairing; from another machine start a pairing and leave the code unanswered; close the pairing window. Expected: it closes at once.
- [ ] **21.6 Reconnect without polling.** Steps: with two paired computers, restart Overdesk on one, then turn Wi-Fi off and on. Expected: they reconnect within a few seconds each time.
- [ ] **21.7 Fake Shift (Windows).** Steps: with NumLock on, hold Shift and press arrow keys on the numpad while driving the Mac. Expected: text is selected on the Mac.
- [ ] **21.8 Japanese kana key (Linux).** Steps: if you have a JIS keyboard, press the kana key while driving another computer. Expected: it toggles kana there.
- [ ] **21.9 Long store path (Linux).** Steps: set OVERDESK_HOME to a folder with a very long path, start Overdesk, then start it again. Expected: the window comes forward.

## 22. Review round 14 (added 2026-11-30)

- [ ] **22.1 Resting hand while driven.** Steps: let the other computer drive this one; rest a hand on this computer's mouse or trackpad (tiny jitter) for a few minutes. Expected: control stays with the other computer until you deliberately move this mouse.
- [ ] **22.2 Long drag.** Steps: on this computer start a slow drag (hold the button for 10+ s) while the other computer pushes its cursor across. Expected: the drag is never interrupted.
- [ ] **22.3 Someone else grabs while you use the mouse mid-screen.** Steps: use this computer's mouse in the middle of the screen while the other computer pushes across. Expected: this computer keeps control.
- [ ] **22.4 Pairing after strangers.** Steps: decline several pairing codes from a stranger, then click Pair a device and pair your own computer. Expected: it pairs at once.
- [ ] **22.5 Reconnect after Wi-Fi loss and sleep.** Steps: sleep one computer for a minute, or drop Wi-Fi; wake it. Expected: they reconnect within seconds, even on weak Wi-Fi.
- [ ] **22.6 Permissions on a new Mac.** Steps: first launch, grant both permissions. Expected: Overdesk starts by itself, or asks to be reopened if macOS needs it; never the "couldn't set up" screen.
- [ ] **22.7 Sign-in code in another browser (website).** Steps: request a sign-in code in one browser and type it in another. Expected: "That code was requested in a different browser. Request a new code here."

## 23. Review round 15 (added 2026-11-30)

- [ ] **23.1 Reconnect from either side.** Steps: on the computer with the lower id, block inbound UDP in its firewall; restart Overdesk on the other. Expected: within about 30 s they reconnect anyway (the other side dials).
- [ ] **23.2 Wi-Fi stall.** Steps: while connected, walk the laptop to a weak Wi-Fi spot or toggle power saving so the link stalls for 3-4 s. Expected: the session survives; held keys are not released mid-typing.
- [ ] **23.3 Large copy memory.** Steps: copy a ~1 MB text on one computer, paste on the other; watch Overdesk's memory in Activity Monitor/Task Manager. Expected: it rises by about 1-2 MB at most and stays there, not more.
- [ ] **23.4 Own pairing is never cancelled.** Steps: start pairing a new computer from this one; while the code is showing, wake your other paired computer. Expected: the pairing on screen continues.
- [ ] **23.5 Sign-in while someone else asks.** Steps (website): request a sign-in code; from another browser request three codes for the same address. Expected: your first code still works in your browser.

## 24. Review round 16 (added 2026-11-30)

- [ ] **24.1 Monitor plugged in mid-session.** Steps: while connected, plug in or unplug a display. Expected: the link drops briefly and reconnects on its own within a few seconds; the screen edges match the new layout.
- [ ] **24.2 Linux desktop restart (Wayland/X11).** Steps: while Overdesk runs, restart the compositor or log out and in. Expected: crossing to the other computer works again without restarting Overdesk.
- [ ] **24.3 Windows in a VM or over Remote Desktop.** Steps: run Overdesk in a Hyper-V/VMware guest or an RDP session and push the cursor at the shared edge. Expected: the cursor crosses; motion reaches the other computer.
- [ ] **24.4 Pen or touch screen (Windows).** Steps: move with a pen or touch to the edge. Expected: same as 24.3.
- [ ] **24.5 Stranger keeps pairing.** Steps: decline more than five codes from a stranger. Expected: this window says "Someone on your network keeps trying to pair with this computer. Pairing will open again in N seconds."; your own computer trying then sees "The other computer isn't accepting pairing right now. Try again in a minute."
- [ ] **24.6 Store folder permissions (Linux).** Steps: chmod 775 the Overdesk folder, restart Overdesk. Expected: paired computers still connect; the folder is back to 700.
- [ ] **24.7 Memory after the Keychain change (Mac).** Steps: open Overdesk (and Overdesk Pro), wait a minute, check Memory in Activity Monitor. Expected: tens of MB less than before (the whole login keychain is no longer kept in memory); no Keychain prompt appears.

## 25. Review round 17 (added 2026-11-30)

- [ ] **25.1 Keychain prompt (Mac).** Steps: lock the login keychain (Keychain Access › Lock), then open Overdesk. Expected: the keychain asks for your password; you have plenty of time to type it; Overdesk then starts normally. If you cancel, the message says Overdesk couldn't read its saved security key and to allow the prompt, then try again.
- [ ] **25.2 Memory (Mac).** Steps: open Overdesk, wait a minute, check Memory in Activity Monitor. Expected: well under 100 MB.
- [ ] **25.3 Newer peer, older peer.** Steps: connect this build to a computer running an older Overdesk. Expected: the session works; nothing drops when one side sends something the other doesn't know.
- [ ] **25.4 Display change on Wayland.** Steps: start a session right after logging in (Wayland). Expected: it isn't restarted by itself a few seconds later.
- [ ] **25.5 Pen/touch while driving (Windows).** Steps: drive the other computer with a pen or touch screen, lift and touch elsewhere. Expected: no jump on the other computer from the lift.
- [ ] **25.6 Renamed computer.** Steps: rename this computer in its settings, then reconnect. Expected: the other computer shows the new name.

## 26. Review round 18 (added 2026-11-30)

- [ ] **26.1 Windows hook lost while driving.** Steps: drive the other computer holding a key, then make Windows drop Overdesk's keyboard hook (heavy load, or a debugger pause). Expected: control comes back to this computer and nothing stays held on the other one.
- [ ] **26.2 Wayland pointer after local use.** Steps: on the computer being controlled (Wayland), move its own mouse, then drive it from the other computer. Expected: the pointer starts where it should, with no offset.
- [ ] **26.3 Mac input permission toggled.** Steps: while Overdesk runs, turn its Input Monitoring permission off and on. Expected: crossing works again within about a second and no key stays held. Activity Monitor shows Overdesk near 0% CPU when idle.
- [ ] **26.4 Key held through a lost tap or hook (Mac, Windows).** Steps: hold Shift locally, cause a tap or hook loss (26.1 / 26.3), release Shift. Expected: Shift isn't stuck in local apps.
- [ ] **26.5 Click past the edge (Mac).** Steps: drive a Mac, push its pointer past a screen edge, click. Expected: the click lands where the pointer is shown.
- [ ] **26.6 Pairing after a stale attempt.** Steps: start pairing from another computer, cancel, wait 15 s with the window in the background, try again. Expected: no pairing prompt appears until this computer's window is in front again.

## 27. Review round 19 (added 2026-11-30)

- [ ] **27.1 Monitor change on Linux (X11 and Wayland).** Steps: while connected, plug in or unplug a display, or change the resolution. Expected: the link drops briefly and comes back within a few seconds; the screen edges match the new layout. With no change, the session is never restarted by itself.
- [ ] **27.2 Stuck injector.** Steps: on the computer being controlled, make it very busy (a heavy build, or a modal system dialog), then move the mouse fast from the other computer for ten seconds. Expected: keys and clicks still arrive in order; some motion may be skipped; nothing freezes and the session stays up.
- [ ] **27.3 Mac input permission lost and back.** Steps: while Overdesk runs, turn its Input Monitoring permission off, wait 10 s, turn it on. Expected: one recovery only (Overdesk's log shows it once, not repeatedly); crossing works again; idle CPU near 0%.
- [ ] **27.4 Store folder open to others (Linux/Mac).** Steps: `chmod 777` the Overdesk settings folder, restart Overdesk. Expected: Overdesk will not load its identity from the folder, so it does not connect, and the window or the log says "Other users on this computer can change Overdesk's settings folder, so Overdesk won't trust it or its paired devices. Run: chmod -R go-w '<folder>'". After running it and restarting, the paired computers connect.
- [ ] **27.5 Unpair, then reconnect.** Steps: forget the other computer while connected. Expected: the session ends and it can't reconnect without pairing again.

## 28. Review round 20 (added 2026-11-30)

- [ ] **28.1 Settings folder open to others (Linux/Mac).** Steps: `chmod 777` the Overdesk settings folder while Overdesk runs, then try to connect from the paired computer. Expected: the window says "Other users on this computer can change Overdesk's settings folder, so Overdesk won't trust it or its paired devices. Run: chmod -R go-w '<folder>'". Run that command (paste it as shown, on a Mac too): the paired computer connects again without restarting Overdesk.
- [ ] **28.2 First run is private.** Steps: with no Overdesk settings folder, start Overdesk, then `ls -ld` the folder. Expected: `drwx------`.
- [ ] **28.3 Quick reconnect after a crash.** Steps: while connected, force-quit Overdesk on the other computer and start it again at once. Expected: it reconnects within about a second, without a "busy" pause.
- [ ] **28.4 Huge scroll from the other computer.** Steps: drive a Mac or a Wayland computer and flick a trackpad hard in a long document. Expected: it scrolls fast but not from top to bottom in one jump.
- [ ] **28.5 Pinch or rotate cut off (Mac, Pro).** Steps: drive a Mac, start a pinch, and disconnect mid-pinch. Expected: no extra zoom step when it ends.

## 29. Review round 21 (added 2026-12-01)

- [ ] **29.1 Drag along the edge.** Steps: drive the other computer, hold the mouse button and drag along the edge of its screen that faces this one (a scrollbar or a text selection). Expected: the pointer keeps sliding along the edge; it does not freeze and does not cross back until you let go.
- [ ] **29.2 UAC or lock screen while driving (Windows).** Steps: drive the other computer from a Windows PC, then trigger a UAC prompt, press Ctrl+Alt+Del or lock the PC. Expected: within about a second control is back on the Windows PC; nothing you type lands on the other computer; after you dismiss the prompt, crossing works again.
- [ ] **29.3 Exact pointer on Windows.** Steps: drive a Windows PC (1920, 3840 and 5120 wide, mixed scaling if you have it) and move slowly to the far right and bottom edges and a few points in between. Expected: the pointer lands on the exact pixel, with no one-pixel jump or drift.
- [ ] **29.4 Idle with no one connected.** Steps: open Overdesk with no other computer connected and move the mouse around for 30 s. Expected: Overdesk stays near 0% CPU. Then connect, cross over and back, disconnect and connect again: crossing works each time and typing is unaffected.
- [ ] **29.5 Close to tray on Wayland (Linux).** Steps: with a tray, close the window; then quit and start Overdesk with `--background`. Expected: closing minimizes it and Show from the tray brings it back; the window no longer says it's ready to pair once hidden. The background start comes up minimized, not on screen.
- [ ] **29.6 Forget a computer with a long name.** Steps: forget a paired computer whose name is very long. Expected: the question wraps on its own line above the buttons, inside the panel.
- [ ] **29.7 Unreadable computer name.** Steps: run where the computer name can't be read. Expected: sentences read "Cursor is on this computer" and "Share this computer's keyboard…", with a small "t".
- [ ] **29.8 Two network addresses.** Steps: give the other computer both Wi-Fi and Ethernet on the same network and leave it running for a few minutes. Expected: it stays connected; the address Overdesk uses doesn't keep changing.

## 30. Review round 22 (added 2026-12-01)

- [ ] **30.1 A paired computer switched off.** Steps: pair two computers, then switch one off and leave the other open for five minutes. Expected: the window stays on its normal page; it never keeps flashing "Connecting…". Switch the computer back on: they reconnect within about a minute.
- [ ] **30.2 Cancel after "Codes match".** Steps: start pairing, choose "Codes match", then Cancel. Expected: the window goes back to normal with no error, and your other paired computers still reconnect on their own.
- [ ] **30.3 Pairing still works, a little slower.** Steps: pair two computers. Expected: it works as before (about a quarter of a second slower). Declining the code on one side frees pairing on the other within about 2 s.
- [ ] **30.4 Mouse hook refused while driving (Windows).** Steps: drive the other computer, and check normal driving and clicking still behave. If you can make Windows refuse the mouse hook (heavy load), control should come back to the PC and no click should land on both computers.
- [ ] **30.5 Capture lost and rebuilt (Mac, Windows).** Steps: while driving, turn off Overdesk's Input Monitoring permission (Mac) or end the session abnormally (Windows). Expected: control comes back to this computer and keys and mouse work; once allowed again, crossing works without restarting Overdesk.
- [ ] **30.6 Escape chord on the computer being controlled.** Steps: let another computer drive this one, then press the escape chord here. Expected: control comes back to this computer at once.
- [ ] **30.7 Wayland edges with no neighbour (GNOME, KDE).** Steps: with the other computer to the right only, push the pointer against the left, top and bottom edges and click a title-bar button there. Expected: no pause and no lost click. The right edge still crosses.
- [ ] **30.8 Pointer speed change (Windows).** Steps: change the pointer speed in Settings while connected, then drive the other computer. Expected: the new speed applies without restarting Overdesk.
- [ ] **30.9 Private copy after an X server hiccup (Linux X11).** Steps: restart the clipboard manager (or anything that drops X connections), then copy from a password manager. Expected: the copy is not shared.
- [ ] **30.10 Big copy on Wayland.** Steps: copy a very large text and leave it while connected. Expected: Overdesk stays near 0% CPU; a new small copy still reaches the other computer within about 5 s.
- [ ] **30.11 First start of Pro (Linux/Mac).** Steps: with no Overdesk settings folder, open Overdesk Pro first, then `ls -ld` the folder and `ls -l` its `overdesk.lock`. Expected: `drwx------` and `-rw-------`.
- [ ] **30.12 Saved names after the update.** Steps: with paired computers whose names were saved by an older build, update and open Overdesk. Expected: the names, systems and sides are all still there.

## 31. Review round 23 (added 2026-12-01)

- [ ] **31.1 Click Connect while a reconnect is retrying.** Steps: with a paired computer switched off (Overdesk keeps retrying it quietly), click Connect or Pair for another computer, or start pairing from another computer. Expected: it starts at once; nothing is ignored and nobody is told "busy".
- [ ] **31.2 The other side presses Disconnect.** Steps: connect two computers, press Disconnect on one. Expected: the other shows "<name> disconnected." and doesn't reconnect by itself.
- [ ] **31.3 Resolution change mid-session.** Steps: change a display's resolution while connected. Expected: both reconnect quietly within a few seconds, with no "Lost connection" screen; the new edges work.
- [ ] **31.4 No keystroke hook while nobody is connected (Windows, X11).** Steps: open Overdesk with no other computer connected. Windows: check (Process Explorer or similar) that no low-level keyboard hook is installed; X11: `xinput test-xi2 --root` shows Overdesk isn't selecting raw key events. Connect a computer: within about a second keys work as before, including the escape chord. Disconnect: the hook goes away again.
- [ ] **31.5 Pushing at a pinned edge (Windows).** Steps: drive the other computer and keep pushing the mouse against the edge for 10 s, then click and scroll. Expected: control stays on the other computer; no "control returned" and no reinstall in the log.
- [ ] **31.6 Pinch from a Mac to Windows.** Steps: pinch slowly on a Mac trackpad while driving a Windows PC (Ctrl+wheel zoom in a browser). Expected: zoom steps smoothly, Ctrl isn't stuck afterwards.
- [ ] **31.7 Wayland portal stall (Linux).** Steps: while connected, `kill -STOP` the xdg-desktop-portal process, move to the other computer and back, then `kill -CONT` it. Expected: within about 2 s your local keyboard and mouse work again; Overdesk recovers afterwards.
- [ ] **31.8 GNOME Wayland clipboard.** Steps: on GNOME Wayland, leave Overdesk connected for a minute. Expected: one log line saying the clipboard can't be shared there; no repeated connections.
- [ ] **31.9 Hardened runtime (Mac).** Steps: install the packaged app, update it, start it. Expected: `codesign -dv Overdesk.app` shows `runtime`; pairing still works with no repeated Keychain prompts.
- [ ] **31.10 Settings folder chmod hint with a quote (Linux/Mac).** Steps: use a settings folder whose path contains `'`, make it group-writable. Expected: the shown command works when pasted.
- [ ] **31.11 Typed address hint.** Steps: type `my-pc.local` in the address box. Expected: "Type an IPv4 address like 192.168.1.50".
- [ ] **31.12 Gesture choice applies at once.** Steps: change a gesture choice and use the gesture straight away. Expected: the new choice applies.

## 32. Review round 24 (added 2026-12-01)

- [ ] **32.1 Discovery no longer announces a fixed identity.** Steps: on a Mac, run `dns-sd -B _overdesk._udp` (or `avahi-browse -r _overdesk._udp` on Linux) next to a running Overdesk. Expected: the announced name is a random-looking id that changes at midnight UTC, and the computer's name appears only while "Pair a device" is open. Paired computers still find each other and reconnect, also across midnight.
- [ ] **32.2 Unpaired computers appear only while pairable.** Steps: on computer B close "Pair a device". Expected: B disappears from A's list of nearby devices within a few seconds; it comes back as soon as B opens "Pair a device" again.
- [ ] **32.3 Pairing prompt names the address.** Steps: start pairing from a computer that isn't paired yet. Expected: the prompt on the other side says "the other computer (<its address>)", not a name it announced.
- [ ] **32.4 Quitting reads as leaving.** Steps: connect two computers, quit Overdesk on one. Expected: the other shows "<name> disconnected." (not "Lost connection") and doesn't keep redialling.
- [ ] **32.5 A dead capture on the driven computer.** Steps: let another computer drive this one, then turn off Input Monitoring (Mac) or kill the hook (Windows) here. Expected: control goes back to the other computer's own screen at once.
- [ ] **32.6 Escape chord's Escape stays private.** Steps: while driving, press the escape chord with a text editor focused on the local computer. Expected: control comes back and no Escape reaches the local editor.
- [ ] **32.7 Idle mouse input off (Windows, X11).** Steps: open Overdesk with nobody connected and move the mouse for a minute. Expected: Overdesk stays near 0% CPU with no 1 s timer wakeups; connecting a computer brings crossing back within a second.
- [ ] **32.8 Caps lock after an idle period (Windows).** Steps: turn caps lock on while nobody is connected, then connect and type on the other computer. Expected: the other side types capitals.
- [ ] **32.9 Keys typed right after crossing (Wayland).** Steps: cross to the other computer and type at once. Expected: the first letters arrive there, none on the local computer.
- [ ] **32.10 Mac pinch from a peer.** Steps: pinch hard and fast on a trackpad driving a Mac. Expected: zoom works, no runaway zoom.
- [ ] **32.11 Stranger holding the pairing slot.** Steps: from a third machine, repeatedly open a connection to Overdesk's port and send nothing (a TLS client that stalls). Expected: after a few tries that address is ignored for 10 minutes, and pairing between your own computers still works.
- [ ] **32.12 Android TV needing Pro.** Steps: with a paired Android TV and no Pro, leave Overdesk open for 5 minutes. Expected: no repeated dialling or flashing notice.
- [ ] **32.13 A failed connection doesn't stop reconnects.** Steps: let a connection fail with an error screen, leave the window hidden. Expected: paired computers still reconnect by themselves when they come back.
- [ ] **32.14 CLI listener.** Steps: run `overdeskd` listening, and have a stranger's pairing fail. Expected: the CLI prints the error and keeps listening.
- [ ] **32.15 Settings left by a crash.** Steps: kill Overdesk during a save (or create a `cert.der.123.1.tmp` file in the settings folder), restart. Expected: the stray `.tmp` file is gone.

## 33. App animation (added 2026-12-01)

- [ ] **33.1 Motion on.** Steps: with the system's reduce-motion setting off, step through the screens (Pair a device, Connecting, Check the code, Connected), hover and press buttons and device rows, cross the cursor to the other computer, and let a device appear and leave. Expected: a short fade between screens, hover and press that ease in, the teal highlight gliding to the other screen, devices fading in and out; light and dark both look right.
- [ ] **33.2 Reduce motion (Mac).** Steps: turn on System Settings → Accessibility → Display → Reduce motion, then repeat 33.1 (switching back to Overdesk is enough to pick it up). Expected: every change is instant.
- [ ] **33.3 Reduce motion (Windows).** Steps: turn off Settings → Accessibility → Visual effects → Animation effects, switch back to Overdesk, repeat 33.1. Expected: every change is instant.
- [ ] **33.4 Reduce motion (Linux, GNOME and KDE).** Steps: turn on the desktop's reduced-motion setting (or turn animations off), restart Overdesk, repeat 33.1. Expected: every change is instant.
- [ ] **33.5 Idle cost.** Steps: leave the packaged app on the Pair a device screen and watch Activity Monitor or Task Manager for a minute. Expected: about 0% CPU.

## 34. Review round 25 (added 2026-12-01)

- [ ] **34.1 Re-pair after updating.** Steps: update both computers to this build. Expected: they show as paired but don't find each other until you pair them again (the discovery key is new); after pairing, each lists the other once, not twice.
- [ ] **34.2 Nothing announced when there's nothing to find.** Steps: on a computer with no paired devices and "Pair a device" closed, run `dns-sd -B _overdesk._udp` (or `avahi-browse -r _overdesk._udp`) from another machine. Expected: no Overdesk instance. Open "Pair a device": one instance appears with a random id, different each time the screen is reopened. Paired computers announce ids that change at midnight UTC.
- [ ] **34.3 Sleep across midnight.** Steps: put a paired laptop to sleep before midnight UTC and wake it after. Expected: within 10 minutes the other computer finds it again.
- [ ] **34.4 Forget stops recognition.** Steps: Forget computer B on A. Expected: B no longer shows A as nearby; pairing again works.
- [ ] **34.5 Flaky Wi-Fi while pairing.** Steps: start pairing on a network that drops once. Expected: you can try again straight away; a device that hangs up three times is refused for 10 minutes.
- [ ] **34.6 Unreadable peers file.** Steps: `chmod 000 peers.txt` in the settings folder (or hold it open exclusively on Windows), start Overdesk, connect a computer, then restore the permission. Expected: a notice says the saved devices couldn't be read; the file is unchanged afterwards (sides and names intact).
- [ ] **34.7 Keyboard only.** Steps: unplug the mouse (or don't touch it) and use Tab, Shift+Tab, Enter and Space on every screen: Pair a device, Connecting, Check the code, Connected, Lost, Error, Permissions. Expected: every button and the address box can be reached in order with a visible ring, the page scrolls to keep the focused control in view, and nothing traps focus. "Open at login" and the gesture choices work by keyboard.
- [ ] **34.8 Tray with a screen reader.** Steps: with VoiceOver (Mac) or Narrator (Windows), open the tray menu. Expected: it reads the status line ("Connected to X, cursor on X" or similar), "Pair a device…", "Connect to <name>" for each paired device nearby, and Disconnect; choosing them works.
- [ ] **34.9 Hover and press.** Steps: in light and dark, hover and press the main button and a secondary one. Expected: a clearly visible change, and the main button's white text stays easy to read while hovered.
- [ ] **34.10 Ribbon at rest.** Steps: while connected, switch to another app, then turn on reduce motion. Expected: the moving light on the connection line stops in both cases.
- [ ] **34.11 X11 clipboard without a manager.** Steps: on a bare X11 window manager (i3, no clipboard manager), copy text on the other computer, then paste here. Expected: the text pastes.
- [ ] **34.12 Wayland portal freeze while driven.** Steps: while this Linux computer is being controlled, `kill -STOP` xdg-desktop-portal for 10 s, then `kill -CONT`. Expected: input works again within about 7 s.
- [ ] **34.13 Failed connect from the command line.** Steps: `overdeskd connect <address of a computer that isn't running Overdesk>`. Expected: "Couldn't connect." and a non-zero exit.

## 35. Rounds 26–27 and screen readers (added 2026-12-02)

- [ ] **35.1 VoiceOver attaches.** Steps: start Overdesk with VoiceOver already on (Cmd+F5); quit; start it with VoiceOver off and turn it on afterwards. Expected: both times VoiceOver can read the window, and the log has no "the screen reader could not be attached to the window" line.
- [ ] **35.2 VoiceOver reads Pair a device.** Steps: on the Pair a device screen, move with VO+Right and VO+Left. Expected: it reads "Pair a device", the line under it, each nearby device (name, system, Paired) with its Pair, Connect or Forget buttons, "Enter an address instead", and the settings buttons.
- [ ] **35.3 VoiceOver operates it.** Steps: VO+Space on "Show on desk" and "Move <name>", on Pair, Connect and Forget, and on "Open at login", "Report a bug…" and "Save diagnostics file". Expected: each does what a click does; "Show on desk" is read as chosen for the computer on the desk, and "Move <name>" as a switch that is on while the computer is picked up.
- [ ] **35.4 Both focuses agree.** Steps: press Tab, then move the VoiceOver cursor to another button. Expected: the VoiceOver cursor follows Tab, and the app's focus ring follows the VoiceOver cursor; after resizing or scrolling the window the VoiceOver box still sits on the controls.
- [ ] **35.5 Pairing from the tray.** Steps: start pairing with an unpaired computer and open the tray menu. Expected: the status reads "Pairing, code 123 456" with the same code as both windows; "Codes match" connects; "Cancel pairing" stops it.
- [ ] **35.6 Reconnect by typed address.** Steps: with two paired computers on a network without mDNS (or with Nearby devices empty), type the other's address and Connect, with its pairing window closed. Expected: it connects as a paired device; no pairing code is asked for.
- [ ] **35.7 Saved place.** Steps: pair B, drag B above this computer's monitor 1 on the desk, disconnect, then Connect to B from the paired row and from the tray. Expected: B is still above monitor 1, at the same offset.
- [ ] **35.8 Windows: modifier held at start.** Steps: on Windows, hold Ctrl while connecting, cross to the other computer, release Ctrl there. Expected: Ctrl isn't stuck on Windows afterwards.
- [ ] **35.9 Mac at rest.** Steps: with nobody connected, watch the daemon in Activity Monitor (or `top -pid <pid>`) while typing and moving the mouse. Expected: CPU stays near 0; it does not rise with input.
- [ ] **35.10 Mac: key held while connecting.** Steps: hold Cmd (then Shift, then the left mouse button) while the other computer connects, cross to it and release there. Expected: nothing stays held on the Mac; cross back and the escape chord still works.
- [ ] **35.11 VoiceOver after the list changes.** Steps: with two nearby devices, put the VoiceOver cursor on the second device's Connect, then let a third device appear above it. Expected: the cursor stays on the same device's button and VO+Space connects to that device; buttons are read as "Connect, <name>"; "Open at login" is read as a switch and "Paired devices" as collapsed or expanded.
- [ ] **35.12 Proxy save result (Pro).** Steps: in Use a proxy, enter a proxy and press Save without touching anything else. Expected: "Saving…" changes to the result straight away.

## 36. Round 28 (added 2026-12-02)

- [ ] **36.1 Fields with VoiceOver.** Steps: open "Enter an address instead", Tab into the field, type an address. Expected: VoiceOver says "Address of the other computer, text field" and reads what was typed. In Pro, the proxy fields read their labels; the Password field never reads its letters. The Apple TV PIN field reads "PIN shown on the TV".
- [ ] **36.2 Status lines with VoiceOver.** Steps: type "abc" in the address field; in Pro, save a proxy. Expected: VoiceOver says "Type an IPv4 address like 192.168.1.50" without moving to it, and says the save result ("Saved…" or the error). A new notice banner is also read.
- [ ] **36.3 Gesture picker with VoiceOver.** Steps: move to a gesture button, open its list, move through the choices. Expected: the button reads "<gesture>: <action>, collapsed/expanded"; the current choice reads as selected.
- [ ] **36.4 Pro proxy switch.** Expected: VoiceOver reads "Use a proxy, switch, on/off".

## 37. Round 29 (added 2026-12-02)

- [ ] **37.1 Connect outcome with VoiceOver.** Steps: with VoiceOver on, press "Connect, <name>" for a paired device, once when it will connect and once when it will fail (other computer off or declining). Expected: VoiceOver says "Connecting to <name>…", then either the status ("Cursor is on <name>") or "That didn't work" with the reason, without you moving the VoiceOver cursor. Pulling the network cable while connected is announced as "Lost connection to <name>…".
- [ ] **37.2 Pairing wait with VoiceOver.** Steps: on Check the code press "Codes match" while the other person has not answered. Expected: VoiceOver says "Waiting for … to confirm…".
- [ ] **37.3 Empty fields read as empty.** Steps: open "Enter an address instead" and move VoiceOver onto the empty field; type an address and move off and back. Expected: empty, it reads "Address of the other computer, text field, empty" (the example address is a hint, not a value); after typing it reads what was typed. In Pro, check the empty proxy fields and the Apple TV PIN field the same way; a typed password is still never read.
- [ ] **37.4 Field labels.** Steps: walk the Pro proxy fields with VoiceOver. Expected: each field is named by the label directly above it ("Proxy address", "Username", "Password"), and no field is named by an unrelated paragraph.
- [ ] **37.5 File offer is said (Pro).** Steps: send a file from another computer. Expected: VoiceOver says "Accept <file> … from <name>?" when the strip appears.
- [ ] **37.6 Device buttons are named (Pro).** Steps: with two computers connected, move VoiceOver over the Disconnect buttons; with two Apple TVs listed, over Connect/Pair/Forget. Expected: "Disconnect <name>", "Connect, <TV>" or "Pair, <TV>", "Forget <TV>"; the round "T" glyph before a TV's name is not read.
- [ ] **37.7 Placement is read (Pro).** Steps: with a computer placed on the right of this one, move VoiceOver over its Left/Right/Above/Below buttons. Expected: "Put <name> right" is selected and shows a check mark, the others are not; pressing another moves the screen and the selection follows.
- [ ] **37.8 PIN field takes the focus (Pro).** Steps: pair an Apple TV that shows a PIN. Expected: when "Enter the PIN" appears the keyboard focus is already in the PIN field (type digits without Tab). Needs the one-line call to `ProPanel::opened` in the Pro app's state forwarder; until it is wired, this stays unchecked.

## 38. Round 30 (added 2026-12-02)

- [ ] **38.1 Pairing code with VoiceOver.** Steps: with VoiceOver on and the window focused on the Pair screen, start pairing from the other computer. Expected: VoiceOver says "Check the code", the instruction and the code digit by digit in two groups ("0 1 2, 3 4 5"), without you moving the cursor; a leading zero is spoken. The visible code is still "012 345".
- [ ] **38.2 Failed screen with VoiceOver.** Steps: make the controller fail to start (for example hold its port). Expected: VoiceOver says "Something went wrong" and the reason when the screen appears.
- [ ] **38.3 Connected page with VoiceOver (open app and Pro).** Steps: connect, then cross to the other computer and back. Expected: VoiceOver says "Cursor is on <name>" each time; the green dot before "macOS, connected" is not read as "black circle".
- [ ] **38.4 Two Open Settings buttons.** Steps: on the Mac permissions screen with both missing, move VoiceOver over the buttons. Expected: "Open Settings, <permission one>" and "Open Settings, <permission two>".
- [ ] **38.5 Keyboard scrolling.** Steps: make the window short enough that the page scrolls; with nothing focused (click the backdrop, or press Escape) press Page Down, Page Up, End, Home, Space and Shift+Space; then Tab to a button and press Space. Expected: the page scrolls by about a screen, to the end and to the top; Space scrolls only while no button is focused (on a focused button it presses it); typing a space in the address field types a space and does not scroll.
- [ ] **38.6 Android TV pairing code with TalkBack.** Steps: pair the TV; with TalkBack on, wait for the code. Expected: TalkBack says the question and then the code digit by digit ("0 1 2, 3 4 5"), leading zero included; the title is read as "Overdesk, <name>" without "bullet"; heading navigation finds the title.
- [ ] **38.7 Android TV with a large font.** Steps: set the system font size to the largest, open the pairing screen, and use only the D-pad. Expected: the screen scrolls; "Match" and "Doesn't match" can both be reached and pressed, and the focused button is always in view; at normal font size the content is still centred.

## 39. Virtual desk: 1:1 crossing and logical units (added 2026-12-04)
- [ ] **39.1 Dead zone, like Windows.** Steps: pair a tall screen with a short one side by side, top edges aligned; push across the shared edge at the top, middle and bottom of the tall screen. Expected: the cursor crosses only where the short screen is directly across, at the same height; below it the edge is a wall. Going back lands at the same height it left from.
- [ ] **39.2 L-shaped setup.** Steps: on a computer with two monitors of different heights, put the other computer beside the shorter one; push into the gap beside the taller one. Expected: the gap is a wall; nothing jumps.
- [ ] **39.3 Older version refused.** Steps: try to connect to a computer running a release from before protocol 2. Expected: it is not listed as nearby; dialled by address, both sides say the versions differ and to update.
- [ ] **39.4 Windows mixed DPI.** Steps: put a 100% monitor next to a 150% (or 200%) one; open Save diagnostics file. Expected: the display sizes are the scaled ones (a 3840×2160 monitor at 150% reads 2560×1440), and the layout matches Settings > Display.
- [ ] **39.5 Crossing to a scaled Windows PC.** Steps: pair with the Mac; cross at several heights from the Mac to the PC and back, on the 150% monitor and on the 100% one. Expected: the cursor lands where the two screens line up on the desk; between two differently scaled monitors a few pixels' mismatch along their seam is expected.
- [ ] **39.6 Pointer speed on a scaled Windows PC.** Steps: drive the Mac from the PC, first on the 150% monitor, then on the 100% one; make slow, small moves too. Expected: the same speed as before on a PC at one scale; slow moves never stall.
- [ ] **39.7 Windows layout changes.** Steps: with a session open, add a monitor above and one to the left, unplug one, and change one's scale. Expected: the layout follows within 1 s and crossing still lines up.
- [ ] **39.8 X11 scale.** Steps: in the Linux VM run `xrdb -merge <<< 'Xft.dpi: 144'` and restart Overdesk; check the diagnostics sizes and cross to the Mac; then set 96 again. Expected: at 144 the sizes are two thirds of the pixels and crossing lines up; at 96 nothing changed from before. Also on FreeBSD.
- [ ] **39.9 Wayland fractional scaling.** Steps: on GNOME or KDE at 125% or 150%, pair with the Mac and cross along the edge. Expected: crossing lines up with no extra step; sizes are the scaled ones.

## 40. The desk: drag, keyboard and screen reader (added 2026-12-04)
- [ ] **40.1 Your monitors, numbered.** Steps: on a computer with two or more monitors, open Pair a device or a session. Expected: the desk shows every monitor of this computer to scale, in the arrangement Settings > Display (Windows) or Displays > Arrange (Mac) shows, each with a big number; the numbers match the OS's own (Windows: Identify). They cannot be dragged: press on one and move; nothing follows.
- [ ] **40.2 Drag a computer.** Steps: with a paired computer on the desk, press on it and drag it over the top, bottom, left and right edge of each of this computer's monitors; slide it along an edge; let go. Expected: while dragging a teal outline shows where it will land and the old place is dashed; it always lands against an edge with some of the edges shared, never overlapping and never touching only at a corner; any slide along the edge is allowed. The pointer shows an open hand over it and a closed one while dragging.
- [ ] **40.3 Cancel a drag.** Steps: start a drag, then (a) let go outside the map, (b) press Escape, (c) click another window mid-drag. Expected: the computer stays where it was each time, and nothing is sent.
- [ ] **40.4 Offline computers.** Steps: switch the other computer off; look at the desk; drag it. Expected: it stays at its saved place, dimmed with a dashed outline and "(offline)" after its name; it can still be moved; after it is switched on and connected, it sits where you left it.
- [ ] **40.5 While connected.** Steps: connect two computers; drag the other one to a new edge on either computer. Expected: both desks show the same arrangement within a second, the pointer crosses at the new edge once it is back on the computer you are using, and a computer with an older Overdesk was refused at connection with "Update Overdesk on <name>".
- [ ] **40.6 Keyboard only.** Steps: without the mouse, press Tab to "Move <name>" (the focus ring is on it), press Enter, then the arrow keys, then Shift with an arrow, then Enter; repeat and press Escape instead of the last Enter; pick it up again, press Tab to "Right" and press Enter twice; pick it up again and press Tab five times. Expected: Enter picks it up (the button shows a check mark and the line under the map says how to move it); each arrow takes one step to a place that fits, going round a corner onto the next edge or to the next monitor, and says "Nothing further <way>" at the end; Shift gives a 10 pixel step; Enter drops it where it is shown; Tab reaches Left, Up, Down and Right with the computer still picked up; Enter on Right takes one step and puts the focus back on Move, so the second Enter drops it; Escape (the focus goes back to Move), Tab past Right, Shift+Tab before Move, or clicking away put it back and say "Move cancelled."
- [ ] **40.7 VoiceOver and Narrator.** Steps: with the reader on, move over the desk. Expected: a heading "Your desk"; one line that reads the map ("Desk. Your monitors: 1 is 1512 by 982, 2 is 2560 by 1440. <name>, above your monitor 2."); the button "Move <name>, above your monitor 2" (and "offline" when it is away); activating it says that it is picked up; each arrow press says the new place ("<name>, right of your monitor 2, 80 pixels down"); a drop says "<name> is now ...". A single-monitor computer is "your screen", never "monitor 1".
- [ ] **40.8 Another computer moves it.** Steps: while connected, move the computer on the other one. Expected: this one says "<name> was moved on the other computer. It is now ..." and its desk follows; if you had it picked up, the pick-up ends first.
- [ ] **40.9 Show on desk.** Steps: pair two computers, connect each once; with nobody connected, press "Show on desk" on each paired row. Expected: the desk shows the chosen one, its row says "On the desk", and the idle desk starts on the last one connected. A paired computer that has never connected has no saved monitors, so choosing it shows nothing new.
- [ ] **40.10 Nothing paired.** Steps: start with no paired computer. Expected: only this computer's monitors, and "A paired computer appears here. Drag it to where it sits."
- [ ] **40.11 Reduced motion.** Steps: turn on Reduce motion (Mac) or turn off animation effects (Windows), then move a computer by drag and by keyboard, and connect and cross. Expected: every move is instant; no light runs along the ribbon.
- [ ] **40.12 Pro build.** Steps: run the Pro app and repeat 40.2 and 40.6. Expected: for now the Pro controller ignores the move (the computer goes back); its own Desk map still works. Record anything else.

## 41. Screen readers on Windows and Linux (added 2026-12-04)
- [ ] **41.1 NVDA reads the window (Windows).** Steps: start NVDA, then Overdesk; quit Overdesk, start it first and NVDA afterwards. Expected: both times NVDA reads the window title and, with NVDA+Down Arrow or Tab, each control by name and role ("Pair a device", the nearby devices with their buttons, "Open at login, switch, on/off"); the log has no "the screen reader could not be attached" line.
- [ ] **41.2 Narrator reads and operates it (Windows).** Steps: Win+Ctrl+Enter, then move with Caps Lock+Right and Left, press Caps Lock+Space on "Connect, <name>", on "Show on desk" and on "Move <name>". Expected: each is read with its name and state and does what a click does; the Narrator cursor and the app's focus ring follow each other.
- [ ] **41.3 Orca reads the window (Linux, X11 and Wayland).** Steps: turn on Orca (Super+Alt+S), start Overdesk; also start Overdesk first and turn Orca on afterwards; then turn Orca off and on again. Expected: Orca reads the window and each control by name and role; after turning it off and on again it reads the current screen again, not an empty window.
- [ ] **41.4 Announcements on all three.** Steps: connect to a computer and pull the network; type "abc" in the address field; press "Move <name>" with the keyboard and use the arrow keys. Expected: "Connecting…", "Lost connection to <name>…", the address hint and each new place are spoken without moving the reader's cursor; a repeated identical line is spoken again.
- [ ] **41.5 Headings.** Steps: with the reader's heading navigation (NVDA+H or H, Orca H, VoiceOver rotor), walk the main page. Expected: "Your desk" and the status line are reached as headings of level 2.
- [ ] **41.6 Closing and reopening.** Steps: close the window to the tray, open it again from the tray, with the reader on. Expected: the reader reads the new window; no second attach error in the log.
- [ ] **41.7 Tray with a screen reader.** Steps: with the reader on and the tray icon missing at start (for example, panel started late), start Overdesk, then show the panel. Expected: the tray icon appears once the panel is there; its menu is read as in 34.8.

## 42. Capture wake on the Mac, clipboard watcher on X11 (added 2026-12-04)
- [ ] **42.1 Capture starts at once (macOS).** Steps: connect two computers; push the cursor off the Mac's edge to the other computer, bring it back, and repeat quickly about 20 times (also while pressing keys). Expected: each time the Mac's cursor hides and shows at once, never up to 5 s late, and the Mac's keys and clicks never reach its own apps while the other computer has control. The tap cannot be exercised in CI, so this is the only check of the signalled wake source.
- [ ] **42.2 Quitting during a swallow (macOS).** Steps: while the other computer has control, quit Overdesk on the Mac from the tray. Expected: it exits within a second; the cursor is back and visible.
- [ ] **42.3 Clipboard sharing survives a lost X connection (Linux, X11).** Steps: copy text on this computer and see it arrive on the other; kill the X connection of the clipboard watcher only if you can (for example restart Xwayland on a Wayland session running an X11 build); then copy again. Expected: within about 30 s the copy still arrives (the app polls from then on); the log has one "lost its connection" line.

## 43. Typing text (added 2026-12-04)
- [ ] **43.1 Text with accents and symbols.** Steps: on macOS, Windows, X11 and Wayland in turn, open a text editor, click into it, and make this computer type the text "héllo €✓". Expected: the editor shows héllo €✓ (on Wayland, see 43.7 for characters the layout lacks). On X11, a character the layout lacks (for example € on a US layout) still appears, and the keyboard layout is unchanged once the pointer has left this computer or the connection has ended (run `xmodmap -pke` before and after and compare).
- [ ] **43.2 Refused text.** Steps: try text that holds a newline, a tab, an Escape or a carriage return. Expected: the refused text types nothing at all.
- [ ] **43.3 Other layouts and Caps Lock (X11).** Steps: switch to a second layout (for example German), then turn Caps Lock on, and type "héllo €✓" each time. Then add a third layout (for example `setxkbmap us,de,ru`), switch to Russian and type "héllo привет €✓" twice in a row. Expected: the same characters appear in the same case as sent, the long text comes without a visible pause, the mouse keeps moving smoothly meanwhile, and the keyboard layout is unchanged once the pointer has left this computer or the connection has ended (`xmodmap -pke` before and after).
- [ ] **43.4 Emoji and long text.** Steps: type "😀" and then 80 letters. Expected: the emoji appears whole (not as two boxes) on macOS and Windows; only the first 64 letters appear; nothing stays pressed afterwards.
- [ ] **43.5 Nothing in the log.** Steps: type a made-up password and read the log. Expected: the text is not in it.
- [ ] **43.6 Borrowed characters in a busy app (X11).** Steps: open LibreOffice Writer or an Electron app such as VS Code, keep it busy (for example paste a long document), and type "😀 ✓" three times in quick succession. Expected: every emoji and tick appears; none is missing or turned into another character.
- [ ] **43.7 Characters the layout lacks (Wayland, GNOME and KDE).** Steps: with a US layout, type "café 😀 привет". Expected: "café" appears. Record whether the emoji and the Russian word appear, with `echo $XDG_CURRENT_DESKTOP` and the compositor version: the compositor may drop characters its layout lacks, and Overdesk cannot tell.

