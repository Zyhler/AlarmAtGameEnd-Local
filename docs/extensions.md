# Installable extensions

The alarm executable hosts optional WebAssembly packages in its Extensions page. The LDS implementation lives in `extensions/lds`, outside the default binary. One app window and one local League WebSocket serve alarms and installed extensions.

## Build and install LDS

Run from the Rust project, with Rust's WebAssembly target installed:

```powershell
rtk proxy rustup target add wasm32-unknown-unknown
rtk proxy powershell -NoProfile -File tools/package-lds-extension.ps1
```

The output is `target/packages/lds.alarm-extension`. Open **Extensions → Install extension from file**, select it, review the listed capabilities, and click **Enable**. In LDS's Live Draft page, open the live feed and generate a pairing code for the selected team. Enter the LDS website URL and code in the extension while signed into League.

An extension package can be installed from the same button to update it. Metadata, interface compatibility, and guest execution are validated before replacing the installed package. Existing extension state is retained. Disable stops future extension requests and removes its additional League subscriptions. Remove deletes local extension data and attempts to revoke its remote pairing. A disconnected server cannot acknowledge revocation; the LDS website also offers **Sharing settings → Stop sharing**.

The package builder accepts `-OutputPath` to place the result in LDS's `public/extensions/lds.alarm-extension`. LDS's default download link uses that path; `VITE_LDS_EXTENSION_URL` can point at a separately published release. Packaging for deployment is controlled by the repository owner. No GitHub Actions, nginx, Docker, or server configuration is changed by this feature.

LDS Companion 0.2.0 also listens to the running match session. Opposing champions
hidden during blind champion select appear once the League client reveals them
when the game starts. Update the alarm executable first, then install the new
extension package: earlier hosts do not grant the match-session permission.
There is no roster polling. The host refreshes once on connection and on relevant
game-start/reconnect phase changes, then receives session updates over the existing
WebSocket. If a roster is unavailable, the last draft snapshot is retained.
Launch credentials are removed before the event reaches an extension; only
normalized champion selections and optional allied account fields are published.

LDS Companion 0.3.0 includes allied PUUIDs and visible full Riot IDs so LDS can
match live selections to its player cards. Hidden or incomplete names are omitted.
Names learned during champion select remain attached to the same allied account
when the match roster omits them. Enemy identities and unrelated profile data are
excluded. Update the companion server and website, then install the new extension
file over the existing installation; pairing is retained. The updated alarm host
also passes through visible Riot IDs when connecting during a running match.

## Interface version 1

`crates/extension-sdk` defines the JSON messages. A package is a JSON object containing `manifest` and a base64-encoded `wasmBase64`. The manifest identifies the extension, version, interface version, read-only League endpoints, and the input field containing the user-configured server URL.

Modules export `memory`, `allocate(i32) -> i32`, and `process(i32, i32) -> i64`. `process` returns an output pointer in the high 32 bits and byte length in the low 32 bits. The host creates a fresh instance per invocation; returned JSON state carries continuity between calls. The SDK's `Input` supplies the clock, previous state, and an event. `Output` provides next state, declarative controls, subscriptions, and at most one HTTP request. No native Rust ABI crosses the seam.

The host provides labels, text/password fields and buttons. Source-specific pairing, normalization, retries and account checks belong in the downloaded module. The core contains no LDS identifier, URL, pairing endpoint, or sender state type.

The host's field module owns native edits and remembered settings. For an editable input, `value` supplies its initial text; background outputs preserve existing edits. Increment the optional `reset_version` to replace that text once with `value`. Repeating the same version preserves subsequent typing. Read-only inputs display the extension's accepted value. Input/button identifiers must be unique and non-empty.

Non-secret settings survive disable/re-enable, updates and restarts. Password inputs (`secret: true`) are transient: they are excluded from saved form values and cleared when hidden, disabled or updated. Pairing tokens stored in opaque extension state remain encrypted with DPAPI. Older saved form data is migrated without retaining hidden fields or recognized password values.

Only a native user edit of the configured network input can grant an origin. Returned defaults, read-only values and explicit resets cannot grant a different origin; the page displays the actual allowed server. Changing the manifest's `networkSetting` clears that grant. Actions read current field values when processed, so queued form copies cannot restore a value that has been cleared.

Inside the LDS extension, the private draft-delivery module owns request correlation, latest/pending snapshots, sequence repair, retry limits and heartbeat scheduling. The sender supplies League interpretation and account consent through the existing event/effect interface. Delivery state retains its existing flat JSON keys, so installing an updated package preserves pairing, pending content and retry continuity.

## Limits and credentials

- WebAssembly system imports are rejected. Guest memory is limited to 32 MiB, each invocation gets a fresh 25-million-unit fuel budget, and UI/input/output sizes are bounded. Fuel measures interpreter work, not elapsed session time. The portable interpreter dispatch is deliberate: it avoids native stack growth in debug builds.
- Extension execution and HTTP run away from the UI and alarm worker. No extension receives the League lockfile password. Additional League requests are read-only and restricted to declared supported endpoints.
- Outbound HTTP uses normal certificate validation, disables redirects/proxies, and is restricted to the configured server origin. Plain HTTP is accepted only for loopback development servers. The permissive TLS client used for local LCU certificates is separate.
- Saved extension state, including companion credentials, is encrypted with Windows DPAPI for the current Windows user. Failure to load or save that state stops the extension and preserves existing files. Persistent extension credentials currently require Windows; the alarm application's other functionality remains independent.
- LDS sends visible champion IDs, hover/locked state, positions when available, bans, the source account identity, and optional allied PUUIDs/full Riot IDs for card matching. It excludes enemy identities, unrelated profile data, chat, and lockfile credentials. Source reports are not proof of game authenticity.
- Sending stops after five attempts or a 60-second retry window. New hovers replace pending data without resetting the budget. A changed Riot account pauses publication until confirmed. The last completed/cancelled snapshot remains until a newer session replaces it.

## Verification

```powershell
rtk cargo test --workspace
rtk cargo clippy --workspace --all-targets --all-features -- -D warnings
```

After building the Wasm package, check that changing full champion-select payloads and queued snapshots fit the host's execution budget:

```powershell
rtk cargo test --lib compiled_extension_handles_changing_drafts_while_delivery_is_pending -- --ignored
```

This loads the real compiled module, queues repeated hovers during an outstanding update, and checks delivery of the newest hover. It needs no running League client or receiver.

With the sibling `LDS-Companion-Server` Rust checkout available, also run the explicitly enabled integration check. It builds and starts a loopback-only receiver test harness; no Node process is required:

```powershell
rtk cargo test --lib compiled_extension_pairs_and_delivers_a_final_snapshot_to_the_real_receiver -- --ignored
```

It loads the actual downloadable module and sends its requests through the real receiver and SQLite protocol. Only its login/team adapter is a test fixture; production receiver startup always uses Firebase.
