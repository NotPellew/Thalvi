"""Prepare and score a blind, two-stage Settings tree test."""

import argparse
import json
import random
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path


SEATS = ("a", "b")
BATCH_SIZE = 10


def read_json(path):
    def unique_keys(pairs):
        value = dict(pairs)
        if len(value) != len(pairs):
            raise ValueError(f"{path.name} contains duplicate JSON keys")
        return value

    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=unique_keys)


def write_json(path, data):
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def write_prompt(path, instructions, data):
    path.write_text(
        instructions + "\n\n" + json.dumps(data, ensure_ascii=False, indent=2) + "\n",
        encoding="utf-8",
    )


def prepare(args):
    tree = read_json(args.tree)
    tasks = read_json(args.tasks)
    rng = random.Random(args.seed)
    rng.shuffle(tasks)
    tasks = tasks[:args.limit]
    if not tasks:
        raise ValueError("the task selection is empty")
    args.run.mkdir(parents=True, exist_ok=False)
    batches = []
    for start in range(0, len(tasks), BATCH_SIZE):
        batch = f"batch-{len(batches) + 1:02}"
        directory = args.run / batch
        directory.mkdir()
        orders = {}
        for seat in SEATS:
            order = tasks[start:start + BATCH_SIZE]
            rng.shuffle(order)
            orders[seat] = order
            write_prompt(
                directory / f"{seat}-pages.prompt",
                "You're opening a dictation app's Settings for the first time. "
                "For each goal, choose the one sidebar page you would open first. "
                "Use only the information below. Do not look anything up, call tools, "
                "or open files. Return only a JSON object mapping each task number "
                "(as a string) to its chosen page number (as an integer).",
                {
                    "pages": dict(enumerate((page["title"] for page in tree), 1)),
                    "tasks": dict(enumerate((task["goal"] for task in order), 1)),
                },
            )
        batches.append({"name": batch, "orders": orders})
    write_json(args.run / "study.json", {
        "commit": args.commit,
        "date": datetime.now(timezone.utc).date().isoformat(),
        "models": dict(zip(SEATS, args.models, strict=True)),
        "seed": args.seed,
        "tree": tree,
        "tasks": tasks,
        "batches": batches,
    })


def read_picks(path, limits):
    picks = read_json(path)
    keys = [str(number) for number in range(1, len(limits) + 1)]
    if not isinstance(picks, dict) or picks.keys() != set(keys):
        raise ValueError(f"{path.name} must contain exactly task numbers 1 through {len(limits)}")
    choices = []
    for key, limit in zip(keys, limits, strict=True):
        choice = picks[key]
        if type(choice) is not int or not (1 <= choice <= limit or (limit == 0 and choice == 0)):
            expected = f"1 through {limit}" if limit else "0 for the empty page"
            raise ValueError(f"{path.name} task {key} must choose {expected}")
        choices.append(choice)
    return choices


def chosen_pages(tree, order, path):
    return [tree[pick - 1] for pick in read_picks(path, [len(tree)] * len(order))]


def page_rows(page):
    return [row for group in page["groups"] for row in group["rows"]]


def row_options(page):
    groups = []
    next_number = 1
    for group in page["groups"]:
        rows = []
        for row in group["rows"]:
            rows.append({"number": next_number, "label": row["label"], "hints": row["hints"]})
            next_number += 1
        groups.append({"heading": group["heading"], "rows": rows})
    return groups


def rows(args):
    study = read_json(args.run / "study.json")
    batch = next((item for item in study["batches"] if item["name"] == args.batch), None)
    if batch is None:
        raise ValueError(f"unknown batch {args.batch}")
    directory = args.run / args.batch
    order = batch["orders"][args.seat]
    pages = chosen_pages(study["tree"], order, directory / f"{args.seat}-pages.json")
    write_prompt(
        directory / f"{args.seat}-rows.prompt",
        "Continue the same Settings tasks. For each task, choose the one row you would "
        "try first on the page you already chose. Use only its listed rows. If none "
        "looks right, pick the closest. Use 0 only for a page with no rows. Do not "
        "look anything up, call tools, or open files. Return only a JSON object "
        "mapping each task number (as a string) to its chosen row number (as an integer).",
        {
            "pages": {page["title"]: row_options(page) for page in study["tree"] if page in pages},
            "tasks": {
                number: {"goal": task["goal"], "page": page["title"]}
                for number, (task, page) in enumerate(zip(order, pages, strict=True), 1)
            },
        },
    )


