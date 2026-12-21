# AGENTS.md

Thalvi delivers dictated words to the active window and, when switched on, drives apps. Before editing, read the decisions for the code you touch.

<!-- agent-docs-routing-table -->
| Area | Code | Decisions |
| --- | --- | --- |
| App and settings | crates/thalvi-app | [app.md](decisions/app.md) |
| Desktop control | crates/thalvi-desktop/src/tasks.rs, crates/thalvi-bench | [desktop-control.md](decisions/desktop-control.md) |
| Delivery and actions | crates/thalvi-desktop/src/delivery*, crates/thalvi-desktop/src/tasks.rs | [delivery.md](decisions/delivery.md) |
| Product and platforms | crates/thalvi-desktop/src/host*, crates/thalvi-app/ui | [product.md](decisions/product.md) |
| Recognition | crates/thalvi-desktop/src/recognizer*, crates/thalvi-desktop/src/contract*, crates/thalvi-desktop/src/engine*, crates/thalvi-desktop/src/local.rs, crates/thalvi-desktop/src/realtime.rs, crates/thalvi-desktop/src/whisper*, crates/thalvi-desktop/src/openai_live.rs, crates/thalvi-desktop/src/transducer.rs, crates/thalvi-desktop/src/tdt.rs, crates/thalvi-desktop/src/boosting.rs, crates/thalvi-desktop/src/models.rs, crates/thalvi-desktop/src/device*, crates/thalvi-desktop/src/entries.rs, crates/thalvi-desktop/src/whole_clip.rs, crates/thalvi-asr, speech/asr | [recognition.md](decisions/recognition.md) |
| Repository | .github, decisions, Cargo.toml | [repository.md](decisions/repository.md) |
| Wake and capture | crates/thalvi-desktop/src/wake*, crates/thalvi-desktop/src/capture.rs, crates/thalvi-desktop/src/audio*, crates/thalvi-desktop/src/vad.rs, crates/thalvi-desktop/src/hold.rs, crates/thalvi-desktop/src/cues.rs | [wake-and-capture.md](decisions/wake-and-capture.md) |
| Writing | crates/thalvi-desktop/src/writing.rs, crates/thalvi-desktop/src/chat*, crates/thalvi-desktop/src/replacements.rs, crates/thalvi-desktop/src/numbers*, crates/thalvi-desktop/src/spoken.rs, crates/thalvi-desktop/src/style.rs | [writing.md](decisions/writing.md) |
<!-- /agent-docs-routing-table -->

Here, *the user* is the person using Thalvi, and *the developer* is the person
directing you.

## Non-negotiables

- Thalvi asks the user to confirm right before any action that reaches other
  people or can't be undone, such as sending a message.
- Never rewrite `main`'s history.
- Every commit message and PR title follows Conventional Commits:
  `type(scope): summary`, the summary not starting with a capital letter.
  Types: `feat fix docs refactor test chore ci build perf`. Scopes: `desktop ci
  deps docs`. Run `git config core.hooksPath .githooks` once
  per clone.
- Never commit secrets, model weights, datasets, audio or camera captures,
  logs, plans or scratch notes, or PR screenshots.
  A committed secret is rotated; deleting the file does not fix it.
- Tests and CI never call a paid service.
- If a rule here fights the task, say so and get the developer's sign-off
  before breaking it.

## Good UX

- Latency our code adds is a bug. Keep the path from input to response short,
  use results as they stream in instead of waiting for whole responses, and
  move work that can wait off that path. Tricks that make waiting on a model
  feel shorter (starting early, a quick acknowledgement) are welcome when the
  recordings show they help, but numbers stay honest: report a model's real
  latency and the latency the user perceives separately, never one as the
  other.
- The user can always tell what Thalvi is doing, and can interrupt or cancel
  it at any moment.
- When something fails, the user is told what happened in plain words and the
  session recovers. No silent failures, no stuck states.
- Finish one flow end to end before starting the next. Fewer polished
  features beat many rough ones.

