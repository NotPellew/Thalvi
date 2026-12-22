// Geometry checks shared by the CI sweep and the manual Settings verifier.

interface Box {
  x: number;
  y: number;
  w: number;
  h: number;
}

interface MeasuredBox extends Box {
  label: string;
  /** Its place among the measured controls; a field whose value outgrows it carries it as `data-overflowing-value`. */
  index: number;
  visible: boolean;
  unoccluded: boolean;
  problems: string[];
}

interface LayoutReport {
  boxes: MeasuredBox[];
  overflow: string[];
}

export function measureSettingsBoxes(elements: Element[], onlyVisible = false): LayoutReport {
  const tolerance = 0.5;
  const visible = (element: Element): boolean => {
    const closed = element.closest("details:not([open])");
    const { width, height } = element.getBoundingClientRect();
    return width > 0 && height > 0 && element.closest("[inert]") === null && element.checkVisibility({ visibilityProperty: true }) &&
      (closed === null || closed.querySelector(":scope > summary")?.contains(element) === true);
  };
  const labelsOf = (element: Element) => element instanceof HTMLInputElement || element instanceof HTMLSelectElement ||
    element instanceof HTMLTextAreaElement || element instanceof HTMLButtonElement ? element.labels : null;
  const labelOf = (element: Element): string => {
    const referenced = element.getAttribute("aria-labelledby")?.split(/\s+/)
      .map((id) => document.getElementById(id)?.textContent).join(" ").trim();
    const label = element.getAttribute("aria-label") ?? (referenced || labelsOf(element)?.[0]?.textContent) ??
      (element.matches("input, select, textarea") ? element.getAttribute("placeholder") : element.textContent);
    const tag = element.tagName.toLowerCase();
    return label?.trim() ? `${tag} ${label.trim().replace(/\s+/g, " ")}` : tag;
  };
  const rect = (element: Element): Box => {
    const { x, y, width, height } = element.getBoundingClientRect();
    return { x, y, w: width, h: height };
  };
  const selected = onlyVisible ? elements.filter(visible) : elements;
  const styleCache = new Map<Element, CSSStyleDeclaration>();
  const styleOf = (element: Element): CSSStyleDeclaration => {
    let cached = styleCache.get(element);
    if (cached === undefined) {
      cached = getComputedStyle(element);
      styleCache.set(element, cached);
    }
    return cached;
  };
  const scrollerSet = new Set<Element>([document.documentElement]);
  const visited = new Set<Element>();
  for (const element of selected) {
    for (let parent: Element | null = element; parent !== null && !visited.has(parent); parent = parent.parentElement) {
      visited.add(parent);
      if (parent.scrollLeft !== 0 || styleOf(parent).overflowX !== "visible") scrollerSet.add(parent);
    }
  }
  const scrollers = Array.from(scrollerSet);
  const resetHorizontal = (): void => {
    for (const element of scrollers) if (element.scrollLeft !== 0) element.scrollLeft = 0;
  };
  interface ClipNode {
    parent: Element;
    overflowX: string;
    overflowY: string;
  }
  const clipChainCache = new Map<Element, ClipNode[]>();
  const selfAndAncestorsClip = (element: Element): ClipNode[] => {
    const cached = clipChainCache.get(element);
    if (cached !== undefined) return cached;
    const above = element.parentElement === null ? [] : selfAndAncestorsClip(element.parentElement);
    const { overflowX, overflowY } = styleOf(element);
    const result = overflowX === "visible" && overflowY === "visible"
      ? above
      : [{ parent: element, overflowX, overflowY }, ...above];
    clipChainCache.set(element, result);
    return result;
  };
  const clipsOf = (
    element: Element,
    rectCache?: Map<Element, { left: number; top: number; right: number; bottom: number }>,
  ) => {
    const nodes = element.parentElement === null ? [] : selfAndAncestorsClip(element.parentElement);
    return nodes.map(({ parent, overflowX, overflowY }) => {
      let boxRect = rectCache?.get(parent);
      if (boxRect === undefined) {
        const { x, y } = parent.getBoundingClientRect();
        const left = x + parent.clientLeft;
        const top = y + parent.clientTop;
        boxRect = { left, top, right: left + parent.clientWidth, bottom: top + parent.clientHeight };
        rectCache?.set(parent, boxRect);
      }
      return { parent, overflowX, overflowY, ...boxRect };
    });
  };
  // Keep offscreen siblings comparable, while clipping what could overlap from a different scrollport.
  const bounds = (box: Box, clips: ReturnType<typeof clipsOf>, other?: Element, reachableByScroll = false) => {
    let { x: left, y: top } = box;
    let right = left + box.w;
    let bottom = top + box.h;
    for (const clip of clips) {
      if (other !== undefined && clip.parent.contains(other)) continue;
      if (clip.overflowX !== "visible" && !(reachableByScroll && (clip.overflowX === "auto" || clip.overflowX === "scroll"))) {
        left = Math.max(left, clip.left);
        right = Math.min(right, clip.right);
      }
      if (clip.overflowY !== "visible" && !(reachableByScroll && (clip.overflowY === "auto" || clip.overflowY === "scroll"))) {
        top = Math.max(top, clip.top);
        bottom = Math.min(bottom, clip.bottom);
      }
    }
    return { left, top, right, bottom };
  };
  // Rule: a control's painted text fits its usable content box (border box less borders and padding, and less the
  // native picker arrow), wrapping where it is allowed to; text that is cut off must say so and offer its full text.
  const px = (value: string): number => parseFloat(value) || 0;
  const contentBox = (element: Element, style: CSSStyleDeclaration) => {
    const { left, top, right, bottom } = element.getBoundingClientRect();
    return {
      left: left + px(style.borderLeftWidth) + px(style.paddingLeft),
      right: right - px(style.borderRightWidth) - px(style.paddingRight),
      top: top + px(style.borderTopWidth) + px(style.paddingTop),
      bottom: bottom - px(style.borderBottomWidth) - px(style.paddingBottom),
    };
  };
  const mirrorState: { span: HTMLSpanElement | null } = { span: null };
  const mirror = (style: CSSStyleDeclaration, text: string): number => {
    if (mirrorState.span === null) {
      mirrorState.span = document.body.appendChild(document.createElement("span"));
      mirrorState.span.style.cssText = "position:fixed;left:0;top:0;visibility:hidden;white-space:pre;padding:0;border:0;contain:layout style";
    }
    for (const property of ["font-family", "font-size", "font-weight", "font-style", "font-stretch", "letter-spacing", "word-spacing", "text-transform", "font-variant-numeric", "font-feature-settings"]) {
      mirrorState.span.style.setProperty(property, style.getPropertyValue(property));
    }
    mirrorState.span.textContent = text;
    return mirrorState.span.getBoundingClientRect().width;
  };
  // A picker's needed width in its own engine: the same picker holding only the chosen option, at its natural width.
  const pickerNeeds = (select: HTMLSelectElement): number => {
    const clone = select.cloneNode(false) as HTMLSelectElement;
    const option = select.selectedOptions[0];
    if (option !== undefined) clone.append(option.cloneNode(true));
    clone.style.cssText = `${select.style.cssText};position:fixed;left:0;top:0;visibility:hidden;width:auto;min-width:0;max-width:none;flex:none`;
    select.parentElement?.append(clone);
    const width = clone.getBoundingClientRect().width;
    clone.remove();
    return width;
  };
  const textOf = (element: Element): Text[] => {
    const walker = document.createTreeWalker(element, NodeFilter.SHOW_TEXT);
    const nodes: Text[] = [];
    for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
      const parent = node.parentElement;
      if (node.textContent?.trim() === "" || parent === null) continue;
      // Text kept for assistive technology only, or inside a nested control that the sweep measures on its own.
      if (parent !== element && parent.closest("input, select, textarea, button, [hidden]") !== null && !element.contains(parent.closest("input, select, textarea, button, [hidden]"))) continue;
      if (parent.closest("select, textarea") !== null || !parent.checkVisibility({ visibilityProperty: true })) continue;
      if (styleOf(parent).clipPath.startsWith("inset(50%")) continue;
      nodes.push(node as Text);
    }
    return nodes;
  };
  const sharedRange = document.createRange();
  const textFit = (element: Element): string[] => {
    const style = styleOf(element);
    const box = contentBox(element, style);
    const room = box.right - box.left;
    if (element instanceof HTMLTextAreaElement) return [];
    if (element instanceof HTMLInputElement) {
      if (!["text", "search", "url", "email", "number", "tel"].includes(element.type)) return [];
      const shown = element.value === "" ? element.placeholder : element.value;
      if (shown === "") return [];
      // A number field's spin buttons sit inside its content box.
      const spin = element.type === "number" && style.appearance !== "textfield" ? 16 : 0;
      const needs = mirror(style, shown);
      const what = element.value === "" ? "placeholder" : "value";
      if (needs <= room - spin + 1) return [];
      // A typed value longer than any field: the caller decides whether the keyboard reaches all of it.
      if (what === "value") element.setAttribute("data-overflowing-value", "");
      return [`${what} "${shown.slice(0, 60)}" needs ${needs.toFixed(1)} px, has ${(room - spin).toFixed(1)} px`];
    }
    if (element instanceof HTMLSelectElement) {
      const needs = pickerNeeds(element);
      const has = element.getBoundingClientRect().width;
      if (needs <= has + 1) return [];
      // A chosen option longer than any picker: the caller decides whether its full text is still exposed.
      element.setAttribute("data-overflowing-value", "");
      return [`picker "${element.selectedOptions[0]?.textContent ?? ""}" needs ${needs.toFixed(1)} px, has ${has.toFixed(1)} px`];
    }
    if (style.display === "contents") return [];
    const problems: string[] = [];
    const inline = style.display === "inline";
    const ellipsis = style.textOverflow === "ellipsis" && element.scrollWidth > element.clientWidth + 1;
    if (ellipsis) {
      const full = element.textContent.trim().replace(/\s+/g, " ");
      const named = [element.getAttribute("title"), element.getAttribute("aria-label"), element.getAttribute("aria-description")]
        .some((value) => value?.trim().replace(/\s+/g, " ") === full);
      if (!named) problems.push(`text is cut off with an ellipsis and has no title or accessible name with its full text "${full.slice(0, 60)}"`);
      return problems;
    }
    const limit = inline ? element.getBoundingClientRect() : box;
    const scrolls = (axis: string): boolean => axis === "auto" || axis === "scroll";
    const clipBounds = (element.parentElement === null ? [] : selfAndAncestorsClip(element.parentElement))
      .filter(({ parent, overflowX, overflowY }) =>
        parent !== document.body && parent !== document.documentElement &&
        (overflowX === "hidden" || overflowX === "clip" || overflowY === "hidden" || overflowY === "clip"))
      .map(({ parent, overflowX, overflowY }) => ({
        parent,
        clipsX: overflowX === "hidden" || overflowX === "clip",
        clipsY: overflowY === "hidden" || overflowY === "clip",
        bounds: parent.getBoundingClientRect(),
      }));
    for (const node of textOf(element)) {
      const raw = node.data;
      const trimmedStart = raw.search(/\S/);
      if (trimmedStart === -1) continue;
      const trimmedEnd = raw.trimEnd().length;
      sharedRange.setStart(node, trimmedStart);
      sharedRange.setEnd(node, trimmedEnd);
      let needsWordCheck = false;
      for (const rectBox of sharedRange.getClientRects()) {
        if (rectBox.width === 0) continue;
        const outside = Math.max(limit.left - rectBox.left, rectBox.right - limit.right);
        const above = Math.max(limit.top - rectBox.top, rectBox.bottom - limit.bottom);
        if (outside > 1 || above > 1) {
          needsWordCheck = true;
          break;
        }
        for (const clip of clipBounds) {
          if ((clip.clipsX && (rectBox.left < clip.bounds.left - 1 || rectBox.right > clip.bounds.right + 1)) ||
              (clip.clipsY && (rectBox.top < clip.bounds.top - 1 || rectBox.bottom > clip.bounds.bottom + 1))) {
            needsWordCheck = true;
            break;
          }
        }
        if (needsWordCheck) break;
      }
      if (!needsWordCheck) continue;
      // Painted text only: spaces that hang past a line's end under `pre-wrap` are not drawn.
      const lines = Array.from(raw.matchAll(/\S+/g)).flatMap((word) => {
        sharedRange.setStart(node, word.index);
        sharedRange.setEnd(node, word.index + word[0].length);
        return Array.from(sharedRange.getClientRects());
      });
      for (const line of lines) {
        if (line.width === 0) continue;
        const outside = Math.max(limit.left - line.left, line.right - limit.right);
        const above = Math.max(limit.top - line.top, line.bottom - limit.bottom);
        // The line box can be taller than the glyphs: a vertical overhang up to a quarter line is leading, not cut text.
        // Prose in its own scroll box: the caller checks that the keyboard scrolls it end to end.
        if ((outside > 1 && scrolls(style.overflowX)) || (above > Math.max(1, line.height / 4) && scrolls(style.overflowY))) {
          element.setAttribute("data-scrolling-text", "");
          problems.push(`scrolls: text "${raw.trim().slice(0, 60)}" scrolls inside its box`);
          return problems;
        }
        if (outside > 1 || above > Math.max(1, line.height / 4)) {
          problems.push(`text "${raw.trim().slice(0, 60)}" runs ${outside > 1 ? `${outside.toFixed(1)} px sideways` : `${above.toFixed(1)} px vertically`} out of its ${inline ? "box" : "content box"}`);
          return problems;
        }
        for (const clip of clipBounds) {
          if ((clip.clipsX && (line.left < clip.bounds.left - 1 || line.right > clip.bounds.right + 1)) ||
              (clip.clipsY && (line.top < clip.bounds.top - 1 || line.bottom > clip.bounds.bottom + 1))) {
            problems.push(`text "${raw.trim().slice(0, 60)}" is clipped by ${clip.parent.tagName.toLowerCase()}.${clip.parent.className}`);
            return problems;
          }
        }
      }
    }
    return problems;
  };
  resetHorizontal();
  const sameScrollRects = new Map<Element, { left: number; top: number; right: number; bottom: number }>();
  const atSameScroll = selected.map((element) => ({ element, box: rect(element), clips: clipsOf(element, sameScrollRects) }));
  try {
    const measured = atSameScroll.map((item, index) => {
      const { element } = item;
      element.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
      resetHorizontal();
      const box = rect(element);
      const hit = document.elementFromPoint(box.x + box.w / 2, box.y + box.h / 2);
      const isVisible = visible(element) && box.w > 0 && box.h > 0;
      const unoccluded = hit !== null && (element.contains(hit) ||
        [...(labelsOf(element) ?? [])].some((label) => label.contains(hit)));
      const clipped = bounds(box, clipsOf(element), undefined, true);
      const problems: string[] = [];
      if (!isVisible) problems.push("not visible");
      if (box.x < -tolerance || box.y < -tolerance ||
          box.x + box.w > innerWidth + tolerance || box.y + box.h > innerHeight + tolerance) {
        problems.push("outside the window");
      }
      if (clipped.right - clipped.left < box.w - tolerance || clipped.bottom - clipped.top < box.h - tolerance) {
        problems.push("clipped by a scroll container");
      }
      if (!unoccluded) problems.push("covered at its centre");
      if (isVisible) problems.push(...textFit(element));
      if (element.hasAttribute("data-overflowing-value")) element.setAttribute("data-overflowing-value", String(index));
      if (element.hasAttribute("data-scrolling-text")) element.setAttribute("data-scrolling-text", String(index));
      const result: MeasuredBox = { label: labelOf(element), index, ...box, visible: isVisible, unoccluded, problems };
      return { ...item, result };
    });
    for (const [index, first] of measured.entries()) {
      for (const second of measured.slice(index + 1)) {
        if (first.element.contains(second.element) || second.element.contains(first.element)) continue;
        const a = bounds(first.box, first.clips, second.element);
        const b = bounds(second.box, second.clips, first.element);
        const x = Math.min(a.right, b.right) - Math.max(a.left, b.left);
        const y = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
        if (x > tolerance && y > tolerance) {
          first.result.problems.push(`overlaps ${second.result.label} ${JSON.stringify(second.box)} (at the same scroll as ${JSON.stringify(first.box)})`);
        }
      }
    }
    mirrorState.span?.remove();
    mirrorState.span = null;
    const overflow: string[] = [];
    for (const [element, label] of [
      [document.documentElement, "document"],
      [document.querySelector("main .pages"), "Settings scroll container"],
    ] as const) {
      if (element !== null && element.scrollWidth > element.clientWidth + 1) {
        overflow.push(`${label} has horizontal overflow (scrollWidth=${String(element.scrollWidth)}, clientWidth=${String(element.clientWidth)})`);
      }
    }
    return { boxes: measured.map(({ result }) => result), overflow };
  } finally {
    mirrorState.span?.remove();
  }
}

