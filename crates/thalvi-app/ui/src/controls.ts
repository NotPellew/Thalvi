// Form controls that apply their value when the user commits it, and say next to themselves how that went.

import { errorText } from "./contract.ts";
import { el } from "./dom.ts";

/** A control and the focusable element inside it that a label points at. */
export interface Field {
  node: HTMLElement;
  field: HTMLElement;
}

export interface NumberRange {
  min: number;
  max: number;
  step: number;
  unit?: string;
}

/** Resolves once the value is applied; rejects with the plain reason it was not. */
export type Commit<T> = (value: T) => Promise<void>;

let counter = 0;
export function uid(prefix: string): string {
  counter += 1;
  return `${prefix}-${String(counter)}`;
}

/** What a control says about its last attempt: the confirmation, or the reason it was refused. */
interface Verdict {
  applied: HTMLElement;
  problem: HTMLElement;
}

function verdict(): Verdict {
  return {
    applied: el("small", { class: "applied", role: "status" }),
    problem: el("p", { class: "note", role: "alert", hidden: true }),
  };
}

function around(control: HTMLElement, { applied, problem }: Verdict): HTMLElement {
  return el("span", { class: "stack" }, control, applied, problem);
}

/** `confirmation` is the text a control shows once its value is applied; `atOnce` is for a setting the running capture takes up too. `canSave` is false while the page is being replaced. */
export function createControls(confirmation: (atOnce?: boolean) => string, canSave: () => boolean) {
  /** The text each typed field is saving right now: the value a save is running for, so blur does not save twice and a reload knows it is not unsaved text. */
  const saving = new WeakMap<HTMLElement, string>();

  /** Runs one attempt to apply; on a refusal shows the reason and calls `revert`. */
  async function attempt({ applied, problem }: Verdict, apply: Promise<void>, revert: () => void, atOnce = false): Promise<void> {
    applied.textContent = "";
    problem.hidden = true;
    try {
      await apply;
      applied.textContent = confirmation(atOnce);
    } catch (error) {
      problem.textContent = errorText(error);
      problem.hidden = false;
      revert();
    }
  }

  /** Wires a typed field: saves on change and blur (WebKitGTK sends blur without change when the window hides), Escape restores the applied value. `commit` takes the typed string and resolves once the value is applied. */
  function typed(input: HTMLElement & { value: string }, shown: Verdict, appliedValue: () => string, commit: (wanted: string) => Promise<void>): void {
    function save(): void {
      if (!canSave() || input.value === appliedValue() || input.value === saving.get(input)) return;
      const wanted = input.value;
      saving.set(input, wanted);
      void attempt(shown, commit(wanted), () => {
        input.setAttribute("aria-invalid", "true");
      }).finally(() => {
        if (saving.get(input) === wanted) saving.delete(input);
      });
    }
    input.addEventListener("change", save);
    input.addEventListener("blur", save);
    input.addEventListener("keydown", (event) => {
      if (event.key !== "Escape") return;
      input.value = appliedValue();
      input.dispatchEvent(new Event("input"));
      input.setAttribute("aria-invalid", "false");
      shown.problem.hidden = true;
      shown.applied.textContent = "";
    });
  }

  /** A typed field (a text area with `rows`): applied when it loses focus or on Enter; Escape puts the applied value back. */
  function text(
    value: string,
    commit: Commit<string>,
    options: { type?: string; placeholder?: string; list?: string; label?: string; rows?: number } = {},
  ) {
    const input =
      options.rows === undefined
        ? el("input", { id: uid("f"), type: options.type ?? "text", spellcheck: "false", autocomplete: "off" })
        : el("textarea", { id: uid("f"), rows: String(options.rows), spellcheck: "false" });
    if (options.placeholder) input.placeholder = options.placeholder;
    if (options.list) input.setAttribute("list", options.list);
    if (options.label) input.setAttribute("aria-label", options.label);
    // The applied value is the field's default, so a reload can tell typed text from it. It is read back as the field holds it.
    input.value = value;
    input.defaultValue = input.value;
    const shown = verdict();
    function acknowledge(saved: string): void {
      input.defaultValue = saved;
      if (input.value === saved) {
        input.setAttribute("aria-invalid", "false");
        shown.problem.hidden = true;
      }
    }
    typed(input, shown, () => input.defaultValue, (wanted) => commit(wanted).then(() => { acknowledge(wanted); }));
    return { node: around(input, shown), field: input, acknowledge };
  }

  /** A number field: applied when it loses focus or on Enter, unless it is not a number in range. */
  function number(value: number, range: NumberRange, commit: Commit<number>): Field {
    const input = el("input", {
      id: uid("f"),
      type: "number",
      min: String(range.min),
      max: String(range.max),
      step: String(range.step),
    });
    input.value = String(value);
    input.defaultValue = input.value;
    const shown = verdict();
    typed(input, shown, () => input.defaultValue, (typedValue) => {
      const wanted = input.valueAsNumber;
      const unit = range.unit ? ` ${range.unit}` : "";
      const result =
        Number.isFinite(wanted) && wanted >= range.min && wanted <= range.max
          ? commit(wanted)
          : Promise.reject(new Error(`Enter a number from ${String(range.min)} to ${String(range.max)}${unit}.`));
      return result.then(() => { input.defaultValue = typedValue; input.setAttribute("aria-invalid", "false"); });
    });
    const unit = range.unit ? el("span", { class: "unit" }, range.unit) : "";
    return { node: around(el("span", { class: "num" }, input, unit), shown), field: input };
  }

  /** A slider: the number beside it follows the thumb, and the value is applied when the thumb is let go. */
  function slider(value: number, range: NumberRange, commit: Commit<number>): Field {
    const input = el("input", {
      id: uid("f"),
      type: "range",
      min: String(range.min),
      max: String(range.max),
      step: String(range.step),
    });
    input.value = String(value);
    let kept = value;
    const stepText = String(range.step);
    const point = stepText.indexOf(".");
    const places = point === -1 ? 0 : stepText.length - point - 1;
    const fill = (): void => {
      const share = (input.valueAsNumber - range.min) / (range.max - range.min);
      input.style.setProperty("--p", share.toFixed(3));
      shown.textContent = input.valueAsNumber.toFixed(places);
    };
    const shown = el("output", { class: "val", for: input.id }, value.toFixed(places));
    const result = verdict();
    fill();
    input.addEventListener("input", fill);
    input.addEventListener("change", () => {
      const wanted = input.valueAsNumber;
      void attempt(result, commit(wanted).then(() => { kept = wanted; }), () => {
        input.value = String(kept);
        fill();
      });
    });
    return { node: around(el("span", { class: "slider" }, input, shown), result), field: input };
  }

  /** A switch: applied as it is flipped, and flipped back when refused. */
  function toggle(value: boolean, commit: Commit<boolean>, atOnce = false): Field {
    const input = el("input", { id: uid("f"), type: "checkbox", role: "switch" });
    input.checked = value;
    let acknowledged = value;
    let waiting = 0;
    let latest = 0;
    const shown = verdict();
    input.addEventListener("change", () => {
      const wanted = input.checked;
      const id = ++latest;
      // The checked value records intent while the switch paints the last saved value.
      if (waiting === 0) acknowledged = !wanted;
      waiting += 1;
      input.setAttribute("data-pending", String(acknowledged));
      void attempt(shown, commit(wanted).then(() => {
        acknowledged = wanted;
        input.setAttribute("data-pending", String(acknowledged));
      }), () => {
        // A superseded refusal cannot overwrite the latest native value or leave a stale failure.
        if (id !== latest) {
          shown.problem.hidden = true;
          shown.problem.textContent = "";
          return;
        }
        shown.applied.textContent = "";
        input.checked = acknowledged;
      }, atOnce).finally(() => {
        waiting -= 1;
        if (waiting === 0) input.removeAttribute("data-pending");
      });
    });
    return { node: around(input, shown), field: input };
  }

  /** A switch whose caller applies it and reports on it itself. */
  function bareToggle(value: boolean): Field {
    const input = el("input", { id: uid("f"), type: "checkbox", role: "switch" });
    input.checked = value;
    return { node: input, field: input };
  }

  /** A choice: applied as it is made, and put back when refused. `commit` returns null when the choice saves nothing yet. */
  function select<T extends string>(
    options: readonly (readonly [T, string])[],
    value: T,
    commit: (value: T) => Promise<void> | null,
    label?: string,
    atOnce = false,
  ): Field {
    const input = el("select", { id: uid("f") });
    if (label) input.setAttribute("aria-label", label);
    for (const [optionValue, optionLabel] of options) {
      const option = el("option", { value: optionValue }, optionLabel);
      option.selected = optionValue === value;
      input.append(option);
    }
    let kept = value;
    const shown = verdict();
    input.addEventListener("change", () => {
      const chosen = options.find(([optionValue]) => optionValue === input.value);
      if (!chosen) return;
      const applying = commit(chosen[0]);
      if (applying === null) {
        kept = chosen[0];
        shown.applied.textContent = "";
        shown.problem.hidden = true;
        return;
      }
      void attempt(shown, applying.then(() => { kept = chosen[0]; }), () => {
        input.value = kept;
      }, atOnce);
    });
    return { node: around(input, shown), field: input };
  }

  /** A text field of a form that is applied as a whole: it only keeps what is typed. */
  function draftText(
    value: string,
    set: (value: string) => void,
    options: { type?: string; placeholder?: string; list?: string; label?: string } = {},
  ): Field {
    const input = el("input", {
      id: uid("f"),
      type: options.type ?? "text",
      spellcheck: "false",
      autocomplete: "off",
    });
    if (options.placeholder) input.placeholder = options.placeholder;
    if (options.list) input.setAttribute("list", options.list);
    if (options.label) input.setAttribute("aria-label", options.label);
    input.value = value;
    input.addEventListener("input", () => {
      set(input.value);
    });
    return { node: input, field: input };
  }

  /** A choice of a form that is applied as a whole: it only keeps what is chosen. */
  function draftSelect<T extends string>(
    options: readonly (readonly [T, string])[],
    value: T,
    set: (value: T) => void,
    label?: string,
  ): Field & { field: HTMLSelectElement } {
    const input = el("select", { id: uid("f") });
    if (label) input.setAttribute("aria-label", label);
    for (const [optionValue, optionLabel] of options) {
      const option = el("option", { value: optionValue }, optionLabel);
      option.selected = optionValue === value;
      input.append(option);
    }
    input.addEventListener("change", () => {
      const chosen = options.find(([optionValue]) => optionValue === input.value);
      if (chosen) set(chosen[0]);
    });
    return { node: input, field: input };
  }

  return { text, number, slider, toggle, select, bareToggle, draftText, draftSelect, confirmation, saving };
}

export type Controls = ReturnType<typeof createControls>;
