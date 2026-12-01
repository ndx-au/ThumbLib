# Phase Fix Ledger — P04

- **Phase:** `P04` — Local Daemon, Loopback REST/SSE API, MCP Server & Companion Agent Skill (`tl-daemon`, `tl-mcp`)
- **Pass:** 1 (fix Pass 1 applied at `dc066c9`)
- **Reviewed UTC:** 2026-12-01T04:02:17Z
- **Reviewed revision:** `c955f26574bd178495bdcfe3528b17a3c7642e10` (`main`; implementation tip `d2728f7757b0e73a270846b0492d6b8533779fc0`)
- **Fix revision:** `dc066c922d8ee0d3cb10f292913de4ae32d7a5e5`
- **Verdict:** `NEEDS_FIXES` → implementation claims fixed; awaiting independent Pass 2 clearance
- **Summary:** 0 open · 3 verified fixed (awaiting independent clearance) · 0 regressed
- **Predecessor caveat (not a P04 finding):** `P02` remains `PARTIAL` for external interactive Wayland/X11 `F01` on `#19`/`#20` (`phase-fix-P02.md`). Documented only; no P04 AC failed because of it.

## Slice audit

| Slice | Issue | GitHub state (at review start) | Tested rev | Status | Notes |
| --- | --- | --- | --- | --- | --- |
| `P04-S01` | `#27` | CLOSED | `edd7338` / `c955f26` | PASS | Gate 1 lifecycle/auth/non-loopback + `ADR-0006` independently reproduced (integration tests + manual CLI/`curl`). |
| `P04-S02` | `#28` | CLOSED → reopen for `F03` → fix | `dc066c9` | FIXED (awaiting Pass 2) | SIGKILL OS-process known-bad + reconnect/resync asserted in `daemon_sse_sync`. |
| `P04-S03` | `#29` | CLOSED → reopen for `F02` → fix | `dc066c9` | FIXED (awaiting Pass 2) | All 8 tools exercised over authenticated Streamable HTTP client against daemon `/mcp`. |
| `P04-S04` | `#30` | CLOSED → reopen for `F01` → fix | `dc066c9` | FIXED (awaiting Pass 2) | Full 7-step skill workflow over authenticated Streamable HTTP + stdio WAL + `401` controls. |
| `P04-S05` | `#31` | OPEN | `dc066c9` | OPEN | Independent exit review Pass 2; remains open until findings cleared by verify-phase. |

## Open findings

_(none — all Pass 1 findings claimed fixed below; independent `ndx-verify-phase` owns clearance/deletion of this ledger)_

## Verified fixed (awaiting full phase clearance)

- [x] **F01** (`Major`) — **Slice:** `P04-S04` (`#30`) · **Ref:** Exit Gate 4 / `#30` AC2 · `crates/tl-cli/tests/mcp_skill_harness.rs`
  - **First seen:** Pass `1` (`c955f26574bd178495bdcfe3528b17a3c7642e10`) · **Fixed:** Fix Pass `1` (`dc066c922d8ee0d3cb10f292913de4ae32d7a5e5`)
  - **Defect:** `#30` AC2 requires the external MCP harness to execute the full 7-step companion skill workflow over **both** `stdio` and Streamable HTTP. Harness previously only probed `/mcp` for `401` then continued on stdio.
  - **Fix:** Authenticated `StreamableHttpClientTransport` runs `run_skill_workflow` against daemon `/mcp` (`skill_generated_http.png`), retaining stdio WAL workflow + unauth/wrong-token `401` controls + SSE observation.
  - **Evidence:** `cargo +1.95.0 test -p tl-cli --test mcp_skill_harness -- --nocapture` → ok (8.72s) at `dc066c9`; log `/var/tmp/tl-p04-f01-test.log`.

- [x] **F02** (`Major`) — **Slice:** `P04-S03` (`#29`) · **Ref:** Exit Gate 3 / `#29` AC2 · `crates/tl-daemon/tests/mcp_tools.rs`
  - **First seen:** Pass `1` (`c955f26574bd178495bdcfe3528b17a3c7642e10`) · **Fixed:** Fix Pass `1` (`dc066c922d8ee0d3cb10f292913de4ae32d7a5e5`)
  - **Defect:** All 8 tools were covered over duplex-stdio/API only; Streamable HTTP path only asserted `401` and spun an unused server.
  - **Fix:** Shared `exercise_all_eight_tools` helper runs over duplex-stdio WAL **and** authenticated Streamable HTTP against daemon `/mcp`; keeps out-of-root/`..` known-bad + concurrency stress.
  - **Evidence:** `cargo +1.95.0 test -p tl-daemon --test mcp_tools -- --nocapture` → ok at `dc066c9`; log `/var/tmp/tl-p04-f02-test.log`.

- [x] **F03** (`Minor`) — **Slice:** `P04-S02` (`#28`) · **Ref:** Exit Gate 2 known-bad control · `crates/tl-gui/tests/daemon_sse_sync.rs`
  - **First seen:** Pass `1` (`c955f26574bd178495bdcfe3528b17a3c7642e10`) · **Fixed:** Fix Pass `1` (`dc066c922d8ee0d3cb10f292913de4ae32d7a5e5`)
  - **Defect:** Known-bad used graceful `shutdown()` instead of hard-killing the daemon OS process.
  - **Fix:** Spawn `tl daemon start` as a real OS process, `kill -KILL` that PID (stale `daemon.pid` retained), assert `DaemonDisconnected` + preserved selection, then in-process restart with stale-PID cleanup and auto-reconnect/resync.
  - **Evidence:** `cargo +1.95.0 test -p tl-gui --test daemon_sse_sync -- --nocapture` → ok (0.64s) at `dc066c9`; log `/var/tmp/tl-p04-f03-test.log`.

## Exit gate & known-bad control log (Pass 1 + Fix Pass 1)

| Gate | Passing check | Known-bad control | Expected vs observed failure | Result |
| --- | --- | --- | --- | --- |
| Workspace quality | `cargo +1.95.0 fmt --all -- --check`; `clippy --workspace --all-targets -- -D warnings`; `test --workspace` (`CARGO_BUILD_JOBS=2`, repo `target/`) at `dc066c9` | N/A (lint gate already `-D warnings`) | All green; workspace `test_exit=0` (~267s) | PASS |
| Gate 1 (Daemon security) | Unchanged from Pass 1 | Missing/wrong bearer → `401`; non-loopback rejected | Prior PASS retained | PASS |
| Gate 2 (REST/SSE/GUI) | `daemon_sse_sync` SSE `< 500 ms` + **SIGKILL** reconnect | Concurrent stress zero `SQLITE_BUSY`; SIGKILL/restart GUI control | SIGKILL leaves stale PID; GUI disconnects then reconnects after restart | PASS (F03 fixed) |
| Gate 3 (MCP tools) | 8 tools over duplex-stdio **and** authenticated Streamable HTTP; daemon-proxy + WAL | Out-of-root / traversal → structured MCP error | Tool suite PASS on stdio + HTTP | PASS (F02 fixed) |
| Gate 4 + M2 MCP qual | `skills/thumblib/SKILL.md`; harness full workflow over stdio WAL **and** Streamable HTTP; YouTube WebP `<= 2_048_000`; sidecar portability; `/mcp` `401` | Unauth/wrong-token `/mcp` → `401`; out-of-root register → MCP error | stdio + HTTP workflows PASS | PASS (F01 fixed) |
