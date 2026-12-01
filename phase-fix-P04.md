# Phase Fix Ledger — P04

- **Phase:** `P04` — Local Daemon, Loopback REST/SSE API, MCP Server & Companion Agent Skill (`tl-daemon`, `tl-mcp`)
- **Pass:** 1
- **Reviewed UTC:** 2026-12-01T04:02:17Z
- **Reviewed revision:** `c955f26574bd178495bdcfe3528b17a3c7642e10` (`main`; implementation tip `d2728f7757b0e73a270846b0492d6b8533779fc0`)
- **Verdict:** `NEEDS_FIXES`
- **Summary:** 3 open · 0 verified fixed · 0 regressed
- **Predecessor caveat (not a P04 finding):** `P02` remains `PARTIAL` for external interactive Wayland/X11 `F01` on `#19`/`#20` (`phase-fix-P02.md`). Documented only; no P04 AC failed because of it.

## Slice audit

| Slice | Issue | GitHub state (at review start) | Tested rev | Status | Notes |
| --- | --- | --- | --- | --- | --- |
| `P04-S01` | `#27` | CLOSED | `edd7338` / `c955f26` | PASS | Gate 1 lifecycle/auth/non-loopback + `ADR-0006` independently reproduced (integration tests + manual CLI/`curl`). |
| `P04-S02` | `#28` | CLOSED → reopen for `F03` | `8597c85` / `c955f26` | FAIL (Minor) | REST/SSE/CLI/GUI sync + `<500 ms` PASS; known-bad uses graceful `shutdown()` instead of specified `SIGKILL`. |
| `P04-S03` | `#29` | CLOSED → reopen for `F02` | `3932aa3` / `c955f26` | FAIL (Major) | All 8 tools over duplex-stdio + daemon-proxy API PASS; Streamable HTTP tool calls not exercised. |
| `P04-S04` | `#30` | CLOSED → reopen for `F01` | `d2728f7` / `c955f26` | FAIL (Major) | Full skill workflow over stdio (WAL + daemon proxy) PASS; Streamable HTTP only gets `/mcp` `401` probes. |
| `P04-S05` | `#31` | OPEN | `c955f26` | OPEN | Independent exit review Pass 1; remains open until findings cleared. |

## Open findings

- [ ] **F01** (`Major`) — **Slice:** `P04-S04` (`#30`) · **Ref:** Exit Gate 4 / `#30` AC2 · `crates/tl-cli/tests/mcp_skill_harness.rs`
  - **First seen:** Pass `1` (`c955f26574bd178495bdcfe3528b17a3c7642e10`) · **Last checked:** Pass `1` (`c955f26574bd178495bdcfe3528b17a3c7642e10`)
  - **Defect:** `#30` AC2 requires the external MCP harness to execute the full 7-step companion skill workflow over **both** `stdio` and Streamable HTTP. `skill_workflow_over_stdio_wal_and_daemon_http` runs the workflow only over `stdio` (WAL + daemon-proxy). After starting the daemon it only probes unauthenticated/wrong-token `POST /mcp` for `401`, then continues the workflow on a second **stdio** client (`TokioChildProcess` → `tl mcp --transport stdio`). No `rmcp` Streamable HTTP client invokes tools against `http://127.0.0.1:<port>/mcp` with a valid bearer token.
  - **Reproduce:**
    ```bash
    cargo +1.95.0 test -p tl-cli --test mcp_skill_harness -- --nocapture
    # Inspect crates/tl-cli/tests/mcp_skill_harness.rs after `mcp_url` — only 401 probes; workflow resumes on stdio `client2`.
    ```
    Independent probe (transport works, coverage missing): with daemon running and `Authorization: Bearer $(cat $CFG/daemon.token)`, `POST /mcp` `initialize` returned HTTP `200` + MCP `serverInfo.name=thumblib`, proving the endpoint is live while the harness still never runs the 7-step workflow over it.
  - **Expected vs observed:** Expected authenticated Streamable HTTP end-to-end skill workflow (overview→…→YouTube WebP) with artifacts. Observed: stdio-only workflow + HTTP `401` controls; misleading artifact name `skill_generated_http.png` is produced via stdio proxy.
  - **Required to close:** Extend the external harness to run the full 7-step workflow through an authenticated Streamable HTTP MCP client against daemon (or `tl mcp --transport http`) `/mcp`, record payloads/WebP size/sidecar portability, keep existing `401` controls, and re-verify Gate 4 at the fix revision.

