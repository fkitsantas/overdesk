# Security policy

Overdesk carries keyboard, mouse and clipboard input between computers, so security reports matter to us.

## Reporting a vulnerability

Please report it privately, never in a public issue or pull request:

- **[Open a private security advisory](https://github.com/fkitsantas/overdesk/security/advisories/new)** on GitHub, or
- email **support@overdesk.org** with "Security" in the subject.

Include what an attacker can do, the steps or a proof of concept, and the Overdesk version and operating systems involved. We will confirm we received it, keep you updated while we fix it, and credit you in the release notes unless you would rather stay anonymous. Please give us a reasonable time to ship a fix before you disclose it.

## Supported versions

Only the latest release gets security fixes. Overdesk updates itself (macOS, Windows, Linux AppImage); FreeBSD and OpenBSD update through `pkg` and ports.

## In scope

The open-source app in this repository: pairing and trust, the encrypted link between computers, input capture and injection, the clipboard, discovery on the local network, the updater and the packages. Overdesk Pro and overdesk.org can be reported the same way.
