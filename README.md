<div align="center">

<a href="https://overdesk.org">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/lockup-dark.png">
    <img src="assets/brand/lockup-light.png" alt="Overdesk" width="380">
  </picture>
</a>

<h3>One desk. Multiple computers. A single, continuous workspace.</h3>

Share one keyboard and mouse across your Mac, Windows PC, Linux and BSD machines.<br>
Slide the cursor off one screen and keep working on the next, with input that feels native on every one.

<br>

[![Website](https://img.shields.io/badge/overdesk.org-6A5CFF?style=for-the-badge&logo=googlechrome&logoColor=white)](https://overdesk.org)
[![Written in Rust](https://img.shields.io/badge/100%25%20Rust-7A3FF2?style=for-the-badge&logo=rust&logoColor=white)](rust-toolchain.toml)
[![License: AGPL-3.0](https://img.shields.io/badge/AGPL--3.0-0B0B10?style=for-the-badge&logo=gnu&logoColor=white)](LICENSE)

![macOS](https://img.shields.io/badge/macOS-0B0B10?style=flat-square&logo=apple&logoColor=white)
![Windows](https://img.shields.io/badge/Windows-0B0B10?style=flat-square&logo=windows&logoColor=white)
![Linux](https://img.shields.io/badge/Linux-0B0B10?style=flat-square&logo=linux&logoColor=white)
![FreeBSD](https://img.shields.io/badge/FreeBSD-0B0B10?style=flat-square&logo=freebsd&logoColor=white)
![OpenBSD](https://img.shields.io/badge/OpenBSD-0B0B10?style=flat-square&logo=openbsd&logoColor=white)
![Android TV](https://img.shields.io/badge/Android%20TV-0B0B10?style=flat-square&logo=androidtv&logoColor=white)
![Apple TV](https://img.shields.io/badge/Apple%20TV-0B0B10?style=flat-square&logo=appletv&logoColor=white)
[![Commercial license](https://img.shields.io/badge/commercial%20license-available-6A5CFF?style=flat-square)](COMMERCIAL.md)

[**Website**](https://overdesk.org) ·
[**Download**](https://overdesk.org/download) ·
[**Wiki**](https://github.com/fkitsantas/overdesk/wiki) ·
[**Roadmap**](https://github.com/users/fkitsantas/projects/2) ·
[**Report a bug**](https://overdesk.org/support) ·
[**Architecture**](docs/ARCHITECTURE.md)

<br>

<picture>
  <source media="(prefers-color-scheme: light)" srcset="docs/images/app-idle-light.png">
  <img src="docs/images/app-idle-dark.png" alt="The Overdesk app listing nearby devices to pair with" width="620">
</picture>

</div>

> [!NOTE]
> **Pre-alpha.** Mac to Mac is hand-tested on real hardware: discovery, pairing, crossing
> screens and the native Apple feel. Windows, Linux, FreeBSD, OpenBSD, Pro, Android TV and
> Apple TV are built and tested in software, and the whole codebase has been through a full
> code, performance, security and architecture review. Real-hardware tests follow the
> [hand-test checklist](docs/HAND-TESTS.md), and what's done, in testing and next is on the
> [roadmap](https://github.com/users/fkitsantas/projects/2). There are no public downloads yet:
> star or watch the repository to follow along.

## ✨ Why Overdesk

Your desk is one workspace, not a server with clients bolted on. Overdesk turns every computer
on it into one continuous desk, and it's written from the ground up in Rust.

<table>
<tr>
<td width="50%" valign="top">

#### ✋ Input follows your hand
No server, no client. Touch the Mac's trackpad and it drives the PC; grab the PC's mouse and
it drives the Mac. Every computer is an equal peer.

</td>
<td width="50%" valign="top">

#### 🍎 Apple input, native everywhere
Pixel-precise Magic Mouse and trackpad scrolling with momentum intact. <kbd>⌘</kbd> <kbd>C</kbd>
copies on Windows and Linux. With Pro, pinch and rotate travel too.

</td>
</tr>
<tr>
<td valign="top">

#### ⚡ A cursor that never stalls
Pointer motion rides QUIC datagrams where the newest wins, so a lost packet is simply
replaced. Keys travel on a separate reliable lane and never arrive out of order.

</td>
<td valign="top">

#### 🔐 Private by default
Every connection is mutual TLS 1.3 with per-device keys kept in the Keychain, DPAPI or the
Linux and BSD Secret Service. Pairing is a 6-digit code shown on both screens. Copies
marked as private by password managers are never shared. No accounts, no cloud.

</td>
</tr>
<tr>
<td valign="top">

#### 🧭 Finds your computers by itself
Nearby devices appear by name, each with its operating system's logo (Apple, Windows, Linux, Android; drawn in the text colour, with the name on hover). Pair once; after a restart, sleep or a dropped Wi-Fi
they find each other and reconnect on their own. Uneven screens line up, even laptops
beside taller monitors, and you arrange them on your desk: drag the other computer's screens to any edge of yours, or move them with the keyboard. Coming from another tool? Under the desk, **Import a Synergy, Deskflow,
Barrier or Input Leap setup** reads its config file (type the path) and puts the other computer on the side
that file gives; the computer names must match. A paired
device that is switched off still appears under **Paired devices**, where you can forget it;
the other computer is told, so it forgets you too. Need bigger text? Ctrl (Cmd on a Mac) with
plus, minus or 0 zooms the window.

</td>
<td valign="top">

#### 🔄 Updates itself, no admin rights
The official downloads from [overdesk.org](https://overdesk.org) update themselves, per user, built for managed work laptops.
Builds from source update by rebuilding.

</td>
</tr>
</table>

<div align="center">
  <img src="docs/images/app-driving-dark.png" alt="Overdesk while the cursor is on another computer" width="520">
</div>

## 🩺 Reporting a bug

Choose **Report a bug…** in the menu-bar or tray menu: Overdesk saves `overdesk-diagnostics-YYYYMMDD-HHMMSS.txt` to your Downloads folder and opens the support page already filled in; attach the file. On the other computer, choose **Save diagnostics file**. The file holds versions, your OS, displays, paired and nearby devices (short id and OS), the connection state and the newest log lines, at most 512 KiB. It never holds keystrokes, pointer positions, clipboard contents, PINs, keys or email addresses.

Overdesk always writes a log, rotated at 1 MiB (one old file is kept):

| OS | Log file |
|---|---|
| macOS | `~/Library/Application Support/Overdesk/logs/overdesk.log` |
| Windows | `%LOCALAPPDATA%\Overdesk Data\logs\overdesk.log` |
| Linux, FreeBSD, OpenBSD | `~/.overdesk/logs/overdesk.log` |

`OVERDESK_HOME` moves the folder that holds `logs`.

## 🏗️ Architecture

Three devices on one Desk is a Pro feature; the open core connects two at a time.

```mermaid
flowchart LR
    subgraph Desk["Pro: three equal peers"]
        A["🍎 MacBook"] -- "motion lane · QUIC datagrams" --> B["🪟 Windows PC"]
        A <-. "control lane · reliable stream" .-> B
        B -- "motion lane" --> C["🐧 Linux"]
        B <-. "control lane" .-> C
    end
```

| Crate | Role |
|---|---|
| [`overdesk-proto`](crates/overdesk-proto) | Wire types for both lanes, length-prefixed control frames (1 MiB cap), wrap-safe motion sequencing |
| [`overdesk-core`](crates/overdesk-core) | Pure logic: layout, cursor focus across screen edges, held-key release, ⌘↔Ctrl remap |
| [`overdesk-net`](crates/overdesk-net) | QUIC transport over IPv4: mutual TLS 1.3 with device certificates and a hybrid post-quantum key exchange, commit-reveal pairing, mDNS discovery |
| [`overdeskd`](crates/overdeskd) | The daemon and controller: capture, network and injection wired to the Desk engine |
| [`overdesk-platform`](crates/overdesk-platform) | OS adapters: Quartz on macOS, hooks and `SendInput` on Windows, X11 and Wayland portals on Linux and FreeBSD (X11 only on OpenBSD) |
| [`overdesk-app`](crates/overdesk-app) | The desktop app (iced): nearby devices, pairing, the Desk map, tray icon. Its `Extension`, `ProUi` slots and `kit` widgets let another build add screens |

The full design is in **[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)**.

## 🛠️ Build from source

You need [Rust](https://rustup.rs); `rust-toolchain.toml` picks the toolchain. The check script also needs
[cargo-deny](https://github.com/EmbarkStudios/cargo-deny) (`cargo install cargo-deny`).

```bash
git clone https://github.com/fkitsantas/overdesk.git
cd overdesk
./scripts/check.sh                    # fmt, clippy, tests, docs, licences   (Windows: scripts\check.ps1)
./scripts/check-cross.sh              # clippy for Windows, Linux and FreeBSD from a Mac (brew install zig)
cargo run --release -p overdesk-app   # the desktop app
```

Run `scripts/check.sh` (`scripts/check.ps1` on Windows) before opening a pull request: the maintainers run the same checks before merging. First-time contributors sign the [CLA](CLA.md) with one comment.

Run the app on two computers on the same network. Each lists the other under **Nearby devices**:
pick it, check that both screens show the same 6-digit code, and you're sharing. Push the
cursor off the shared edge to cross; press <kbd>⌃</kbd> <kbd>⌥</kbd> <kbd>⌘</kbd> <kbd>⎋</kbd>
(Ctrl+Alt+Win+Esc on a PC) to take control back at any time.

<details>
<summary><b>Developer tools: input probe, headless daemon, latency benchmark</b></summary>

<br>

On a Mac, grant your terminal **Input Monitoring** and **Accessibility** first
(System Settings › Privacy & Security):

```bash
cargo run -p overdesk-platform --example mac_probe -- listen   # prints your input for 10 s
cargo run -p overdesk-platform --example mac_probe -- inject   # draws a small square with the cursor
```

Drive a headless "PC" from a Mac, in two terminals:

```bash
cargo build -p overdeskd
yes y | OVERDESK_HOME=/tmp/od-pc  ./target/debug/overdeskd listen 127.0.0.1:24801 --headless --pair
OVERDESK_HOME=/tmp/od-mac ./target/debug/overdeskd connect 127.0.0.1:24801 --pair --exit-after 60
```

Motion-lane latency over loopback QUIC:

```bash
cargo run --release -p overdesk-net --example latency
# 2000 samples: p50 256 µs  p99 804 µs  lost 0   (Mac, release build)
```

</details>

## 💎 Free and Pro

| | **Overdesk Free** | **Overdesk Pro** · £20, once |
|---|:---:|:---:|
| Computers on one desk | 2 connected at once | Unlimited |
| Native Magic Mouse, trackpad and keyboard feel | ✅ | ✅ |
| Encrypted peer-to-peer, text clipboard | ✅ | ✅ |
| Image and file clipboard | — | ✅ |
| IPv6 networks, as well as IPv4 | — | ✅ |
| Trackpad gestures (pinch, rotate) | — | ✅ |
| Magic Mouse and trackpad gestures on a PC (two-finger double-tap, two-finger swipe), each mapped to an action you pick: Task View, switch desktop, Back and more | — | ✅ |
| Android TV | — | ✅ |
| Apple TV as a remote (keyboard, mouse and trackpad become its remote) | Listed, locked | ✅ |
| Android, iPhone and iPad apps | — | Coming soon |
| Individual help with setup and problems, by email ([support@overdesk.org](mailto:support@overdesk.org)) | — | ✅ |

One payment, licensed to your email, for every computer you own. No subscription, and the
Free edition stays a complete product.

## 🤝 Contributing

Bug reports are welcome at **[overdesk.org/support](https://overdesk.org/support)** or as
[GitHub issues](https://github.com/fkitsantas/overdesk/issues). Pull requests are welcome
too: see **[CONTRIBUTING.md](CONTRIBUTING.md)** for the checks and conventions. Before your
first one is merged, sign the [Contributor License Agreement](CLA.md) with one comment on it.
Security problems go privately, as **[SECURITY.md](SECURITY.md)** explains.

Overdesk is a clean-room project. Please don't copy code from Deskflow, Synergy, Barrier or
Input Leap.

## 📄 Licence

Overdesk is **open core**. Everything in this repository is **[AGPL-3.0-only](LICENSE)**.
Pro features live in a separate, closed module. Companies that want to embed Overdesk in a
closed-source product can get a **[commercial licence](COMMERCIAL.md)**.

<div align="center">
<br>
<a href="https://overdesk.org"><img src="assets/brand/icons/app-icon-128.png" alt="" width="56"></a>
<br>
<sub>Made in Rust for people who own more than one computer and only want one keyboard.</sub>
</div>
