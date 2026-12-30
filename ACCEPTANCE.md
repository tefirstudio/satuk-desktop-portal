## Purpose

Deliver the desktop integration layer for sandboxed and native applications, with a minimal desktop-specific portal configuration and only the backend code actually needed.

## Implementation

1. Inventory interfaces already supported by installed XDG desktop portal backends. Reuse maintained compatible backends for file selection, opening URIs, printing, settings and notifications. Route by desktop identity without changing KDE or other desktops globally.
2. Implement the necessary compositor integration for screenshots and PipeWire screen sharing. Present a localized source picker with clear window and output names, explicit consent, a visible ongoing indicator and a stop control.
3. Scope each stream and request to its owner and lifetime. Handle cancellation, denied permission, client disconnect, output removal, session lock and shutdown. Never silently broaden a selection from a window to the whole desktop. Shut down inaccessible streams safely.
4. Support native X11 with an honest capability matrix. Mark unsupported operations unavailable with a useful explanation. Keep policy and lifecycle separate from toolkit-specific dialogs.
5. Track portal activation, request latency and errors using redacted metadata only. Do not retain captured pixels, clipboard data, file contents or identifiers as diagnostic telemetry.

## Status after the first portal increment

- Implemented and verified: the request lifecycle state machine (requested, prompting, granted, capturing, delivered, denied, cancelled, revoked) with lock denial and revocation, requester disconnect cancellation, one file per delivered request, final explicit deny and pending duplicate refusal; the capability matrix as data with localized explanations in English and Turkish and `failed` as a runtime outcome; redacted JSON-line policy logging; the real X11 screenshot backend over D-Bus with explicit consent (`--consent allow|deny|ask`, default `ask`, which blocks because the consent dialog does not exist yet); the routing data and `scripts/stage.sh DESTDIR [backends...]`, which writes only below `DESTDIR` and changes no other desktop's portal configuration.
- Verified by tests that start a private D-Bus session and Xvfb: allow delivers one `0600` PNG sized to the screen and cleans it up when the backend exits, deny answers code 1 with no file, ask answers the blocked outcome with a localized reason and no file, a lock during prompting denies, a vanishing requester cancels, a duplicate request from the same owner is denied, and two owners receive separate files.
- Not implemented yet: item 1's inventory (decided on the distribution image), the source picker, consent dialog, indicators and stop control from item 2, output removal handling, sandboxed clients and app identifiers, and screencast on any session. Item 3 is partially covered: cancellation, denial, disconnect, session lock and normal-exit shutdown are tested; output removal and SIGTERM cleanup are not.

## Acceptance

- Exercise a native and a sandboxed client for file open, save, cancellation, one-window sharing, one-output sharing and stop. Test both accepted and denied requests.
- Confirm private content is not captured while locked, indicators disappear when streams end, the previous backend is restored on Plasma login and no process keeps the display open at shutdown.
- Record distinct supported, unsupported, blocked and failed outcomes for both sessions.
