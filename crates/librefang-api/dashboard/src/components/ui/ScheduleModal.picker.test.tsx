import React from "react";
import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import { ScheduleModal } from "./ScheduleModal";

vi.mock("motion/react", () => ({
  AnimatePresence: ({ children }: { children: React.ReactNode }) => <>{children}</>,
  motion: new Proxy({}, {
    get: (_target: unknown, prop: string) =>
      ({ children, ...rest }: { children?: React.ReactNode } & Record<string, unknown>) =>
        React.createElement(prop, rest, children),
  }),
}));

vi.mock("react-i18next", async () => {
  const actual = await vi.importActual<typeof import("react-i18next")>("react-i18next");
  return {
    ...actual,
    useTranslation: () => ({
      t: (key: string, opts?: Record<string, unknown>) =>
        opts?.defaultValue ?? (opts ? `${key} ${JSON.stringify(opts)}` : key),
    }),
  };
});

function open(initialCron: string) {
  const onSave = vi.fn();
  render(<ScheduleModal isOpen title="Schedule" initialCron={initialCron} initialTz="UTC" onSave={onSave} onClose={vi.fn()} />);
  return onSave;
}

const shownValues = () => screen.getAllByRole<HTMLSelectElement>("combobox").map((select) => select.value);

describe("ScheduleModal with an existing expression", () => {
  it.each([
    "*/15 * * * *",
    "0 */6 * * *",
    "0 9 * * *",
    "7 9 * * *",
    "0 9 * * 1-5",
    "30 8 * * 3",
    "0 9 31 * *",
    // None of these fit a preset tab: each used to lose the field after the time.
    "0 9 1 1 *",
    "0 9 * 6 *",
    "0 9 * 6 1-5",
    "*/15 * * * 1-5",
    "*/10 * 1 * *",
    "0 */2 * * 1-5",
    "*/5,7 * * * *",
  ])("saves %s unchanged", (cron) => {
    const onSave = open(cron);
    fireEvent.click(screen.getByText("common.save"));
    expect(onSave).toHaveBeenCalledWith(cron, "UTC");
  });

  it.each(["0 9 1 1 *", "*/15 * * * 1-5"])("does not describe %s as a more frequent schedule", (cron) => {
    open(cron);
    expect(screen.queryByText(/scheduler\.cron_(monthly|every_n_min)/)).toBeNull();
    expect(screen.getAllByText(new RegExp(cron.replace(/[*/]/g, "\\$&")))).toHaveLength(2);
  });

  it("shows values that the presets do not list", () => {
    open("7 9 * * *");
    expect(shownValues().slice(0, 2)).toEqual(["9", "7"]);
  });

  it("shows every field of a custom expression", () => {
    open("*/7 9-17 1,15 * 1-6");
    expect(shownValues().slice(0, 5)).toEqual(["*/7", "9-17", "1,15", "*", "1-6"]);
  });
});
