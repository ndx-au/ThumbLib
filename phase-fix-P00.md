# Phase Fix Ledger — P00

- **Phase:** `P00` — Workspace Bootstrap, Ecosystem Pinning & Domain Contracts
- **Pass:** 1
- **Reviewed UTC:** 2026-11-30T03:55:00Z
- **Reviewed revision:** `485f60b0e8af9e2632d7bae7f535ce8576185c3c` (`main`)
- **Verdict:** `NEEDS_FIXES`
- **Summary:** 4 open, 0 independently verified fixed, 0 regressed

## Slice audit

- #1 and #4 passed independent reproduction and remain closed as completed.
- #2 is open for the two findings below.
- #3 is open for two wire-format findings. Its other sidecar acceptance checks passed.
- #5 remains open for independent verification of the fixes and phase closure.

## Open findings

- [ ] **F01** (Major) — P00-S02 [#2](https://github.com/ndx-au/ThumbLib/issues/2#issuecomment-7268295335), Gate 3
  - First seen in pass 1 at `485f60b`. `AppConfig::load_or_create` uses the Craft no-overwrite creation path. On hard-link failure it publishes a visible destination before copying into it.
  - Run the ordinary CLI in a fresh isolated config directory under `strace -e inject=linkat:error=EOPNOTSUPP`. The trace creates and writes the final filename after the link fails. Require temp → sync → rename on initialization and replacement, and preserve settings from concurrent saves.
- [ ] **F02** (Major) — P00-S02 [#2](https://github.com/ndx-au/ThumbLib/issues/2#issuecomment-7268329120), CLI no-panic policy
  - First seen in pass 1 at `485f60b`. Invoke `tl config paths --json` with stdout connected to a pipe whose read end has closed. The candidate panics and exits 101.
  - Require successful normal output and a controlled exit when writing to closed stdout or stderr.
- [ ] **F03** (Major) — P00-S03 [#3](https://github.com/ndx-au/ThumbLib/issues/3#issuecomment-7268370546), Gate 2
  - First seen in pass 1 at `485f60b`. Substitute `80000000000000000000000000` for the golden asset ID. The decoder accepts the overflowing ULID and aliases the zero ID.
  - Require all four ID types to reject overflow through text parsing and JSON deserialization while preserving the maximum valid 128-bit ULID.
- [ ] **F04** (Major) — P00-S03 [#3](https://github.com/ndx-au/ThumbLib/issues/3#issuecomment-7268370546), Gates 2 and 4
  - First seen in pass 1 at `485f60b`. Use `+10000-12-31T23:59:59Z` or `9999-12-31T23:59:59-01:00` as a document or note timestamp. The candidate accepts both and can serialize a year outside RFC 3339.
  - Require a four-digit UTC year after offset normalization and reject expanded in-memory years on encode.

## Exit gate and known-bad control log

- Gate 1 passed locally and on hosted CI, including the expected lint rejection.
- Gate 2 passed the golden, path, version, budget and atomic write checks. The additional identifier and timestamp controls exposed F03 and F04.
- Gate 3 failed first-time rename verification when the hard link was forced to fail. Normal paths, malformed JSON, an unwritable config directory and developer-home isolation passed the first independent run.
- Gate 4 passed the dependency pin audit. F04 showed that the timestamp decoder could exceed the ADR's wire format.
- [Independent pass 1 evidence](https://github.com/ndx-au/ThumbLib/issues/5#issuecomment-7268358222)
- The independent review will rerun all gates against the fixed revision.
