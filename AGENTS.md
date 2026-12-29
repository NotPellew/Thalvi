# AGENTS.md

Thalvi aims to help people do everyday work by voice in the apps they already use.
Dictation and app control should work with local models or ones their organization
hosts, without requiring a personal AI subscription.

Read matching `decisions/` first.

<!-- agent-docs-routing-table -->
| Area | Code | Decisions |
| --- | --- | --- |
| App and settings | crates/thalvi-app, crates/thalvi-desktop/src/keyring.rs | [app.md](decisions/app.md) |
| Desktop control | crates/thalvi-desktop/src/tasks.rs, crates/thalvi-bench | [desktop-control.md](decisions/desktop-control.md) |
| Delivery and actions | crates/thalvi-desktop/src/delivery*, crates/thalvi-desktop/src/tasks.rs | [delivery.md](decisions/delivery.md) |
| Product and platforms | crates/thalvi-desktop/src/host*, crates/thalvi-app/ui | [product.md](decisions/product.md) |
| Recognition | crates/thalvi-desktop/src/recognizer*, crates/thalvi-desktop/src/contract*, crates/thalvi-desktop/src/engine*, crates/thalvi-desktop/src/local.rs, crates/thalvi-desktop/src/realtime.rs, crates/thalvi-desktop/src/whisper*, crates/thalvi-desktop/src/openai_live.rs, crates/thalvi-desktop/src/transducer.rs, crates/thalvi-desktop/src/tdt.rs, crates/thalvi-desktop/src/boosting.rs, crates/thalvi-desktop/src/models.rs, crates/thalvi-desktop/src/device*, crates/thalvi-desktop/src/entries.rs, crates/thalvi-desktop/src/whole_clip.rs, crates/thalvi-asr, speech/asr | [recognition.md](decisions/recognition.md) |
| Repository | .github, decisions, Cargo.toml | [repository.md](decisions/repository.md) |
| Wake and capture | crates/thalvi-desktop/src/wake*, crates/thalvi-desktop/src/capture.rs, crates/thalvi-desktop/src/audio*, crates/thalvi-desktop/src/vad.rs, crates/thalvi-desktop/src/hold.rs, crates/thalvi-desktop/src/cues.rs | [wake-and-capture.md](decisions/wake-and-capture.md) |
| Writing | crates/thalvi-desktop/src/writing*, crates/thalvi-desktop/src/chat*, crates/thalvi-desktop/src/replacements.rs, crates/thalvi-desktop/src/numbers*, crates/thalvi-desktop/src/spoken.rs, crates/thalvi-desktop/src/style.rs | [writing.md](decisions/writing.md) |
<!-- /agent-docs-routing-table -->

*User* uses Thalvi; *developer* directs you.

## Non-negotiables

- Confirm external/irreversible actions (e.g. sending messages).
- Never rewrite `main`; tests/CI never call paid services; get sign-off to break rules.
- Conventional Commits (commits/PRs): `type(scope): summary` (lowercase); types `feat fix docs refactor test chore ci build perf`, scopes `desktop ci deps docs`. Run `git config core.hooksPath .githooks` once.
- Never commit secrets (rotate if leaked), weights, datasets, captures, logs, plans, scratch, or screenshots.
- Test reference images (`crates/thalvi-app/tests/goldens/`) are allowed, unlike PR screenshots; change them in the same PR as the drawing (`THALVI_UPDATE_GOLDENS=1 cargo test -p thalvi-app overlay_goldens`).

## Good UX

- Latency we add is a bug: keep paths short, stream, defer work; report real vs. perceived separately.
- Show status, allow cancel, recover with plain errors (no silent/stuck states); finish one flow first.

## Solid engineering