def share(correct, attempted):
    return f"{correct}/{attempted} ({correct / attempted:.1%})"


def table_text(value):
    return value.replace("|", "\\|").replace("\n", " ")


def report(args):
    study = read_json(args.run / "study.json")
    results = {task["id"]: {} for task in study["tasks"]}
    titles = {page["id"]: page["title"] for page in study["tree"]}
    for batch in study["batches"]:
        directory = args.run / batch["name"]
        for seat in SEATS:
            order = batch["orders"][seat]
            pages = chosen_pages(study["tree"], order, directory / f"{seat}-pages.json")
            choices = read_picks(
                directory / f"{seat}-rows.json", [len(page_rows(page)) for page in pages],
            )
            for task, page, choice in zip(order, pages, choices, strict=True):
                label = page_rows(page)[choice - 1]["label"] if choice else None
                right_page = page["id"] == task["page"]
                results[task["id"]][seat] = {
                    "page": page["title"],
                    "row": label,
                    "right_page": right_page,
                    "found": right_page and label == task["row"],
                }

    models = study["models"]
    lines = [
        "# Settings findability",
        "",
        f"Date {study['date']} (UTC), Settings commit `{study['commit']}`, shuffle seed `{study['seed']}`.",
        f"Judge A used {models['a']}. Judge B used {models['b']}. "
        "Each batch started in a fresh context for each judge.",
        "",
        "Found first time means the judge picked both the expected page and the expected row. "
        "The denominator counts both judges' attempts.",
        "",
        "| Expected page | Found first time |",
        "| --- | --- |",
    ]
    attempted = Counter()
    found = Counter()
    misses = {}
    detail = []
    for task in study["tasks"]:
        page = task["page"]
        verdicts = results[task["id"]]
        attempted[page] += len(SEATS)
        hits = sum(verdict["found"] for verdict in verdicts.values())
        found[page] += hits
        misses[task["id"]] = len(SEATS) - hits
        cells = [task["goal"], f"{titles[page]} → {task['row']}"]
        for seat in SEATS:
            pick = verdicts[seat]
            outcome = "found" if pick["found"] else ("wrong row" if pick["right_page"] else "wrong page")
            cells.append(f"{pick['page']} → {pick['row'] or '—'} ({outcome})")
        detail.append("| " + " | ".join(table_text(cell) for cell in cells) + " |")

    for page, title in titles.items():
        score = share(found[page], attempted[page]) if attempted[page] else "No tasks in this run"
        lines.append(f"| {table_text(title)} | {score} |")
    lines.append(f"| **Overall** | **{share(found.total(), attempted.total())}** |")

    lines.extend(["", "## Most-missed tasks", ""])
    ranked = sorted(study["tasks"], key=lambda task: -misses[task["id"]])[:5]
    for task in ranked:
        missed = misses[task["id"]]
        if missed:
            lines.append(f"- {task['goal']} — {missed}/{len(SEATS)} missed ({titles[task['page']]} → {task['row']}).")
    if not any(misses.values()):
        lines.append("All tasks were found by both judges.")

    lines.extend([
        "", "## All picks", "",
        "| Goal | Expected page and row | Judge A | Judge B |",
        "| --- | --- | --- | --- |",
        *detail,
    ])
    (args.run / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    setup = commands.add_parser("prepare")
    setup.add_argument("run", type=Path)
    setup.add_argument("--tree", required=True, type=Path)
    setup.add_argument("--tasks", required=True, type=Path)
    setup.add_argument("--commit", required=True)
    setup.add_argument("--models", nargs=2, required=True, metavar=("A", "B"))
    setup.add_argument("--seed", required=True, type=int)
    setup.add_argument("--limit", type=int)
    setup.set_defaults(action=prepare)
    row_prompts = commands.add_parser("rows")
    row_prompts.add_argument("run", type=Path)
    row_prompts.add_argument("batch")
    row_prompts.add_argument("seat", choices=SEATS)
    row_prompts.set_defaults(action=rows)
    scoring = commands.add_parser("report")
    scoring.add_argument("run", type=Path)
    scoring.set_defaults(action=report)

    args = parser.parse_args()
    if args.command == "prepare" and args.limit is not None and args.limit < 1:
        parser.error("--limit must be positive")
    try:
        args.action(args)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(1, f"{error}\n")


if __name__ == "__main__":
    main()
