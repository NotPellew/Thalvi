---
name: settings-findability
description: Measure where first-time users look for Settings rows with a blind, two-stage tree test of the rendered Settings.
---

# Settings findability

Run outside CI. Use the same task goals for the baseline and redesign so the
scores can be compared. Update page and row answer keys when labels move or
change. Add or remove a task when its setting is added or removed. Keep the
wording in the user's language and omit the row label and distinctive words.

1. Record the commit of the Settings UI being measured. From
   `crates/thalvi-app/ui`, run the following with a scratch directory outside
   the repository. Install the UI dependencies with `npm ci` and use the same
   Playwright Chromium as the Settings explorations.

   ```sh
   study_scratch=$(mktemp -d "${TMPDIR:-/var/tmp}/thalvi-settings.XXXXXX")
   node explore/settings-tree.ts > "$study_scratch/tree.json"
   node explore/check-settings-tasks.ts "$study_scratch/tree.json"
   python3 explore/settings-findability.py prepare "$study_scratch/run" \
     --tree "$study_scratch/tree.json" --tasks explore/settings-tasks.json \
     --commit "$(git rev-parse HEAD)" --models "Model A" "Model B" --seed 1014
   ```

   To measure a revision predating the skill, copy the study files into an
   isolated checkout or extraction of that revision and record the measured
   UI revision. For a 10-task dry run, add `--limit 10` and use a separate run
   directory. Save the seed with the report.

2. Use two model makers when available. Otherwise, use two independent
   contexts of the same model. Each seat in each batch of at most 10 tasks
   starts in a fresh context without repository history or the answer key.
   Paste only that seat's `a-pages.prompt` or `b-pages.prompt`, keeping its
   shuffled order. Preserve the judge's reply verbatim as JSON in the matching
   `a-pages.json` or `b-pages.json` in the same batch directory. Do not share
   the other seat's prompt or picks. Ask the same judge to correct malformed
   JSON with the original options and without revealing any answers.

3. For each seat, generate that judge's second prompt from their recorded
   page picks. Send the contents to the same judge in the same context. The
   prompt contains only the pages that judge picked, including any wrong
   picks. Save the reply as `a-rows.json` or `b-rows.json` beside the page picks.

   ```sh
   python3 explore/settings-findability.py rows "$study_scratch/run" batch-01 a
   ```

4. Once every batch has both judges' page and row picks, score the run.

   ```sh
   python3 explore/settings-findability.py report "$study_scratch/run"
   ```

   Read `report.md` in the run directory. Publish the overall and per-page
   scores and misses on the issue or PR that requested the run. Keep the raw
   picks and report in the run's scratch folder. Each page's denominator
   counts both judges' attempts on tasks assigned to that page. Record beside
   any comparison when the model pair or task set differs.