- [ ] **F02** (`Major`) — **Slice:** `P04-S03` (`#29`) · **Ref:** Exit Gate 3 / `#29` AC2 · `crates/tl-daemon/tests/mcp_tools.rs`
  - **First seen:** Pass `1` (`c955f26574bd178495bdcfe3528b17a3c7642e10`) · **Last checked:** Pass `1` (`c955f26574bd178495bdcfe3528b17a3c7642e10`)
  - **Defect:** `#29` AC2 requires all 8 `rmcp` tools to pass over both `stdio` and Streamable HTTP (daemon proxy + WAL fallback). `mcp_all_eight_tools_stdio_wal_and_http_daemon_proxy` exercises tools over in-process duplex IO and `McpBackend` daemon-proxy API calls, then only asserts `/mcp` `401` for missing/wrong token and constructs a `StreamableHttpService` without performing any tool `call_tool` over HTTP.
  - **Reproduce:**
    ```bash
    cargo +1.95.0 test -p tl-daemon --test mcp_tools -- --nocapture
    # See lines after "Standalone Streamable HTTP MCP service" — bind + abort; no HTTP tool invocations.
    ```
  - **Expected vs observed:** Expected each of the 8 tools invoked successfully over Streamable HTTP. Observed: HTTP auth probes + unused HTTP server task; tool coverage is stdio/API-only.
  - **Required to close:** Add authenticated Streamable HTTP client integration covering all 8 tools (or a clearly complete shared helper used by Gate 3 + Gate 4), keep out-of-root/`..` known-bad controls, and re-verify Gate 3.

- [ ] **F03** (`Minor`) — **Slice:** `P04-S02` (`#28`) · **Ref:** Exit Gate 2 known-bad control · `crates/tl-gui/tests/daemon_sse_sync.rs`
  - **First seen:** Pass `1` (`c955f26574bd178495bdcfe3528b17a3c7642e10`) · **Last checked:** Pass `1` (`c955f26574bd178495bdcfe3528b17a3c7642e10`)
  - **Defect:** `#28` verification / Gate 2 known-bad control specifies terminating the daemon with `SIGKILL` while the GUI is attached. The test uses `handle1.shutdown().await` (graceful stop). Disconnect/reconnect assertions still pass under graceful stop, but abrupt-kill PID/socket stale-recovery interaction with GUI reconnect is not covered.
  - **Reproduce:** Read `gui_attaches_to_daemon_receives_sse_under_500ms_and_recovers_after_restart` step 4 (`handle1.shutdown()`).
  - **Expected vs observed:** Expected `SIGKILL` (or equivalent hard kill of the daemon OS process) then reconnect/resync. Observed: graceful coordinator shutdown only.
  - **Required to close:** Strengthen the control to hard-kill the daemon process (then restart), assert `DaemonDisconnected` + preserved selection, then auto-reconnect/resync without panic.

## Verified fixed (awaiting full phase clearance)

_(none)_

## Exit gate & known-bad control log (Pass 1)

| Gate | Passing check | Known-bad control | Expected vs observed failure | Result |
| --- | --- | --- | --- | --- |
| Workspace quality | `cargo +1.95.0 fmt --all -- --check`; `clippy --workspace --all-targets -- -D warnings`; `test --workspace` (`CARGO_BUILD_JOBS=2`, repo `target/`); `cargo tree -p tl-core` (no `egui`/`eframe`/`wgpu`/`winit`/`axum`/`rmcp`/`tokio`); workspace `unsafe_code = "forbid"` + non-test clippy unwrap/expect/panic/todo deny | N/A (lint gate already `-D warnings`) | All green; `test_exit=0` | PASS |
| Gate 1 (Daemon security) | `daemon_lifecycle_security` + `daemon_cli`; manual `tl daemon start --bind 0.0.0.0:47821` → exit 1; start `127.0.0.1:0` → token mode `600`; `/v1/health` | Missing/wrong bearer → `401`; valid → `200`; non-loopback bind rejected before listen | Observed `401`/`401`/`200`; non-loopback JSON `invalid_bind_address`; stop cleans PID/socket | PASS |
| Gate 2 (REST/SSE/GUI) | `rest_sse_api` all 12 endpoints HTTP+Unix; `daemon_proxy_cli`; `daemon_sse_sync` SSE `< 500 ms` + reconnect | Concurrent stress zero `SQLITE_BUSY`; kill/restart GUI control | Functional sync PASS; kill control is graceful only (`F03`) | FAIL (`F03`) |
| Gate 3 (MCP tools) | 8 tools over duplex-stdio + daemon-proxy API; `library_overview` `_meta.tokenizer=utf8_bytes_div_4` `< 500`; preview WebP; immediate register; out-of-root/`..` reject | Out-of-root / traversal → structured MCP error | Tool suite PASS on stdio/API; Streamable HTTP tool path missing (`F02`). Tokenizer methodology challenged: coarse bytes/4 but documented + asserted on fixture; independent `/mcp` initialize confirms Craft metadata | FAIL (`F02`) |
| Gate 4 + M2 MCP qual | `skills/thumblib/SKILL.md` present; harness full workflow over stdio WAL + stdio daemon-proxy; YouTube WebP `<= 2_048_000`; sidecar portability; `/mcp` `401` | Unauth/wrong-token `/mcp` → `401`; out-of-root register → MCP error | stdio workflow PASS; Streamable HTTP end-to-end workflow missing (`F01`). Manual authenticated `/mcp` initialize succeeded (`200`), confirming gap is harness coverage not a dead endpoint | FAIL (`F01`) |