## Solid engineering

- Types carry the rules: make illegal states unrepresentable. No `any` in
  TypeScript; no `unwrap`/`expect` outside tests in Rust.
- Validate external input once, where it enters (network, devices, model
  output, config), and trust the typed value inside.
- Every call to a model, endpoint or tool records its latency and outcome in
  the opt-in metrics, so changes can be judged on real use.
- Fix root causes: trace a bug to where it starts. A guard is a fix only when
  the state it handles is legitimate.
- Tests: full coverage, no bloat. Every behavior is tested, with as few tests
  as that takes: one test per behavior, not per function, and table-driven
  cases instead of near-copies. Test what a caller can observe, not
  internals, and only failures that can really happen, not invented or
  far-fetched ones. A fix or feature first extends the existing test of that
  behavior with a row or an assertion that fails without it, and adds a test
  only when none covers it. Never sleep
  for a fixed time: drive time with a paused or fake clock, or wait for an
  observable event under a bounded timeout.
- Rust lint exceptions use a narrow `#[expect(..., reason = "...")]` for a
  specific invariant or platform requirement, never to make a gate pass. Do not
  add `#[allow(...)]` shims; review an exception when its surrounding code changes.
- Comments: default to none. Write one only for what the code can't say: a
  constraint, a platform quirk, an invariant (`// SAFETY:` on every `unsafe`
  block). Keep it to one line where possible. Never restate the code or
  narrate history; the commit carries that. Rust `///` states an item's
  contract, and every module starts with a `//!` line saying what it owns,
  so `grep -rm1 '^//!'` maps the code.
- Desktop OS code lives in `#[cfg(target_os)]` modules behind the desktop host
  interface; shared logic has no `cfg`. Every host implements every method;
  what a desktop can't do returns a typed reason the user sees, never a no-op.
- Rust layout — flat `crates/` with the directory name as the crate name, lints
  and dependency versions set at the workspace root, `lib.rs` only declaring
  and re-exporting modules, no `mod.rs`.
- Prefer a lint or a CI check over a new rule in this file.
- Before calling work done, run the gates. Report what you ran and what you
  could not verify.
- Use the real app with [verify-thalvi](.agents/skills/verify-thalvi/SKILL.md) when a change alters what the user sees or does at the desktop. For changes with no visible effect that unit tests prove at their interface, record the skipped rig check under Platforms.

## Keep it lean (YAGNI)

Build what is needed now, for the cases we have. Code that isn't written
can't break and doesn't slow down the next change.

- Keep changes to what the developer asked. Mention unrelated refactors,
  cleanups, or features you notice instead of doing them.
- No speculative generality: no trait or interface with one implementation, no
  option nobody sets, no plugin point, no layer "for later". Add the
  abstraction when the second implementation arrives. A test fake counts,
  which is why model APIs sit behind an interface.
- Don't extract a single-use helper unless it names a real concept.
- No compatibility shims or dead paths: when something changes, update its
  callers and delete the old code in the same change.
- Prefer the standard library and existing dependencies. A new dependency
  needs a reason in the PR.
