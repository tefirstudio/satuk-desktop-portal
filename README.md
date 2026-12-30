# Satuk Desktop Portals

[![Checks](https://github.com/tefirstudio/satuk-desktop-portal/actions/workflows/check.yml/badge.svg)](https://github.com/tefirstudio/satuk-desktop-portal/actions/workflows/check.yml)

Desktop portal integration, permission flows and screen sharing for Satuk Desktop.

**Stage** · The `satuk-portal` binary serves `org.freedesktop.impl.portal.Screenshot` on X11 sessions with explicit consent, and it was verified end to end on a private D-Bus session against Xvfb: `--consent allow` delivers one `0600` PNG whose size equals the screen, `--consent deny` answers with response code 1 and no file, `--consent ask` opens a localized consent dialog whose Allow decision delivers the same file and whose Deny decision, Escape key or timeout answers with response code 1 and no file, a lock event during prompting denies the request and closes the dialog, a vanishing requester cancels it without a file or a leftover window, and a capture in progress can be stopped from the indicator, which refuses the request and removes the capture. On SIGTERM the portal stops accepting new requests, cancels prompting and revokes capturing ones through the lifecycle machine, removes every delivered-but-unconsumed file it tracks, emits the redacted policy lines and exits 0. Not working yet: Wayland capture, screen sharing, sandboxed client handling, and the inventory of the distribution's installed backends.

Run `bash scripts/check.sh` at the repository root. It enforces formatting, lint with warnings as errors on all targets, the full test suite (118 tests, including D-Bus, Xvfb, dialog, indicator, stop-control and shutdown integration tests) and a locked release build.

## Consent model

A screenshot request is owned by the requester's D-Bus unique name and moves through a pure state machine: requested, prompting, granted, capturing, delivered, denied, cancelled, revoked. Requester disconnects cancel the request. Engaging the session lock denies every prompting request and revokes every granted or capturing one, so the flow fails closed; unlocking restores nothing. An explicit deny is final. The owner of a delivered screenshot gets exactly one file. A second request from the same owner while one is pending is denied. `satuk-portal --consent allow|deny|ask` picks the policy, and the default is `ask`: `ask` prompts with the consent dialog and grants or denies by its outcome. A dialog that cannot be shown refuses with the localized explanation and a blocked outcome instead of silently granting.

The policy module writes JSON lines with redacted metadata only: a monotonic timestamp, the request id, the kind, the duration in milliseconds and the outcome. It never stores the owner name, window titles, application identifiers, pixels or paths.

## Capability matrix

Per session type and operation, each cell carries a localized explanation from `locales/en.toml` and `locales/tr.toml`:

| Session | Screenshot | Screencast |
| --- | --- | --- |
| X11 | supported | unsupported (PipeWire is not available) |
| Wayland | blocked until the compositor provides a capture protocol | blocked (PipeWire is not available) |

`failed` is modeled as a runtime outcome for captures that error after a supported cell was selected.

## Screenshot backend on X11

`satuk-portal` owns `org.freedesktop.impl.portal.desktop.satuk` on the session bus, serves the Screenshot backend interface at `/org/freedesktop/impl/portal/desktop/satuk` and creates `org.freedesktop.impl.portal.Request` objects that emit `Response(response, results)` with `uri` in the results. Capture reads the root window with `GetImage` in ZPixmap format through the pure-Rust x11rb connection, honors the reported image byte order, bits per pixel and scanline padding for depth 24 and 32, converts rows to RGB, encodes PNG, writes the file under `$XDG_RUNTIME_DIR/satuk-portal/` with a fresh random name in mode `0600`, and removes delivered files on exit and on `SIGTERM`. Refusals that carry an explanation put a localized `reason` string into the results; this key is a documented extension. The lock source reads `LockedHint` from the login1 session object when logind is reachable and falls back to an in-process flag; a test-only D-Bus control interface (`com.satuk.portal.TestControl`) drives the flag when started with `--test-control`.

## Consent dialog and ongoing indicator

In `ask` mode the portal draws the consent dialog on its own X11 connection using only core protocol requests: an embedded 5x7 bitmap font, solid fills and `PutImage`, with no toolkit dependency. The dialog shows the localized title, the redacted request label (`r` and the request id, never a raw D-Bus name) and the two localized buttons. Tab and the arrow keys move the focus, Return or Space activates the focused button, and Escape denies; focus starts on Deny, so an immediate Return fails closed. The window manager delete message counts as deny. A countdown rendered on the surface denies the request when it expires; `--dialog-timeout-secs` bounds the dialog with a default of 30 seconds (values 1 to 3600 are accepted), and the timeout denies with its own localized reason. A dialog that cannot be shown blocks the request with a localized reason. All outcomes still go through the lifecycle state machine, the dialog never captures anything itself, and the existing lock ordering denies prompting before a dialog can appear on a locked session; a lock engaged while prompting aborts the dialog.

While the screen is being captured, a 260x120 always-on-top indicator window shows the localized `Screen being captured` text above a localized stop button (`Stop` / `Durdur`) drawn in the same style as the consent dialog buttons. It appears when capture starts, disappears when the capture is delivered, fails, stopped or revoked, repaints only on state changes and is removed on every exit path; when the process exits, including on `SIGTERM`, the X server destroys its windows.

## Stop control, SIGTERM and the startup sweep

Activating the stop control drives the same lifecycle machine as a session lock: the capturing request is revoked, the requester receives response code 1 with a localized stopped reason instead of a URI, the policy log records `revoked`, any capture file belonging to that request is removed and the indicator disappears. The control is activated by a click on its button or by Return or Space while the window has input focus (an override-redirect window is not focused by every window manager, so the keyboard path works whenever the window can take focus, and the tests drive it with synthetic key events). The stop control is active only while the lifecycle is in `capturing`, never while prompting, granted or delivered, and the indicator is already gone by the time a capture reaches `delivered`. Stopping revokes every capturing request, not only one, because the indicator is shared.

On `SIGTERM` the portal watches the signal through signal-hook and shuts down cleanly: it refuses new screenshot calls until the process exits, cancels prompting and revokes granted or capturing requests through the state machine, emits the redacted policy lines for every terminated request, deletes every file in its delivered-file registry (path, request id and creation time) and exits with code 0. A `SIGKILL` cannot be handled by any process, so files delivered just before a kill can survive it. The portal compensates honestly: startup runs a bounded sweep that removes orphaned `capture-*.png` files older than one hour from its runtime directory, a directory only the portal's user can write, and traces each removal as a redacted `sweep` policy record. Files younger than one hour are kept, so a fresh orphan survives until a later startup ages it out.

## Routing data and staging

`data/xdg-desktop-portal/portals/satuk.portal` declares `Name=Satuk`, `Interfaces=org.freedesktop.impl.portal.Screenshot;` and `UseIn=Satuk;` in the documented portal file format. `scripts/stage.sh DESTDIR [backends...]` copies the portal file into `DESTDIR/usr/share/xdg-desktop-portal/portals/` and generates `DESTDIR/usr/share/xdg-desktop-portal/satuk-portals.conf` with a `[preferred]` group whose `default` list is exactly the backends passed on the command line, plus an explicit `org.freedesktop.impl.portal.Screenshot=satuk;` route. The default list is a parameter because the inventory of the distribution's installed backends must be decided on the distribution image, not here. Staging only ever writes below `DESTDIR` and never installs into the live system. No file outside this repository changes Plasma's or any other desktop's portal configuration.

## What is not implemented

Screen sharing and PipeWire screencast on X11, Wayland capture, the inventory of the distribution's installed backends, sandboxed client handling and trustworthy app identifiers, and cleanup at the moment of a `SIGKILL` or any other unhandleable fatal signal: delivered files are removed on the normal exit path (which the tests exercise by disconnecting the bus) and on `SIGTERM` (see the stop and shutdown section), and the startup sweep eventually clears whatever a hard kill leaves behind. `Close()` on a request object cancels it like a requester disconnect.

## Dependency versions

Verified against docs.rs for the exact pins recorded in `Cargo.lock`: zbus 6.11.0 (async API only, the blocking module was removed in major version 6), x11rb 0.14.0 with default features disabled (pure-Rust connection, core protocol only), png 0.18.1, toml_edit 0.25.22, serde 1.0.230, serde_json 1.0.157, futures-lite 2.7.0 and signal-hook 0.3.18 for the safe SIGTERM watch (it wraps the platform signal registration behind its own API). The crate forbids unsafe code in `Cargo.toml` lints and at the crate roots.

## Start here

Read the [implementation scope and acceptance cases](ACCEPTANCE.md) and [desktop architecture](https://github.com/tefirstudio/satuk-desktop).

Changes belong in this repository. The [integrated source tree](https://github.com/tefirstudio/satuk-desktop/tree/main/components/portal) tracks the verified main revision.

## Community

[Contributing](CONTRIBUTING.md) · [Conduct](CODE_OF_CONDUCT.md) · [Security](SECURITY.md) · [Issues](https://github.com/tefirstudio/satuk-desktop-portal/issues)

License pending. No open source license has been granted.
