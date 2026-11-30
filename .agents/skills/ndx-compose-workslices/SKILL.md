---
name: ndx-compose-workslices
description: Compose or reconcile GitHub workslice issues for an existing phase in a repository roadmap. Use when asked to compose workslices for a named phase and map them back to the roadmap.
---

# Compose workslices for a roadmap phase

Example invocation: `$ndx-compose-workslices P03 in docs/ROADMAP.md`. Resolve paths and the GitHub destination from the **project being planned**, even when this skill is installed globally.

## Confirm the planning inputs

1. Read the project instructions, the requested roadmap (default to the project's authoritative roadmap), and the definition of the requested phase. Match the exact phase ID at its definition. A mention in a dependency, an example, or a placeholder like `Pnn` is insufficient. If the file or phase is missing or ambiguous, identify the missing input before changing files or issues. Keep phase creation a separate task.
2. Identify the destination GitHub repository from project instructions and git remotes. Resolve fork/upstream ambiguity before publishing. Verify authenticated access, Issues availability, and any available issue-write permission information. Read access alone does not establish write access. Use the first intended issue mutation to confirm capability if the credential exposes no finer permission signal. A permission denial blocks further writes until access is restored.
3. Read the phase's product outcome, prerequisites, deliverables and exit gates. Consult the PRD, decisions, prior gate evidence and recent progress as relevant. Fetch mapped issues and comments, and search both open and closed issues for matching IDs, outcomes and regressions. Record unmet prerequisites as blockers. A completed, fully mapped phase needs no new issues unless the request identifies new work.

## Compose the phase

Split the phase into independently verifiable outcomes. Assign every in-scope deliverable and integrated gate to an owning slice. Preserve existing IDs, issue history and mappings. Allocate new stable IDs using the project's convention (for example, `P03-S01`). List actual prerequisites and check the dependency graph for cycles.

Use the repository's workslice issue template when present. Each issue should give the next writer enough information to verify delivery:

- **Outcome** — the observable change and its parent phase or requirement.
- **Scope and dependencies** — boundaries, inputs, prerequisite IDs and links, and who owns any external qualification.
- **Acceptance criteria** — observable behavior or thresholds through the normal user or system entry point.
- **Verification** — fixtures, environment, steps, expected results and evidence to retain. For integrated gates, specify independent verification and a plausible known-bad control for each decisive check. For measured claims, define the workload and measurement boundaries.

## Publish and reconcile

Create missing issues in dependency order, targeting the resolved repository explicitly. Reuse a matching issue and preserve existing evidence when refining it. Resolve conflicting mappings before assigning an ID. Use the URL returned by GitHub for each mapping. If a write times out, look up the exact ID and inspect the issue before retrying. If publication stops partway, report confirmed URLs and pending slices so a rerun can resume safely.

Map each slice ID, issue URL and dependencies into the existing phase section. Verify the published bodies, coverage of the exit gates, dependency links and absence of duplicate mappings. Follow the project's rules for derived state, progress entries and publication. Where a roadmap state snapshot is maintained, refresh it from a complete fetch of all mapped issues and relevant comments. Retain the last successful snapshot if the fetch is incomplete.

Report which issues were created, reused or blocked, where the roadmap was updated, and the earliest eligible slice with its rationale. Composition ends at that handoff. Implementation, closure and gate decisions require their own evidence.
