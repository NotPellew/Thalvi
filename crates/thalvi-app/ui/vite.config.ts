import { defineConfig } from "vitest/config";
import palettes from "./palette.json" with { type: "json" };

const paletteCss = `:root {
${Object.entries(palettes).flatMap(([look, schemes]) => {
  const light: Record<string, string> | undefined = "light" in schemes ? schemes.light : undefined;
  return Object.entries(schemes.dark).map(([role, dark]) => {
    const day = light?.[role];
    const colour = day === undefined ? dark : `light-dark(${day}, ${dark})`;
    return `  --palette-${look}-${role.replaceAll("_", "-")}: ${colour};`;
  });
}).join("\n")}
}`;

export default defineConfig({
  base: "./",
  plugins: [{
    name: "settings-palette",
    transformIndexHtml: () => [{ tag: "style", children: paletteCss, injectTo: "head" }],
  }],
  build: {
    // Both webviews read `light-dark()`; lowering it breaks Neon, whose scheme comes from a variable.
    cssTarget: ["chrome123", "safari17.5"],
    rolldownOptions: { input: { settings: "settings.html" } },
  },
  test: {
    include: ["src/**/*.test.ts"],
    environment: "jsdom",
    css: { include: [/theme\.css/, /settings(?:-looks)?\.css/, /look-(?:neon|holo|gunmetal|plain)\.css/] },
  },
});
