import palettes from "../palette.json";
import { build } from "vite";
import { beforeEach, describe, expect, it } from "vitest";
import type { Look } from "./contract.ts";
import gunmetalCss from "./look-gunmetal.css?raw";
import holoCss from "./look-holo.css?raw";
import neonCss from "./look-neon.css?raw";
import plainCss from "./look-plain.css?raw";
import settingsCss from "./settings.css?raw";
import settingsLooksCss from "./settings-looks.css?raw";
import { mountSettings } from "./settings.ts";
import { SETTINGS, settle, stubBackend } from "./testing.ts";
import themeCss from "./theme.css?raw";

function pick(root: HTMLElement, selector: string): HTMLElement {
  const found = root.querySelector<HTMLElement>(selector);
  if (!found) throw new Error(`missing ${selector}`);
  return found;
}

describe("the settings window's look", () => {
  let root: HTMLElement;

  beforeEach(() => {
    document.body.innerHTML = '<div id="settings"></div>';
    root = pick(document.body, "#settings");
  });

  async function open(look: Look = "plain") {
    const stub = stubBackend({ ...SETTINGS, look });
    mountSettings(root, stub.backend);
    await settle();
    return stub;
  }

  const radio = (look: Look) => pick(root, `[data-choice="${look}"] input`) as HTMLInputElement;

  it("starts in Plain, offers the four looks in order, and wears the saved look on the Overlay & sounds page", async () => {
    const fresh = await open();
    expect(root.dataset["look"]).toBe("plain");
    expect(radio("plain").checked).toBe(true);
    expect(fresh.backend.settingsReady).toHaveBeenCalled();
    document.body.innerHTML = '<div id="settings"></div>';
    root = pick(document.body, "#settings");
    const stub = await open("gunmetal");
    expect(root.dataset["look"]).toBe("gunmetal");
    expect(Array.from(root.querySelectorAll(".lk")).map((choice) => choice.textContent)).toEqual(["Plain", "Gunmetal", "Holo", "Neon"]);
    expect(radio("gunmetal").checked).toBe(true);
    expect(stub.backend.settingsReady).toHaveBeenCalled();
    // The overlay needs the system scheme while Thalvi runs, not just at start.
    expect(stub.backend.setDark).toHaveBeenCalledWith(false);
    stub.schemeChanged(true);
    await settle();
    expect(stub.backend.setDark).toHaveBeenCalledWith(true);
  });

  it("switches at once when picked, applies it, and goes back when the app refuses it", async () => {
    const stub = await open();
    radio("holo").click();
    expect(root.dataset["look"]).toBe("holo");
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenCalledWith({ look: "holo" });
    expect(pick(root, "section[data-page=overlay] .row[data-label=look] .applied").textContent).toBe("Applied.");

    stub.backend.saveSettings.mockRejectedValueOnce("Thalvi could not apply it.");
    radio("gunmetal").click();
    expect(root.dataset["look"]).toBe("gunmetal");
    await settle();
    expect(root.dataset["look"]).toBe("holo");
    expect(radio("holo").checked).toBe(true);
    expect(pick(root, "section[data-page=overlay] .row[data-label=look] .note:not([hidden])").textContent).toBe("Thalvi could not apply it.");
  });

  it("uses the saved theme, acknowledges a new theme, and keeps it when a save is refused", async () => {
    const stub = stubBackend({ ...SETTINGS, color_scheme: "light" });
    mountSettings(root, stub.backend);
    await settle();
    const theme = root.querySelector<HTMLSelectElement>('[data-label="theme"] select');
    if (!theme) throw new Error("missing the Theme picker");
    const themeRow = pick(root, '[data-label="theme"]');
    expect(Array.from(theme.options, (option) => option.textContent)).toEqual(["System", "Light", "Dark"]);
    expect(theme.value).toBe("light");
    expect(root.dataset["colorScheme"]).toBe("light");

    theme.value = "dark";
    theme.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
    expect(stub.backend.saveSettings).toHaveBeenLastCalledWith({ color_scheme: "dark" });
    expect(root.dataset["colorScheme"]).toBe("dark");
    expect(pick(themeRow, ".applied").textContent).toBe("Applied.");

    stub.backend.saveSettings.mockRejectedValueOnce("The settings could not be saved.");
    theme.value = "system";
    theme.dispatchEvent(new Event("change", { bubbles: true }));
    await settle();
    expect(theme.value).toBe("dark");
    expect(root.dataset["colorScheme"]).toBe("dark");
    expect(pick(themeRow, ".note:not([hidden])").textContent).toBe("The settings could not be saved.");
  });

  it("puts each heading and the rows after it in one group the looks can frame", async () => {
    await open();
    // A one-row card (Apps, Scripts) carries no h2 of its own: the row's label is the card's heading.
    const headings = (page: string) =>
      Array.from(root.querySelectorAll(`section[data-page="${page}"] .grp`)).map((group) => group.querySelector("h2")?.textContent ?? group.querySelector(".row .what > :first-child")?.textContent ?? "");
    expect(headings("overlay")).toEqual(["Overlay", "Appearance", "Sounds"]);
    expect(headings("listening")).toEqual([
      "Right now",
      "Wake phrase & activation",
      "Keys",
      "Desktop control",
      "Recorded audio",
      "Capture limits",
    ]);
    expect(headings("commands")).toEqual(["Ending phrases", "Quiet before acting", "Apps", "Scripts"]);
    expect(Array.from(root.querySelectorAll('section[data-page="commands"] .grp > h2'), (node) => node.textContent)).toEqual(["Quiet before acting"]);
    expect(root.querySelectorAll(".grp > .grp, section > .row").length).toBe(0);
  });

  it("fills a slider up to its handle", async () => {
    await open();
    const slider = pick(root, 'section[data-page="listening"] input[type="range"]') as HTMLInputElement;
    expect(slider.style.getPropertyValue("--p")).toBe("0.474");
    slider.value = "1";
    slider.dispatchEvent(new Event("input", { bubbles: true }));
    expect(slider.style.getPropertyValue("--p")).toBe("1.000");
  });
});

