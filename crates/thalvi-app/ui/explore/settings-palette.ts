// Compare the rendered Settings colours with the colours the overlay consumes.
import { createServer } from "vite";
import { chromium } from "playwright-core";
import palettes from "../palette.json" with { type: "json" };

const tokens = [
  ["background", "--bg"],
  ["surface", "--surf"],
  ["text", "--fg"],
  ["muted", "--mut"],
  ["border", "--line"],
  ["accent", "--neon"],
  ["on_accent", "--on-accent"],
  ["secondary", "--blue"],
  ["pending", "--amber"],
  ["failed", "--warn"],
] as const;

const server = await createServer({ server: { host: "127.0.0.1", port: 0 }, logLevel: "silent" });
try {
  await server.listen();
  const base = server.resolvedUrls?.local[0];
  if (base === undefined) throw new Error("Settings dev server has no local URL");
  const browser = await chromium.launch();
  const mismatches: string[] = [];
  try {
    for (const [look, schemes] of Object.entries(palettes)) {
      for (const theme of ["light", "dark"] as const) {
        const palette = theme === "light" && "light" in schemes ? schemes.light : schemes.dark;
        const page = await browser.newPage({ colorScheme: theme });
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
          mismatches.push(...differences.map((difference) => `${look} ${theme} ${difference}`));
        } finally {
          await page.close();
        }
      }
    }
  } finally {
    await browser.close();
  }
  if (mismatches.length) throw new Error(mismatches.join("\n"));
  console.log("Settings and overlay colours agree in all four looks and both schemes.");
} finally {
  await server.close();
}