/**
 * Why a picker's chosen option, or a control's text, is not painted in full somewhere else on screen: null when some visible
 * element outside it shows exactly that text, wholly inside the window, unclipped and clear of the control. For `evaluate`.
 */
export function fullTextMissing(element: Element): string | null {
  const flat = (text: string | null | undefined): string => (text ?? "").trim().replace(/\s+/g, " ");
  const full = flat(element instanceof HTMLSelectElement ? element.selectedOptions[0]?.textContent : element.textContent);
  const own = element.getBoundingClientRect();
  const copies: Element[] = [];
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_ELEMENT, {
    acceptNode(node) {
      if (!(node instanceof Element)) return NodeFilter.FILTER_SKIP;
      if (node === element || (node instanceof HTMLElement && node.hidden)) return NodeFilter.FILTER_REJECT;
      const tag = node.tagName.toUpperCase();
      if (tag === "SELECT" || tag === "OPTION" || tag === "SVG") return NodeFilter.FILTER_REJECT;
      return node.children.length === 0 ? NodeFilter.FILTER_ACCEPT : NodeFilter.FILTER_SKIP;
    },
  });
  for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
    const candidate = node as Element;
    if (flat(candidate.textContent) === full && candidate.checkVisibility({ visibilityProperty: true, opacityProperty: true })) {
      copies.push(candidate);
    }
  }
  if (copies.length === 0) return `no visible text shows "${full.slice(0, 60)}" in full`;
  const reasons = copies.map((copy) => {
    const box = copy.getBoundingClientRect();
    if (box.left < -0.5 || box.top < -0.5 || box.right > innerWidth + 0.5 || box.bottom > innerHeight + 0.5) return "its full text leaves the window";
    if (copy.scrollWidth > copy.clientWidth + 1 || copy.scrollHeight > copy.clientHeight + 1) return "its full text is cut off";
    const covers = Math.min(box.right, own.right) - Math.max(box.left, own.left) > 0.5 && Math.min(box.bottom, own.bottom) - Math.max(box.top, own.top) > 0.5;
    return covers ? "its full text covers the control" : null;
  });
  return reasons.includes(null) ? null : reasons.join("; ");
}

