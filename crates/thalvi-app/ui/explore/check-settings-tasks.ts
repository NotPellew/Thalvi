// #1014 tree test: checks explore/settings-tasks.json against an exported Settings tree.
//
//   node explore/check-settings-tasks.ts <tree.json>
//
// Fails when a tree row has no task and is not on the reviewed exception list, when a task answers a
// page/row the tree does not have, or when a lowercased goal contains its own full row label.

declare const process: {
  argv: string[];
  cwd(): string;
  exitCode: number | undefined;
};

/** Reads a JSON file through a dynamic import, so this script needs no Node type definitions. */
async function readJson(path: string | URL): Promise<unknown> {
  const url = typeof path === "string" ? (path.startsWith("/") ? new URL(`file://${path}`) : new URL(`file://${process.cwd()}/${path}`)) : path;
  return (await import(url.href, { with: { type: "json" } }) as { default: unknown }).default;
}

interface TreeRow {
  label: string;
  hints: string[];
}

interface TreeGroup {
  heading: string | null;
  rows: TreeRow[];
}

interface TreePage {
  id: string;
  title: string;
  groups: TreeGroup[];
}

interface Task {
  id: string;
  goal: string;
  page: string;
  row: string;
}

interface Exception {
  page: string;
  group: string | null;
  row: string;
  reason: string;
}

/** Reviewed rows that show state or lead to another page's setting. */
const EXCEPTIONS: readonly Exception[] = [
  { page: "listening", group: "Right now", row: "Active microphone", reason: "Status-only: names the device actually open right now; it holds no setting." },
  { page: "listening", group: "Right now", row: "Level", reason: "Status-only: live microphone level meter." },
  { page: "app", group: "About", row: "Version", reason: "Status-only: shows the installed version." },
  { page: "recognition", group: null, row: "Add a recognizer", reason: "Shortcut to Add a speech server, which has its own task." },
  { page: "providers", group: "Speech servers", row: "Choose a recognizer", reason: "Shortcut to Recognizer, which has its own task." },
  { page: "chat", group: "Style & formatting", row: "Writing model setup", reason: "Shortcut to the model setup fields, which have their own tasks." },
  { page: "chat", group: "Style & formatting", row: "Spoken symbols setup", reason: "Shortcut to Spoken punctuation & symbols, which has its own task." },
  { page: "chat", group: "Writing rules", row: "Opening phrase setup", reason: "Shortcut to Opening phrase prompts, which has its own task." },
];

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function text(value: unknown): string | null {
  return typeof value === "string" && value.trim() !== "" ? value : null;
}

function fail(message: string): never {
  throw new Error(message);
}

/** Validates the exported tree's shape once; everything after this trusts it. */
function readTree(value: unknown): TreePage[] {
  if (!Array.isArray(value)) fail("the tree is not a JSON array");
  return value.map((pageValue, pageIndex) => {
    if (!isRecord(pageValue)) fail(`tree page ${String(pageIndex)} is not an object`);
    const id = text(pageValue["id"]) ?? fail(`tree page ${String(pageIndex)} has no id`);
    const title = text(pageValue["title"]) ?? fail(`tree page ${id} has no title`);
    if (!Array.isArray(pageValue["groups"])) fail(`tree page ${id} has no groups array`);
    const groups = pageValue["groups"].map((groupValue, groupIndex) => {
      if (!isRecord(groupValue)) fail(`tree page ${id} group ${String(groupIndex)} is not an object`);
      const heading = groupValue["heading"] === null ? null : text(groupValue["heading"]) ?? fail(`tree page ${id} group ${String(groupIndex)} has an invalid heading`);
      if (!Array.isArray(groupValue["rows"])) fail(`tree page ${id} group ${String(groupIndex)} has no rows array`);
      const rows = groupValue["rows"].map((rowValue, rowIndex) => {
        if (!isRecord(rowValue)) fail(`tree page ${id} group ${String(groupIndex)} row ${String(rowIndex)} is not an object`);
        const label = text(rowValue["label"]) ?? fail(`tree page ${id} group ${String(groupIndex)} row ${String(rowIndex)} has no label`);
        const hints = rowValue["hints"];
        if (!Array.isArray(hints) || !hints.every((hint): hint is string => typeof hint === "string")) {
          fail(`tree page ${id} row ${label} has invalid hints`);
        }
        return { label, hints };
      });
      return { heading, rows };
    });
    return { id, title, groups };
  });
}

