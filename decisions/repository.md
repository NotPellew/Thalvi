# Repository

Branches, CI, checks and releases.

- **Merge commits; only `main` is fixed.** PRs land as merge commits, and PR
  branches may be rewritten before merge. Why: the commits show the work being
  iterated, which is enough; no full audit trail. Rejected: squash merge (hides
  the iteration), a force-push block on all branches (more friction).
- **Work lands on `main`; a tag releases it.** PRs target `main`, the only long-lived branch, and only a tag on `main`
  publishes a release. Run by hand on `main` and approved, the release workflow publishes an `X.Y.Z-dev.N` prerelease, never
  Latest, for the Development update choice; when the matching `desktop-vX.Y.Z` tag is already a strict ancestor of the built
  commit, the build is `X.Y.(Z+1)-dev.N`, so it still sorts newer than that stable and the Development feed names it (#935).
  Why: GitHub closes issues natively, and few dev builds get tested. Rejected: a
  second integration branch (a workflow faked issue closing for it), a version commit per dev build, a build per push.
- **Code owners, no required approval.** The `main` ruleset requires no approving review, only the
  required checks and the code-owner review: a PR that changes a path in `.github/CODEOWNERS` (tooling,
  agent rules, decisions, the updater and installer, toolchain settings, dependencies) waits for the owner's review, and any other
  merges on green CI. The owner bypasses the ruleset to merge their own PRs. Why: the owner approves
  what agents build when an issue is marked `ready`, so a second check at merge only repeats it; T3 Code,
  OpenCode and Hex gate only their protected paths this way. Rejected: the `hold` workflow, which
  approved a fix-only PR as GitHub Actions and held every other agent PR (about 700 lines to keep in step with
  the ruleset), the `owner-ok` label, a pending status (agent runs wait on it).
- **One required check per workflow.** The ruleset requires only `ci-ok` and `commits-ok`, which wait
  for every other job of their workflow; a test fails when a job is missing from their `needs`. Why: each
  renamed or added job needed an owner edit of the ruleset. A branch from before a new job can merge
  without it; heavy.yml's run on `main` then runs it and files a ci-regression issue on failure.
  Rejected: naming every job in the ruleset (Vardli's list missed six gates); a glob (rulesets have none).
- **Issues are optional.** Why: in a 9-day solo build, PRs and the commit
  history are record enough. Rejected: an issue for every change.
- **`unsafe` only at native FFI boundaries.** The workspace denies `unsafe`; Windows host modules and
  Linux WebGPU/ONNX integration opt out narrowly, each block with `// SAFETY:`.
  Why: desktop control and GPU discovery/placement need raw native calls.
  Rejected: workspace `forbid` (prevents these integrations), `unsafe` allowed everywhere.
- **Commit checks run on `pull_request`.** They need only read access, and
  changes to them take effect in the PR that makes them. Rejected:
  `pull_request_target`, which runs the base branch's workflow definition.
- **Releases wait for approval.** `publish` runs in a `release` environment only the developer can approve. `verified` is only
  a pointer. A release checks the GitHub API for a successful heavy run on its commit and refuses otherwise; a development build
  (`X.Y.Z-dev.N`) needs only a commit on `main` and the approval. Why: agent tokens can push tags, and a tag builds and publishes
  to users. Rejected: a tag ruleset (the token acts as the developer, so any bypass for the developer also lets agents through).
- **The approved `publish` job signs for the updater.** It signs the downloaded packages with `tauri signer sign`
  after an `--ignore-scripts` install, checks each signature against the committed public key, and writes `latest.json`.
  Why: the key in the `release` environment never reaches a job that runs build scripts. Rejected: signing inside
  `tauri build` (`createUpdaterArtifacts`), which needs the key in both package jobs and fails PR builds without it.
- **Dependency and secret gates.** cargo-deny checks advisories, licences and sources; gitleaks scans
  history in CI and staged changes in a hook. Why: nothing else watched Rust advisories, the binaries link
  every crate, and on a public repo a pushed secret has leaked. Rejected: bans (nothing to ban), flagging
  unmaintained transitive crates (no upgrade exists), a hook that refuses when gitleaks is missing.
- **Rust caches are saved only on `main`.** The heavy tier runs on pushes to `main` and saves the Rust caches there,
  each from the job that builds it in full; PRs, `formal` and mutation runs only read them. Why: a PR can read only its own and its base branch's caches,
  so per-PR copies left every new PR cold and filled the 10 GB limit. Rejected: saving on every PR.
- **Dependencies build optimized in tests.** `[profile.dev.package."*"]` sets `opt-level = 2`; workspace crates stay unoptimized.
  Why: overlay rendering and audio work in dependencies dominated the test run: at 4 threads the workspace tests ran
  34 s to 14 s, for a cold build 145 s to 167 s at 4 jobs, paid only on a cache miss. Rejected: a list of chosen
  crates to keep in step with the lockfile; `debug = "line-tables-only"`, which built no faster.
- **PRs run what changed; `main` runs everything.** A PR runs the steps its paths affect, and anything unmapped
  runs all, except Markdown outside `crates/` and `speech/`, which runs no unit. PR CI shards mutants on the diff of files in `examine_globs`.
  Why: mutants failed after merge in 24 of 60 Heavy runs (30 Nov–4 Dec), while only 36% of PRs since 16 Nov touched those files.
  Rejected: Heavy-only mutation testing misses the PR merge gate. Heavy still runs every gate plus mutants since `verified`.
- **Local checks run in three stages.** Editing runs the closest check; before pushing, `.github/scripts/gates changed origin/main HEAD` runs each component `changed` names once, with `TESTS`, and only `all` (an unmapped diff) builds a package locally; PR CI and `main` are unchanged (13 Nov 2026; `gates changed` runs them since #939, 3 Dec 2026).
  Why: in 54 PR server jobs the AppImage took a median 135 s of a 261 s gate (53%), and a branch ran the full gate 2.3 times on average.
  Rejected: nextest, sccache or a shared target (no measurement points at them), a second path mapping, dropping the package from CI.
- **Packages build beside the checks.** `package-linux` and `package-windows` build the AppImage and the NSIS installer in parallel with lint and tests, and installed-app smoke waits for the installer (29 Nov 2026).
  The AppImage is also started in GNOME on every PR that builds it, and a failure blocks the merge, like the Windows installer (4 Dec 2026, #955).
  Why: the developer asked to halve PR CI, and serial packaging kept about four minutes on both critical paths.
  Rejected: #395's cap of one added Windows runner-minute, which the duplicated setup (about 90 s) exceeds; one job per OS.
- **Mutation testing gates six high-risk desktop modules.** PR and Heavy CI fail on survivors and timeouts in the files
  under `examine_globs` (20 Nov 2026, #601; PR shards 4 Dec 2026, #862).
  Why: a curated scope keeps the gate focused on desktop state, capture, delivery and settings.
  Rejected: advisory workspace-wide sweeps, Windows runs, local runs by default.
- **Property tests only where event order is the rule.** The hold hook and runner controls across captures,
  and the Settings window (`crates/thalvi-app/ui/explore`, fast-check over clicks, keys and waits).
  Why: random controls explore capture, cancellation, settings and shutdown orders beyond the bounded models,
  and click, key and status orders in Settings beyond handwritten tests. Rejected: properties everywhere.
- **Settings exploration uses fast-check and Playwright.** `explore/settings.ts` drives Settings in headless Chromium against `?fake`,
  under a paused page clock, with a fixed seed in `gates desktop-ui` and a random one in the heavy run (18 Nov 2026).
  Why: the prototype found #454, #531 and #533–#536 on its own at about 22 actions a second, and every shrunk trace replayed 3 of 3.
  Rejected: Bombadil 0.7.10, which takes no seed and whose shrinker replayed #454 in 0 of 3 tries.
- **Fuzz targets for code that reads outside input.** `fuzz/` is a cargo-fuzz workspace of its own on a pinned nightly, one
  target per entry point (spoken commands, spoken numbers, the settings file, recognizer frames), line-based text input so
  seeds are real inputs from tests; Heavy runs each for 60 s (27 Nov 2026, #732). Why: properties check rules someone wrote down,
  not malformed input. Rejected: a member of the root workspace (nightly for `cargo lint`), `arbitrary` structs (seeds unreadable).
- **Pre-release break-it run on a rented sandbox.** `break-it cloud` runs the long stages (1,000,000 property cases, every fuzz
  target, optionally all mutants) on a Docker cloud sandbox, 16 vCPU at about $1.12/h, started by hand (27 Nov 2026, #733).
  Why: hours of fuzzing on the main PC competed with training and interactive work. Rejected: CI (no paid services), the
  main PC, a long-lived cloud machine (a TTL and a trap delete each sandbox).
- **Repeatable property cases, separate exploration.** Cargo defaults to 256 ChaCha cases with a fixed seed;
  exploratory runs override and record the seed, and failures become minimized regressions.
  Why: required checks need replayable inputs while exploration needs new ones. Rejected: fixed seeds alone.
- **Selective lint enforcement.** Vardli and Thalvi share one Rust lint set: pedantic except `missing_errors_doc` and
  `must_use_candidate`; production unwrap, expect, panic, todo and unimplemented denied; narrow reasoned expectations (16 Nov 2026).
  Why: catch mistakes without forcing artificial error paths, fragmented functions or docs that restate a signature.
  Rejected: all nursery lints, an indexing lint (#508: 200 of 218 sites are code-guaranteed; the external ones get checks at entry, #1001), lower hard complexity caps, suppression to pass a gate.