- Make illegal states unrepresentable: no TS `any`, no prod `unwrap`/`expect`; validate external input once.
- Record model/endpoint/tool latency & outcome in metrics. Fix root causes; guard only valid states.
- Tests: one per observable behavior, table-driven, real failures; extend existing first; no fixed sleeps (fake clock/bounded wait).
- Narrow `#[expect(..., reason = "...")]` only (no `#[allow]`). Comments: none by default; only constraints, quirks, `// SAFETY:`, `///`, `//!`.
- `#[cfg(target_os)]` behind desktop host (unsupported = typed reason, not no-op). Flat `crates/`, root lints/deps, `lib.rs` re-exports only, no `mod.rs`. Prefer lints/CI over rules.
- Gates green in PR CI before done; report unverified. Visible changes: [verify-thalvi](.agents/skills/verify-thalvi/SKILL.md); else note skipped rig under Platforms.

## YAGNI

- Stay scoped; note unrelated cleanups. No shims/dead paths. Prefer stdlib/existing deps; justify new deps in PR.
- No speculative generality (abstract at 2nd impl; fakes count) or single-use helpers unless naming a concept. Ask (failure/likelihood/cost) before unlikely guards.

## Gates

Before push: .github/scripts/before-push

Use [gates](.github/scripts/gates) (`GATES_DRY_RUN=1` for plan); `gates docs` checks caps/routing. Add checks there & components to [CI](.github/workflows/ci.yml) (pinned toolchains, `windows-2025-vs2026`, npm lockfiles), wired into `ci-ok`/`commits-ok` ([required-checks.test.py](.github/scripts/required-checks.test.py)). `desktop-windows` uses/restores clipboard.

Outside `gates`: `cargo deny --workspace --locked check advisories licenses sources`; `gitleaks git --redact --no-banner --verbose --log-opts=HEAD .` (hook scans staged).

Local stages (none replaces CI):
- **Builds and tests:** everyone (coders, reviewers, chats) starts them through [try](.github/scripts/try), never through `dev-job` directly. It keeps short checks on a free local build slot and sends the rest to a GitHub machine; it drops files written there, so run `npm ci`, `npm run build` and `cargo fmt` directly, and a Rust build you need here with `--local` (see its help).
- **Editing:** closest check of the changed code: `.github/scripts/try [--os linux|windows] -- cargo test -p <crate> <filter>` (UI: `npm test`, `npm run typecheck`). Local `cargo lint` needs UI built (`npm ci && npm run build` in `crates/thalvi-app/ui`). GitHub gets tracked files with edits; upload and log are public.
- **Before push:** `.github/scripts/before-push` and the pre-push hook, not the full `gates changed`.
- **After pushing:** [PR CI](.github/workflows/ci.yml) is the full check and the one that counts; then [Heavy CI](.github/workflows/heavy.yml) on `main`. To run gates without a PR: `try -- .github/scripts/gates changed origin/main HEAD`; report skipped gates.

Fuzz (`fuzz/`, nightly): `cargo fuzz run <target> -- -max_total_time=300`. Soak: `.github/scripts/break-it` (`break-it cloud` paid—ask only). Mutants: `.github/scripts/mutants-local` (if asked).

Performance, base against head in the Hyprland rig: `.github/scripts/perf-ab` (`--update-pr N` writes the table into the PR; not in CI).

## Git and PRs

- Small commits; tidy before merge. Branch `<type>/<slug>` (≤3 words) from `main`. Release: `chore(desktop): release X.Y.Z` PR, then tag `desktop-vX.Y.Z`.
- PRs target `main` (title = merge subject), merge on required checks: problem then fix (`Closes`/`Reverts`/`Refs #N`), keep `.github/pull_request_template.md` headings (no comments), justify edited/deleted tests under Changed tests.
- `try` label publishes test installers (remove to withdraw; consumed per commit on forks).
- Issues optional (`.github/ISSUE_TEMPLATE/` or blank); labels: `area:desktop`, `windows`, `ready`, `ci-regression`.
- An issue from an outside author is never built as written. To take it up, the owner's side files a new issue with the agreed scope. That issue's conversation is locked, and its body and comments do not mention the report.

## Docs

- Write only what code can't answer; update `AGENTS.md` with conventions. `decisions/` bullets: `**Name.** Rule. Why: … Rejected: …` (≤4 lines), edited in place.