/** Validates the task file's shape once; everything after this trusts it. */
function readTasks(value: unknown): Task[] {
  if (!Array.isArray(value)) fail("settings-tasks.json is not a JSON array");
  return value.map((taskValue, index) => {
    if (!isRecord(taskValue)) fail(`task ${String(index)} is not an object`);
    const id = text(taskValue["id"]) ?? fail(`task ${String(index)} has no id`);
    const goal = text(taskValue["goal"]) ?? fail(`task ${id} has no goal`);
    const page = text(taskValue["page"]) ?? fail(`task ${id} has no page`);
    const row = text(taskValue["row"]) ?? fail(`task ${id} has no row`);
    return { id, goal, page, row };
  });
}

interface IndexedRow {
  page: string;
  group: string | null;
  label: string;
}

function keyOf(page: string, row: string): string {
  return `${page}\0${row}`;
}

async function main(): Promise<void> {
  const treePath = process.argv[2];
  if (treePath === undefined || treePath.trim() === "") fail("usage: node explore/check-settings-tasks.ts <tree.json>");
  const tree = readTree(await readJson(treePath));
  const tasks = readTasks(await readJson(new URL("./settings-tasks.json", import.meta.url)));

  const rows = new Map<string, IndexedRow>();
  for (const page of tree) {
    for (const group of page.groups) {
      for (const row of group.rows) {
        const key = keyOf(page.id, row.label);
        if (rows.has(key)) fail(`the tree lists row ${JSON.stringify(row.label)} on page ${page.id} twice`);
        rows.set(key, { page: page.id, group: group.heading, label: row.label });
      }
    }
  }

  const errors: string[] = [];
  const covered = new Set<string>();
  const ids = new Set<string>();
  for (const task of tasks) {
    if (ids.has(task.id)) errors.push(`duplicate task id ${JSON.stringify(task.id)}`);
    ids.add(task.id);
    const key = keyOf(task.page, task.row);
    const row = rows.get(key);
    if (row === undefined) {
      errors.push(`task ${task.id} answers ${task.page} / ${JSON.stringify(task.row)}, which the tree does not have`);
      continue;
    }
    covered.add(key);
    if (task.goal.toLowerCase().includes(task.row.toLowerCase())) {
      errors.push(`task ${task.id} goal contains its own row label ${JSON.stringify(task.row)}`);
    }
  }

  const excepted = new Set<string>();
  for (const exception of EXCEPTIONS) {
    const key = keyOf(exception.page, exception.row);
    const row = rows.get(key);
    if (row === undefined) {
      errors.push(`exception answers ${exception.page} / ${JSON.stringify(exception.row)}, which the tree does not have`);
      continue;
    }
    if (row.group !== exception.group) {
      errors.push(`exception for ${exception.page} / ${JSON.stringify(exception.row)} names group ${JSON.stringify(exception.group)}, but the tree has ${JSON.stringify(row.group)}`);
    }
    if (excepted.has(key)) errors.push(`row ${exception.page} / ${JSON.stringify(exception.row)} is excepted more than once`);
    excepted.add(key);
    if (covered.has(key)) errors.push(`row ${exception.page} / ${JSON.stringify(exception.row)} has both a task and an exception`);
  }

  for (const [key, row] of rows) {
    if (!covered.has(key) && !excepted.has(key)) {
      errors.push(`no task for ${row.page} / ${JSON.stringify(row.group)} / ${JSON.stringify(row.label)}`);
    }
  }

  if (errors.length > 0) {
    for (const error of errors) console.error(error);
    fail(`${String(errors.length)} problem${errors.length === 1 ? "" : "s"}`);
  }
  console.log(`${String(tasks.length)} tasks and ${String(EXCEPTIONS.length)} reviewed exceptions cover all ${String(rows.size)} tree rows`);
}

main().catch((error: unknown) => {
  console.error(error instanceof Error ? error.message : String(error));
  process.exitCode = 1;
});