/** What a state change did to the remembered boxes. */
export interface Moved {
  /** Boxes that moved or resized where no shown, hidden or retexted box explains it, named with the axes. */
  problems: string[];
  /** The innermost boxes that a state change showed, hid or gave new text, outside `contentIn`: each one is a failure. */
  content: string[];
}

/** What the state sweep reads and compares in the page: `install` runs once per document as an init script. */
export interface StateProbe {
  /**
   * Remembers every visible sidebar box and, given the sweep's `controls`, every shown page box and every visible matched
   * control on the shown page (nested views included), in scroll-independent coordinates.
   */
  rest(controls?: string): void;
  /**
   * Every remembered box against its resting layout. A box's width, height and position must hold, except where content
   * explains it: a box whose own text changed may resize, and move as it resizes, a box holding changed content may change height, a box in the
   * same row as changed content may reflow within that row, and a box after a change may move down the page past content
   * above it, or along its line past content before it on that line.
   */
  moved(contentIn?: string): Moved;
  /** Marks the visible controls of `selector` (outside the sidebar unless `withNav`, and inside `within` when set) as targets; how many. */
  mark(selector: string, withNav: boolean, within?: string): number;
  /** Reads what hovering target `index` moved, then scrolls the next shown target from `next` into view. */
  step(index: number | null, next: number): { problems: string[]; next: { index: number; x: number; y: number } | null };
  /**
   * Reads what the keyboard focus that Tab just moved changed, for a focused control in scope. `done` once focus left the
   * document's (or `within`'s) controls or came back round to where it started.
   */
  tabbed(withNav: boolean, within?: string): { problems: string[]; counted: boolean; done: boolean };
}

