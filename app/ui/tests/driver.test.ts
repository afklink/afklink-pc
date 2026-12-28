/**
 * The driver's dialog: what «Повторить» runs after an operation failed, and its steps' discs.
 * Run: `bun test ./app/ui/tests` from agent/.
 */

import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import { type Run, retryOf } from "../src/components/DriverMaintenance";
import { ProgressSteps, type StepState } from "../src/components/Steps";

describe("«Повторить»", () => {
  test("the same operation again, after a failure alone", () => {
    for (const action of ["install", "remove", "reinstall"] as const) {
      const steps: Run["steps"] = ["stopped", "pending", "pending"];
      expect(retryOf(action, { steps, outcome: "failed" })).toBe(action);
      expect(retryOf(action, { steps, outcome: "cancelled" })).toBeNull();
      expect(retryOf(action, { steps, outcome: null })).toBeNull();
    }
  });

  test("a reinstall that has removed the driver goes on as an install; a removal stays one", () => {
    const run: Run = { steps: ["done", "stopped", "pending"], outcome: "failed" };
    expect(retryOf("reinstall", run)).toBe("install");
    expect(retryOf("remove", run)).toBe("remove");
  });
});

describe("the steps not reached", () => {
  /** Whether each step's disc is lime. */
  const lime = (states: StepState[]): boolean[] => {
    const html = renderToStaticMarkup(
      createElement(ProgressSteps, {
        items: states.map((state, i) => ({ title: `step ${i}`, state })),
      }),
    );
    const discs = html.match(/<span aria-hidden="true" class="[^"]*"/g) ?? [];
    expect(discs.length).toBe(states.length);
    return discs.map((d) => d.includes("bg-accent-dim"));
  };

  test("lime before the press and while it runs", () => {
    expect(lime(["pending", "pending", "pending"])).toEqual([true, true, true]);
    expect(lime(["active", "pending", "pending"])).toEqual([true, true, true]);
  });

  test("neutral once it has stopped; a step done stays lime", () => {
    expect(lime(["stopped", "pending", "pending"])).toEqual([false, false, false]);
    expect(lime(["done", "stopped", "pending"])).toEqual([true, false, false]);
  });
});
