// Prints the rendered fake Settings tree and optionally screenshots each entire page.

import { createServer } from "vite";
import { chromium, type Page } from "playwright-core";

declare const process: { argv: string[] };

const VIEWPORT = { width: 1000, height: 900 };
const PINNED_TIME = new Date("2026-11-17T12:00:00Z");
const QUERY = "fake&at=0";

async function screenshot(page: Page, path: string): Promise<void> {
  const overflow = await page.locator("main .pages").evaluate((node) => node.scrollHeight - node.clientHeight);
  await page.setViewportSize({ ...VIEWPORT, height: VIEWPORT.height + overflow });
  await page.screenshot({ path, animations: "disabled" });
  await page.setViewportSize(VIEWPORT);
}

const shotsDir = process.argv[2];
if (shotsDir === "") throw new Error("The screenshot directory must not be empty");
const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, logLevel: "silent" });
try {
  await server.listen();
  const base = server.resolvedUrls?.local[0];
  if (base === undefined) throw new Error("Settings dev server has no local URL");
  const browser = await chromium.launch();
  try {
    const page = await browser.newPage({ viewport: VIEWPORT, locale: "en-US", timezoneId: "UTC" });
    await page.clock.setFixedTime(PINNED_TIME);
    await page.goto(`${base}settings.html?${QUERY}`);
    const nav = page.getByRole("navigation", { name: "Settings pages" });
    const buttons = nav.getByRole("button");
    await buttons.first().waitFor();
    await page.evaluate(() => document.fonts.ready.then(() => undefined));
    const tree = [];
    for (const button of await buttons.all()) {
      const title = (await button.innerText()).trim();
      const id = await button.getAttribute("data-page");
      if (id === null) throw new Error(`The Settings page "${title}" has no id`);
      await button.click();
      const region = page.getByRole("region", { name: title, exact: true });
      const groups = await region.evaluate((section) => {
        for (const details of section.querySelectorAll("details")) details.open = true;
        return Array.from(section.querySelectorAll(":scope > .grp"), (group) => ({
          heading: group.querySelector<HTMLElement>(":scope > h4[data-group]")?.innerText.trim() ?? null,
          rows: Array.from(group.querySelectorAll<HTMLElement>(".row, .add-recognizer > button, .settings-jump > button"))
            .filter((row) => row.checkVisibility() && row.closest(".editor") === null)
            .map((row) => {
              const labelNode = row instanceof HTMLButtonElement
                ? row
                : row.querySelector<HTMLElement>(":scope > .what > :is(label, span)");
              const label = labelNode?.innerText.trim();
              if (!label) throw new Error("A rendered Settings row has no label");
              const hints = Array.from(row.querySelectorAll<HTMLElement>(":scope > .what > small"))
                .filter((hint) => hint.checkVisibility())
                .map((hint) => hint.innerText.trim())
                .filter(Boolean);
              return { label, hints };
            }),
        }));
      });
      tree.push({ id, title, groups });
      if (shotsDir !== undefined) await screenshot(page, `${shotsDir}/${id}.png`);
    }
    console.log(JSON.stringify(tree, null, 2));
  } finally {
    await browser.close();
  }
} finally {
  await server.close();
}