describe("the settings stylesheets", () => {
  // Every colour and effect is a fixed custom property; a literal in a rule would bring back
  // the drift between Settings and the overlay that the shared palettes exist to remove.
  const sheets: readonly (readonly [string, string])[] = [
    ["theme.css", themeCss],
    ["settings.css", settingsCss],
    ["settings-looks.css", settingsLooksCss],
    ["look-neon.css", neonCss],
    ["look-plain.css", plainCss],
    ["look-holo.css", holoCss],
    ["look-gunmetal.css", gunmetalCss],
  ];
  const colorLiteral =
    /#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?|hwb|lab|lch|oklab|oklch|color|color-mix|light-dark|device-cmyk)\s*\(/;
  const cascading = new Set(["initial", "inherit", "unset", "revert", "revert-layer", "currentcolor"]);

  it.each(sheets)("%s has no literal colours in its declarations", (_name, css) => {
    const literalColors: string[] = [];
    const scratch = document.createElement("span").style;
    const declarations = css.replace(/\/\*[\s\S]*?\*\//g, "").matchAll(/(?<=[;{])\s*([-a-z]+)\s*:\s*([^;{}]+)/g);
    for (const [, property, expression] of declarations) {
      if (!property || !expression || property.startsWith("--")) continue;
      const names = expression.replace(/var\(--[\w-]+\)/g, "").match(/[a-z][\w-]*/gi) ?? [];
      const paints = /^(?:color|background|border|outline|filter|accent-color|caret-color|box-shadow|text-shadow)/.test(property);
      const namedColor = paints && names.some((name) => {
        if (cascading.has(name.toLowerCase())) return false;
        scratch.color = "";
        scratch.color = name;
        return scratch.color !== "";
      });
      if (namedColor || colorLiteral.test(expression)) literalColors.push(`${property}: ${expression.trim()}`);
    }
    expect(literalColors).toEqual([]);
  });

  const sharedDefinitions = new Set([
    ...Array.from(settingsLooksCss.matchAll(/(--[\w-]+):/g), (match) => match[1]),
    ...Object.entries(palettes).flatMap(([look, schemes]) =>
      Object.keys(schemes.dark).map((role) => `--palette-${look}-${role.replaceAll("_", "-")}`),
    ),
  ]);
  const used = new Set(
    [themeCss, settingsCss, settingsLooksCss]
      .flatMap((css) => Array.from(css.matchAll(/var\((--[\w-]+)/g), (match) => match[1]))
      .filter((name) => name !== "--p" && !sharedDefinitions.has(name)),
  );

  it.each([
    ["neon", neonCss],
    ["plain", plainCss],
    ["holo", holoCss],
    ["gunmetal", gunmetalCss],
  ] as const)("the %s stylesheet defines every property the rules read", (look, css) => {
    const defined = new Set(Array.from(css.matchAll(/^\s*(--[\w-]+):/gm), (match) => match[1]));
    expect(defined.size).toBeGreaterThan(0);
    for (const name of used) {
      expect(defined.has(name), `${look} has no ${String(name)}`).toBe(true);
    }
  });

  const previews = /^\s*(--(?:lk-(?:chamfer|gm-[\w-]+|holo-[\w-]+|mini-bg|mini-border|module-[\w-]+|neon-[\w-]+|plain-[\w-]+)|radius-pill)):\s*([^;]+);$/gm;
  const previewValues = (css: string) =>
    Object.fromEntries(Array.from(css.matchAll(previews), ([, name = "", value = ""]) => [name, value.trim()]));

  it.each([
    ["holo", holoCss],
    ["neon", neonCss],
    ["plain", plainCss],
  ] as const)("the %s window previews every look as the gunmetal window does", (_look, css) => {
    expect(previewValues(css)).toEqual(previewValues(gunmetalCss));
  });

  const plainValues = new Map(
    Array.from(plainCss.matchAll(/^\s*(--[\w-]+):\s*([^;]+);$/gm), ([, name = "", value = ""]) => [name, value.trim()] as const),
  );
  const lightPalette = new Map(Object.entries(palettes.plain.light));
  const darkPalette = new Map(Object.entries(palettes.plain.dark));
  const pair = (name: string): readonly [string, string] => {
    const value = plainValues.get(name);
    const role = value?.match(/^var\(--palette-plain-([\w-]+)\)$/)?.[1]?.replaceAll("-", "_");
    if (role !== undefined) {
      const light = lightPalette.get(role);
      const dark = darkPalette.get(role);
      if (light && dark) return [light, dark];
    }
    const match = value?.match(/^light-dark\(\s*(#[0-9a-fA-F]{6})\s*,\s*(#[0-9a-fA-F]{6})\s*\)$/);
    const light = match?.[1];
    const dark = match?.[2];
    if (!light || !dark) throw new Error(`${name} is not a light-dark colour`);
    return [light, dark];
  };
  const luminance = (hex: string): number => {
    const [red = 0, green = 0, blue = 0] = [1, 3, 5].map((at) => {
      const share = parseInt(hex.slice(at, at + 2), 16) / 255;
      return share <= 0.04045 ? share / 12.92 : ((share + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
  };
  const contrast = (fg: string, bg: string): number => {
    const a = luminance(fg);
    const b = luminance(bg);
    return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
  };

  it.each(["--bg", "--nav-bg", "--group-bg", "--field-bg", "--nav-current-bg", "--soft-bg"])(
    "keeps Plain's %s near neutral in both schemes",
    (name) => {
      for (const colour of pair(name)) {
        const channels = [1, 3, 5].map((at) => parseInt(colour.slice(at, at + 2), 16));
        expect(Math.max(...channels) - Math.min(...channels)).toBeLessThanOrEqual(10);
      }
    },
  );

  it.each([
    ["body text on the window", "--fg", "--bg", 4.5],
    ["body text on a card", "--fg", "--group-bg", 4.5],
    ["secondary text on the window", "--mut", "--bg", 4.5],
    ["secondary text on a card", "--mut", "--group-bg", 4.5],
    ["accent on the window", "--neon", "--bg", 3],
    ["accent on a card", "--neon", "--group-bg", 3],
    ["text on an active control", "--on-accent", "--neon", 4.5],
    ["off switch's ring on a card", "--check-ring", "--group-bg", 3],
    ["resting destructive label on its quiet fill", "--danger-text", "--soft-bg", 4.5],
  ] as const)("Plain's %s meets the contrast minimum in light and dark", (what, foreground, background, minimum) => {
    const [fgLight, fgDark] = pair(foreground);
    const [bgLight, bgDark] = pair(background);
    expect(contrast(fgLight, bgLight), `${what} light`).toBeGreaterThanOrEqual(minimum);
    expect(contrast(fgDark, bgDark), `${what} dark`).toBeGreaterThanOrEqual(minimum);
  });

  it("keeps holo and gunmetal layout sizing tokens aligned", () => {
    const varsOf = (css: string): Map<string, string> =>
      new Map(Array.from(css.matchAll(/^\s*(--[\w-]+):\s*([^;]+);$/gm), ([, name = "", value = ""]) => [name, value.trim()]));
    const px = (map: Map<string, string>, name: string): number => {
      const value = map.get(name);
      if (value === undefined || !value.endsWith("px")) throw new Error(`${name} is not px: ${String(value)}`);
      return parseFloat(value);
    };
    const holo = varsOf(holoCss);
    const gunmetal = varsOf(gunmetalCss);
    expect(Array.from(holo.keys()).sort()).toEqual(Array.from(gunmetal.keys()).sort());
    const pairedBezelPadding = [
      ["--app-bezel", "--app-pad"],
      ["--bar-bezel", "--bar-pad-top"],
      ["--group-bezel", "--group-pad-x"],
      ["--group-bezel", "--group-pad-y"],
      ["--nav-bezel", "--nav-pad-right"],
    ] as const;
    for (const [bezel, pad] of pairedBezelPadding) {
      expect(px(holo, bezel) + px(holo, pad), `${bezel} + ${pad}`).toBe(px(gunmetal, bezel) + px(gunmetal, pad));
    }
    const pairedNames = new Set<string>(pairedBezelPadding.flat());
    const paintOnly = new Set([
      "--amber", "--applied", "--arrow", "--bg", "--blue", "--button-1", "--button-2", "--button-hover-1",
      "--button-hover-2", "--button-quiet", "--button-text", "--check-knob", "--check-knob-on", "--corner-display",
      "--deep", "--edge", "--fg", "--gm-metal-1", "--gm-metal-2", "--gm-metal-3", "--gm-metal-4", "--group-clip",
      "--h3-rule", "--line", "--lk-text", "--mut", "--nav-current-text", "--nav-text", "--nav-text-hover", "--neon",
      "--ok-solid", "--on-accent", "--range-base", "--range-rule", "--rowline", "--search-text", "--surf", "--thumb",
      "--thumb-1", "--thumb-2", "--thumb-stripe", "--warn",
    ]);
    // Visual trim differences in holo (chamfered fields, angular corners/knobs, thinner range thumb); mid-size holo
    // normal layout passes still sweep rendered boxes across every breakpoint band.
    const shapeExceptions = new Set([
      "--chamfer", "--check-knob-radius", "--radius-badge", "--radius-button", "--radius-check", "--radius-input",
      "--radius-thumb", "--range-thumb-h", "--range-thumb-margin", "--range-thumb-w",
    ]);
    const isAllowedDiff = (name: string): boolean =>
      paintOnly.has(name) || shapeExceptions.has(name) || /(?:color|bg|edge|shadow|glow|dot)(?:$|-)/.test(name);
    const unexpected = Array.from(holo.keys()).filter((name) =>
      !pairedNames.has(name) && !isAllowedDiff(name) && holo.get(name) !== gunmetal.get(name),
    );
    expect(unexpected).toEqual([]);
  });

  it("uses a dark surface for the attached editor in gunmetal and holo", () => {
    const style = document.head.appendChild(document.createElement("style"));
    style.textContent = settingsCss + settingsLooksCss;
    try {
      const rules = Array.from(style.sheet?.cssRules ?? []).filter((rule): rule is CSSStyleRule => rule instanceof CSSStyleRule);
      const rule = rules.find((candidate) => candidate.selectorText === ".choices > .editor");
      expect(rule?.style.getPropertyValue("background")).toBe("var(--editor-bg)");
    } finally {
      style.remove();
    }
    for (const [look, css] of [["gunmetal", gunmetalCss], ["holo", holoCss]] as const) {
      const editorBg = /^\s*--editor-bg:\s*(#[0-9a-fA-F]{6});$/m.exec(css)?.[1];
      if (editorBg === undefined) throw new Error(`${look} --editor-bg is not a hex colour`);
      expect(luminance(editorBg), `${look} --editor-bg`).toBeLessThan(0.05);
    }
  });

  it("keeps Neon's light and dark colours in the built window", async () => {
    const output = await build({ configFile: "vite.config.ts", logLevel: "silent", build: { write: false } });
    const bundles = Array.isArray(output) ? output : [output];
    const assets = bundles.flatMap((bundle) => ("output" in bundle ? bundle.output : []));
    const html = assets
      .flatMap((file) => (file.type === "asset" && file.fileName === "settings.html" ? [String(file.source)] : []))
      .join("");
    const css = assets
      .flatMap((file) => (file.type === "asset" && file.fileName.endsWith(".css") ? [String(file.source)] : []))
      .join("");
    expect(html).toContain("--palette-neon-background: light-dark(#e8eff7, #020617);");
    expect(css).toContain("--bg:var(--palette-neon-background)");
    expect(css).not.toContain("--lightningcss-");
  }, 60_000);

  it("uses every class its stylesheet defines", () => {
    const sources = import.meta.glob<string>("./*.ts", { query: "?raw", import: "default", eager: true });
    const created = new Set<string>();
    const tokens = /\/\*[\s\S]*?\*\/|\/\/[^\n]*|"((?:\\.|[^"\\])*)"|'((?:\\.|[^'\\])*)'|`((?:\\.|[^`\\])*)`/g;
    for (const [path, source] of Object.entries(sources)) {
      const name = path.slice(2);
      if (name.endsWith(".test.ts") || name === "testing.ts" || name === "fake.ts" || name.startsWith("contract")) continue;
      for (const match of source.matchAll(tokens)) {
        const body = match[1] ?? match[2] ?? match[3];
        if (body === undefined) continue;
        for (const word of body.split(/\s+/)) created.add(word);
      }
    }
    const defined = new Set<string>();
    const css = settingsCss
      .replace(/\/\*[\s\S]*?\*\//g, "")
      .replace(/"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/g, "");
    const stack: ("at" | "rule")[] = [];
    let prelude = "";
    for (const char of css) {
      if (char === "{") {
        const text = prelude.trim();
        prelude = "";
        if (text.startsWith("@")) {
          stack.push("at");
        } else {
          for (const match of text.matchAll(/\.(-?[_a-zA-Z][\w-]*)/g)) {
            const className = match[1];
            if (className !== undefined) defined.add(className);
          }
          stack.push("rule");
        }
      } else if (char === "}") {
        prelude = "";
        stack.pop();
      } else if (stack.length === 0 || stack[stack.length - 1] === "at") {
        prelude += char;
      }
    }
    expect(Array.from(defined).filter((name) => !created.has(name)).sort()).toEqual([]);
  });
});
