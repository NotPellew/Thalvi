// Compare the rendered Settings colours with the colours the overlay consumes.
import { createServer } from "vite";
import { chromium, webkit, type Browser, type Page } from "playwright-core";
import palettes from "../palette.json" with { type: "json" };

const tokens = [
  ["background", "--bg"],
  ["surface", "--surf"],
  ["raised", "--deep"],
  ["text", "--fg"],
  ["muted", "--mut"],
  ["border", "--line"],
  ["accent", "--neon"],
  ["on_accent", "--on-accent"],
  ["secondary", "--blue"],
  ["pending", "--amber"],
  ["failed", "--warn"],
] as const;

/** In Plain, a confirm button's label stays legible on its own fill, at rest and under the pointer (WCAG AA, 4.5:1). */
async function checkConfirmLegible(page: Page): Promise<string[]> {
  const region = page.getByRole("region", { name: "History & privacy", exact: true });
  await page.getByRole("navigation", { name: "Settings pages" }).getByRole("button", { name: "History & privacy", exact: true }).click();
  await region.waitFor();
  await region.getByRole("button", { name: "Clear history", exact: true }).click();
  const yes = region.getByRole("button", { name: "Yes, clear history", exact: true });
  const problems: string[] = [];
  for (const state of ["at rest", "hovered"] as const) {
    if (state === "hovered") await yes.hover();
    else await page.mouse.move(0, 0);
    const ratio = await yes.evaluate((node) => {
      const canvas = document.createElement("canvas");
      canvas.width = canvas.height = 1;
      const paint = canvas.getContext("2d", { willReadFrequently: true });
      if (paint === null) throw new Error("no 2D canvas");
      const luminance = (colour: string): number => {
        paint.clearRect(0, 0, 1, 1);
        paint.fillStyle = colour;
        paint.fillRect(0, 0, 1, 1);
        return Array.from(paint.getImageData(0, 0, 1, 1).data.slice(0, 3), (byte) => byte / 255)
          .map((channel) => channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4)
          .reduce((sum, channel, index) => sum + channel * ([0.2126, 0.7152, 0.0722][index] ?? 0), 0);
      };
      const style = getComputedStyle(node);
      const [light, dark] = [luminance(style.color), luminance(style.backgroundColor)].sort((a, b) => b - a);
      return ((light ?? 0) + 0.05) / ((dark ?? 0) + 0.05);
    });
    if (ratio < 4.5) problems.push(`"Yes, clear history" ${state} has a ${ratio.toFixed(2)}:1 label on its fill`);
  }
  await region.getByRole("button", { name: "Keep history", exact: true }).click();
  return problems;
}

async function checkPlainConfirm(browser: Browser, engine: string, base: string): Promise<string[]> {
  const problems: string[] = [];
  for (const theme of ["light", "dark"] as const) {
    const page = await browser.newPage({ colorScheme: theme });
    try {
      await page.goto(`${base}settings.html?fake&look=plain`);
      await page.getByRole("searchbox").waitFor();
      const confirmProblems = await checkConfirmLegible(page);
      problems.push(...confirmProblems.map((problem) => `${engine} plain ${theme} ${problem}`));
    } finally {
      await page.close();
    }
  }
  return problems;
}

const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, logLevel: "silent" });
try {
  await server.listen();
  const base = server.resolvedUrls?.local[0];
  if (base === undefined) throw new Error("Settings dev server has no local URL");
  const [chromiumBrowser, webkitBrowser] = await Promise.all([chromium.launch(), webkit.launch()]);
  try {
    const runChromium = async (): Promise<string[]> => {
      const found: string[] = [];
      for (const [look, schemes] of Object.entries(palettes)) {
        for (const theme of ["light", "dark"] as const) {
          const palette = theme === "light" && "light" in schemes ? schemes.light : schemes.dark;
          const page = await chromiumBrowser.newPage({ colorScheme: theme });
          try {
            await page.goto(`${base}settings.html?fake&look=${look}`);
            await page.getByRole("searchbox").waitFor();
            const differences = await page.locator(`#settings[data-look="${look}"]`).evaluate((root, { values, aliases }) => {
              const probe = document.createElement("span");
              root.append(probe);
              const properties = getComputedStyle(root);
              const compare = (token: string, value: string): string[] => {
                probe.style.color = value;
                const expected = getComputedStyle(probe).color;
                probe.style.color = `var(${token})`;
                const actual = getComputedStyle(probe).color;
                return properties.getPropertyValue(token).trim() && actual === expected
                  ? []
                  : [`${token}: Settings ${actual}, overlay ${expected}`];
              };
              const differences = aliases.flatMap(([role, token]) => compare(token, values[role]));
              probe.remove();
              return differences;
            }, { values: palette, aliases: tokens });
            found.push(...differences.map((difference) => `chromium ${look} ${theme} ${difference}`));
            if (look === "plain") {
              const confirmProblems = await checkConfirmLegible(page);
              found.push(...confirmProblems.map((problem) => `chromium ${look} ${theme} ${problem}`));
            }
          } finally {
            await page.close();
          }
        }
      }
      return found;
    };
    const [chromiumProblems, webkitProblems] = await Promise.all([
      runChromium(),
      checkPlainConfirm(webkitBrowser, "webkit", base),
    ]);
    const mismatches = [...chromiumProblems, ...webkitProblems];
    if (mismatches.length) throw new Error(mismatches.join("\n"));
    console.log("Settings and overlay colours agree in all four looks and both schemes (Chromium), and Plain confirm contrast passes in Chromium and WebKit.");
  } finally {
    await Promise.all([chromiumBrowser.close(), webkitBrowser.close()]);
  }
} finally {
  await server.close();
}
