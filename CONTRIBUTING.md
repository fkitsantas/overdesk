# Contributing to Overdesk

Thanks for helping. Bug reports, ideas and pull requests are all welcome.

## Reporting

- **Bugs and ideas:** [open an issue](https://github.com/fkitsantas/overdesk/issues/new/choose) with the form, or use **Report a bug…** in Overdesk's menu.
- **Security problems:** privately, as [SECURITY.md](SECURITY.md) explains.
- **Help, licences and Overdesk Pro:** [overdesk.org/support](https://overdesk.org/support).

## Pull requests

1. For anything bigger than a small fix, open an issue first so we can agree on the approach.
2. Branch from `main` and open the pull request into `main`.
3. Run the checks before you push:
   ```sh
   ./scripts/check.sh         # fmt, clippy -D warnings, tests, docs, licences (Windows: scripts\check.ps1)
   ./scripts/check-cross.sh   # platform code: clippy for Windows, Linux and FreeBSD from a Mac
   ```
4. Fill in the pull request template, including where you tested it. Input differs per OS, so say which systems you ran it on, and for Linux and the BSDs whether it was X11 or Wayland.
5. Before your first pull request is merged, sign the [Contributor License Agreement](CLA.md) by commenting on it: `I have read the CLA Document and I hereby sign the CLA`.

## How the code is written

- **Small and clear over clever.** Prefer deleting code to adding it; no new dependency without a reason the standard library and the existing ones can't meet.
- **Everything documented.** Every item has a doc comment; the `missing_docs` lints are on.
- **`unsafe` only in the platform FFI modules**, each block with a `SAFETY:` comment saying why it is sound.
- **Tests with behaviour.** New behaviour comes with a test, or the pull request says why it can't have one. Things only real hardware shows go in [docs/HAND-TESTS.md](docs/HAND-TESTS.md).
- **Privacy.** Nothing logs or sends keystrokes, clipboard contents, pairing codes, keys or email addresses.
- **Clean room.** Don't copy code from Deskflow, Synergy, Barrier or Input Leap.

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the crates fit together.

## Licence

Overdesk is [AGPL-3.0-only](LICENSE). By contributing you agree to the [CLA](CLA.md), which lets the project also offer a [commercial licence](COMMERCIAL.md).