- Before adding complexity for an unlikely case (a race, an attack, scale we
  don't have), state the failure, how likely it is, and the cost, and ask.

## Gates

Use [gates](.github/scripts/gates) for component checks and their prerequisites.
Set `GATES_DRY_RUN=1` to see the plan. Add new checks to the script and new
components to [CI](.github/workflows/ci.yml) with pinned toolchains and a
`windows-2025-vs2026` job for components that ship on Windows. Use npm and
commit lockfiles.

PR builds and tests follow changed paths. Markdown-only PRs still run `docs`,
`release`, `formal`, `dependencies` and `secrets`. Only `main` saves Rust caches.
Packaging runs alongside lint and tests. Run `.github/scripts/gates docs` to check
agent document sizes and routing paths.

The `main` ruleset requires only `ci-ok` and `commits-ok`. Add new jobs to
their workflow's `-ok` `needs`. See [required-checks.test.py](.github/scripts/required-checks.test.py).

The `desktop-windows` gate's tests use the real clipboard of the session they run in, and put
back what it held; they need a desktop session, which `windows-2025-vs2026` runners have.

Two CI checks are not in the script:

- Dependencies (`deny.toml`, cargo-deny 0.22.2): `cargo deny --workspace --locked
  check advisories licenses sources`.
- Secrets (`.gitleaks.toml`, gitleaks 8.30.1): `gitleaks git --redact --no-banner
  --verbose --log-opts=HEAD .` on the full history. With gitleaks on `PATH`, the
  pre-commit hook scans what is staged.

Locally, run checks in three stages; none replaces a required CI result.

- **Editing:** the closest check that sees the edit: `cargo test -p <crate> <filter>`,
  or the desktop UI test and `npm run typecheck` for the files touched. No
  workspace tests, docs, mutation testing or packaging. `cargo lint` needs the
  desktop UI built first (`npm ci`, then `npm run build`, each with
  `--prefix crates/thalvi-app/ui`).
- **Before push:** run `.github/scripts/gates changed origin/main HEAD` on
  committed changes. Report unrunnable gates skipped. Linux desktop/app:
  `windows-lint` with `cargo-xwin` (`cargo install cargo-xwin`; downloads MS
  CRT/SDK; MS terms); else `SKIPPED windows-lint`.
- **After pushing:** check [PR CI](.github/workflows/ci.yml). See
  [Heavy CI](.github/workflows/heavy.yml) for checks on `main`, including the
  GNOME AppImage smoke and Hyprland AppImage end-to-end checks.

Fuzz targets live in `fuzz/fuzz_targets/`, a nightly-only workspace of its own; run one with
`cargo fuzz run <target> -- -max_total_time=300` from `fuzz/`.
Before a release, `.github/scripts/break-it` runs long property tests, every fuzz target and
optionally mutants for hours (`--help`). Only a person, or an agent explicitly asked to, starts
`break-it cloud`: it rents a paid Docker cloud sandbox.

Run local mutation testing only through `.github/scripts/mutants-local` and
only when an issue asks for it. The script clears desktop session variables
and uses a temporary `HOME` because deliberately broken code could reach the
real clipboard, input or settings.

## Git and PRs

- Use small, descriptive commits. Tidy branches as needed before landing
  their commits with a merge commit.
- Cut `<type>/<slug>` branches from `main`, with up to three hyphenated words.
- A release bumps the version on `main` through a PR (`chore(desktop):
  release X.Y.Z`), then tags `desktop-vX.Y.Z` on `main`.
- Target `main`. The PR title becomes the merge subject. Describe the
  problem, then the fix. Use `Closes #N` to close an issue on merge,
  `Reverts #N` to reopen it, or `Refs #N` to cite it.
- A PR merges once the required checks pass.
- Keep the headings in `.github/pull_request_template.md` in every PR
  body and remove its instructional comments.
- Name each edited or deleted test under Changed tests and give the reason.
- Label every issue `area:desktop`, plus `windows`
  when Windows behaviour is involved. `ready` marks an issue an agent
  can take; `ci-regression` marks the one the heavy tier files.
- Add the `try` label to a PR to publish its AppImage and Windows test installer.
  Remove it to withdraw the downloads. On a fork PR, publishing consumes the
  label, so add it again for each commit you want to test.
- When opening an issue, use the matching form in `.github/ISSUE_TEMPLATE/`.
  For CLI-created issues, use its field labels as Markdown headings. Blank
  issues remain available for cases neither form fits; issues are optional.

## Docs

- Write only what the code cannot answer.
- A `decisions/` bullet records a choice someone might revisit:
  `**Name.** Rule. Why: … Rejected: …`, four lines at most. Edit it in place,
  in the PR that changes the decision.
- This file changes in the same PR as the convention it describes.