export function installStateProbe(): void {
  const scrollers = (element: Element): Element[] => {
    const found: Element[] = [];
    for (let parent = element.parentElement; parent !== null; parent = parent.parentElement) {
      const { overflowX, overflowY } = getComputedStyle(parent);
      if ([overflowX, overflowY].some((value) => value === "auto" || value === "scroll")) found.push(parent);
    }
    return found;
  };
  const shown = (element: Element): boolean => element.getClientRects().length > 0 && element.checkVisibility({ visibilityProperty: true });
  const name = (element: Element): string => {
    const label = element.getAttribute("data-label") ?? element.getAttribute("aria-label") ?? element.textContent;
    return `${element.tagName.toLowerCase()}${element.className === "" ? "" : `.${element.className.split(" ").join(".")}`} "${label.trim().replace(/\s+/g, " ").slice(0, 48)}"`;
  };
  // A nav label's own text: a weight or size change widens it even where its button keeps its size.
  const navRange = document.createRange();
  const textWidth = (element: Element): number => {
    navRange.selectNodeContents(element);
    return navRange.getBoundingClientRect().width;
  };
  const measure = (element: Element, cache: Map<Element, Element[]>, isNavBtn: boolean): number[] => {
    let around = cache.get(element);
    if (around === undefined) cache.set(element, around = scrollers(element));
    const { x, y, width, height } = element.getBoundingClientRect();
    let dx = 0;
    let dy = 0;
    for (const scroller of around) {
      dx += scroller.scrollLeft;
      dy += scroller.scrollTop;
    }
    return [x + dx, y + dy, width, height, isNavBtn ? textWidth(element) : 0];
  };
  const NAV = "nav :is(button, select, input, .nav-group-label)";
  const PAGE = "main section[data-page]:not([hidden]) :is(.page-heading, .grp, h2, h3, .row, .trow, .choice, .editor, details, output)";
  let scope = NAV;
  let watched: Element[] = [];
  let isNavButton: boolean[] = [];
  let resting: number[][] = [];
  let restingText: string[] = [];
  const text = (element: Element): string => element instanceof HTMLInputElement || element instanceof HTMLSelectElement ||
    element instanceof HTMLTextAreaElement ? element.value : element.textContent;
  const cache = new Map<Element, Element[]>();
  let marked: Element[] = [];
  let firstTabbed: Element | null = null;
  const report = (state: string, target: Element): string[] => {
    const { problems, content } = probe.moved();
    return [...problems.map((problem) => `${state} ${name(target)} moves ${problem}`), ...content.map((change) => `${state} ${name(target)} ${change}`)];
  };
  const targets = (): Element[] => Array.from(document.querySelectorAll("[data-state-probe]"))
    .sort((a, b) => Number(a.getAttribute("data-state-probe")) - Number(b.getAttribute("data-state-probe")));
  const follows = (first: Element, second: Element): boolean => (first.compareDocumentPosition(second) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
  const scopeRoot = (within?: string): (ParentNode & Node) | null =>
    within === undefined ? document : within === "nav" ? document.querySelector("nav") : document.querySelector(`main section[data-page]:not([hidden]) ${within}`);
  const probe: StateProbe = {
    rest(controls) {
      cache.clear();
      scope = controls === undefined ? NAV : `${NAV}, ${PAGE}, main section[data-page]:not([hidden]) :is(${controls})`;
      watched = Array.from(document.querySelectorAll(scope)).filter(shown);
      isNavButton = watched.map((element) => element.closest("nav") !== null && element.matches("button"));
      resting = watched.map((element, index) => measure(element, cache, isNavButton[index] ?? false));
      restingText = watched.map(text);
    },
    moved(contentIn) {
      const now = Array.from(document.querySelectorAll(scope)).filter(shown);
      let same = now.length === watched.length;
      for (let index = 0; same && index < watched.length; index += 1) {
        const element = watched[index];
        if (element === undefined || now[index] !== element || text(element) !== restingText[index]) same = false;
      }
      if (same) {
        const problems: string[] = [];
        const labels = ["x", "y", "width", "height", "text width"];
        for (const [index, element] of watched.entries()) {
          const before = resting[index] ?? [];
          const after = measure(element, cache, isNavButton[index] ?? false);
          let movedAny = false;
          for (let axis = 0; axis < 5; axis += 1) {
            if (Math.abs((after[axis] ?? 0) - (before[axis] ?? 0)) > 0.5) {
              movedAny = true;
              break;
            }
          }
          if (movedAny) {
            const changed = after.flatMap((value, axis) => Math.abs(value - (before[axis] ?? value)) > 0.5
              ? [`${labels[axis] ?? "?"} ${(before[axis] ?? 0).toFixed(1)}→${value.toFixed(1)}`] : []);
            problems.push(`${name(element)} ${changed.join(", ")}`);
          }
        }
        return { problems, content: [] };
      }
      const kept = new Set(now);
      const was = new Set(watched);
      const changes: { element: Element; what: string; detail: string; box: number[] }[] = [];
      for (const [index, element] of watched.entries()) {
        if (!kept.has(element)) changes.push({ element, what: "hides", detail: "", box: resting[index] ?? [] });
        else if (text(element) !== restingText[index]) {
          const quote = (value: string | undefined): string => JSON.stringify((value ?? "").trim().replace(/\s+/g, " ").slice(0, 40));
          changes.push({ element, what: "rewrites", detail: ` from ${quote(restingText[index])} to ${quote(text(element))}`, box: resting[index] ?? [] });
        }
      }
      for (const element of now) {
        if (!was.has(element)) {
          changes.push({ element, what: "shows", detail: "", box: measure(element, cache, element.closest("nav") !== null && element.matches("button")) });
        }
      }
      const innermost = changes.filter((change) => !changes.some((other) => other !== change && change.element.contains(other.element)));
      const problems: string[] = [];
      const labels = ["x", "y", "width", "height", "text width"];
      for (const [index, element] of watched.entries()) {
        if (!kept.has(element)) continue;
        const before = resting[index] ?? [];
        const after = measure(element, cache, isNavButton[index] ?? false);
        const [x = 0, y = 0, w = 0, h = 0] = before;
        const own = innermost.some((change) => change.element === element);
        const holds = innermost.some((change) => change.element !== element && element.contains(change.element));
        // Content changed in the same row reflows that row's boxes, as a longer value wraps or recentres its neighbours.
        let row: Element | null = element.parentElement;
        while (row !== null && !(kept.has(row) && row.matches(".row, .trow, .choice"))) row = row.parentElement;
        const inRow = row !== null && innermost.some(({ element: other }) => other !== element && !element.contains(other) && row.contains(other));
        const outside = innermost.filter((change) => change.element !== element && !change.element.contains(element) &&
          !element.contains(change.element) && follows(change.element, element));
        const allowed = [
          // Its own text resizing it about an end or its centre, or content before it on its line or above it.
          inRow || (own && Math.abs((after[2] ?? 0) - w) > 0.5) ||
            outside.some(({ box: [cx = 0, cy = 0, , ch = 0] }) => cx <= x + 0.5 && cy < y + h && y < cy + ch),
          inRow || (own && Math.abs((after[3] ?? 0) - h) > 0.5) || outside.some(({ box: [, cy = 0] }) => cy <= y + 0.5),
          own || inRow, own || holds || inRow, own || inRow,
        ];
        const changed = after.flatMap((value, axis) => Math.abs(value - (before[axis] ?? value)) > 0.5 && allowed[axis] !== true
          ? [`${labels[axis] ?? "?"} ${(before[axis] ?? 0).toFixed(1)}→${value.toFixed(1)}`] : []);
        if (changed.length) problems.push(`${name(element)} ${changed.join(", ")}`);
      }
      const unexpected = innermost.filter(({ element }) => contentIn === undefined || element.closest(contentIn) === null);
      return { problems, content: unexpected.map(({ element, what, detail }) => `${what} ${name(element)}${detail}`) };
    },
    mark(selector, withNav, within) {
      firstTabbed = null;
      for (const element of document.querySelectorAll("[data-state-probe]")) element.removeAttribute("data-state-probe");
      const root = scopeRoot(within);
      if (root === null) {
        marked = [];
        return 0;
      }
      let index = 0;
      for (const element of root.querySelectorAll(selector)) {
        if (!withNav && element.closest("nav") !== null) continue;
        if (element.closest("[inert], details:not([open]) > :not(summary)") !== null || !shown(element)) continue;
        element.setAttribute("data-state-probe", String(index++));
      }
      marked = targets();
      return index;
    },
    step(index, next) {
      const target = index === null ? undefined : marked[index];
      const problems = target === undefined ? [] : report("hovering", target);
      for (let candidate = next; candidate < marked.length; candidate += 1) {
        const element = marked[candidate];
        if (element === undefined || !shown(element)) continue;
        element.scrollIntoView({ block: "center", inline: "nearest", behavior: "instant" });
        const { x, y, width, height } = element.getBoundingClientRect();
        return { problems, next: { index: candidate, x: x + width / 2, y: y + height / 2 } };
      }
      return { problems, next: null };
    },
    tabbed(withNav, within) {
      const target = document.activeElement;
      if (target === null || target === document.body) return { problems: [], counted: false, done: false };
      if (within !== undefined) {
        const container = scopeRoot(within);
        if (container === null || !container.contains(target) || (firstTabbed !== null && target === firstTabbed)) {
          firstTabbed = null;
          return { problems: [], counted: false, done: true };
        }
      } else if (firstTabbed !== null && target === firstTabbed) {
        firstTabbed = null;
        return { problems: [], counted: false, done: true };
      }
      firstTabbed ??= target;
      const inScope = within !== undefined || target.closest("main section[data-page]:not([hidden])") !== null || (withNav && target.closest("nav") !== null);
      if (!inScope) return { problems: [], counted: false, done: false };
      const problems = target.matches(":focus-visible") ? report("focusing", target) : [`Tab to ${name(target)} does not match :focus-visible`];
      return { problems, counted: true, done: false };
    },
  };
  (globalThis as { probe?: () => StateProbe }).probe = () => probe;
  // A key's scroll can animate: read once the element's scroll position has held for three frames (two seconds at most).
  (globalThis as { settled?: <T>(node: Element, read: () => T) => Promise<T> }).settled = (node, read) => new Promise((resolve) => {
    let last = "";
    let still = 0;
    let frames = 0;
    const tick = (): void => {
      const now = `${String(node.scrollLeft)},${String(node.scrollTop)}`;
      still = now === last ? still + 1 : 0;
      last = now;
      frames += 1;
      if (still >= 3 || frames > 120) resolve(read());
      else requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  });
  // A key's scroll can start several frames after the key: true once `reached` holds with `node` at rest for three frames,
  // false if that never happens within two seconds.
  (globalThis as { scrolledTo?: (node: Element, reached: () => boolean) => Promise<boolean> }).scrolledTo = (node, reached) => new Promise((resolve) => {
    let last = "";
    let still = 0;
    let frames = 0;
    const tick = (): void => {
      const now = `${String(node.scrollLeft)},${String(node.scrollTop)}`;
      still = now === last ? still + 1 : 0;
      last = now;
      frames += 1;
      if (still >= 3 && reached()) resolve(true);
      else if (frames > 120) resolve(false);
      else requestAnimationFrame(tick);
    };
    requestAnimationFrame(tick);
  });
}
