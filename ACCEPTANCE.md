## Purpose

Deliver the desktop integration layer for sandboxed and native applications, with a minimal desktop-specific portal configuration and only the backend code actually needed.

## Implementation

1. Inventory interfaces already supported by installed XDG desktop portal backends. Reuse maintained compatible backends for file selection, opening URIs, printing, settings and notifications. Route by desktop identity without changing KDE or other desktops globally.
2. Implement the necessary compositor integration for screenshots and PipeWire screen sharing. Present a localized source picker with clear window and output names, explicit consent, a visible ongoing indicator and a stop control.
3. Scope each stream and request to its owner and lifetime. Handle cancellation, denied permission, client disconnect, output removal, session lock and shutdown. Never silently broaden a selection from a window to the whole desktop. Shut down inaccessible streams safely.
4. Support native X11 with an honest capability matrix. Mark unsupported operations unavailable with a useful explanation. Keep policy and lifecycle separate from toolkit-specific dialogs.
5. Track portal activation, request latency and errors using redacted metadata only. Do not retain captured pixels, clipboard data, file contents or identifiers as diagnostic telemetry.

## Acceptance

- Exercise a native and a sandboxed client for file open, save, cancellation, one-window sharing, one-output sharing and stop. Test both accepted and denied requests.
- Confirm private content is not captured while locked, indicators disappear when streams end, the previous backend is restored on Plasma login and no process keeps the display open at shutdown.
- Record distinct supported, unsupported, blocked and failed outcomes for both sessions.
