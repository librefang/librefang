import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { TurnWorkLog, formatWorkedFor } from "./TurnWorkLog";

// The real i18n instance interpolates; the unit under test only needs stable,
// assertable output, so the mock echoes the key and any count.
vi.mock("react-i18next", async () => {
  const actual = await vi.importActual<typeof import("react-i18next")>(
    "react-i18next",
  );
  return {
    ...actual,
    useTranslation: () => ({
      t: (key: string, opts?: Record<string, unknown>) => {
        if (opts && typeof opts === "object" && "count" in opts) {
          return `${key}:${opts.count}`;
        }
        if (opts && typeof opts === "object" && "duration" in opts) {
          return `${key}:${opts.duration}`;
        }
        return key;
      },
    }),
  };
});

vi.mock("./ToolCallCard", () => ({
  ToolCallCard: ({ tool }: { tool: { name?: string } }) => (
    <div data-testid="tool-card">{tool.name}</div>
  ),
}));

const tool = (name: string, extra: Record<string, unknown> = {}) => ({ name, ...extra });

describe("formatWorkedFor", () => {
  it("reads as seconds, minutes and hours without raw milliseconds", () => {
    expect(formatWorkedFor(0)).toBe("0s");
    expect(formatWorkedFor(42_000)).toBe("42s");
    expect(formatWorkedFor(63_000)).toBe("1m 3s");
    expect(formatWorkedFor(120_000)).toBe("2m");
    expect(formatWorkedFor(3_720_000)).toBe("1h 2m");
  });
});

describe("TurnWorkLog", () => {
  it("stays open while the turn runs and shows the steps", () => {
    render(
      <TurnWorkLog
        tools={[tool("read_file"), tool("apply_patch", { running: true })]}
        startedAt={new Date(0)}
        running
      />
    );
    expect(screen.getByText("chat.work_log_running")).toBeInTheDocument();
    expect(screen.getByText("· chat.work_log_steps:2")).toBeInTheDocument();
    expect(screen.getAllByTestId("tool-card")).toHaveLength(2);
  });

  it("folds into one line once finished and expands on click", async () => {
    render(
      <TurnWorkLog
        tools={[tool("read_file"), tool("apply_patch")]}
        startedAt={new Date(0)}
        completedAt={new Date(63_000)}
      />
    );
    expect(screen.getByText("chat.work_log_finished:1m 3s")).toBeInTheDocument();
    expect(screen.queryByTestId("tool-card")).not.toBeInTheDocument();

    await userEvent.click(screen.getByRole("button"));
    expect(screen.getAllByTestId("tool-card")).toHaveLength(2);
  });

  it("folds itself when the turn finishes", () => {
    const tools = [tool("read_file")];
    const { rerender } = render(
      <TurnWorkLog tools={tools} startedAt={new Date(0)} running />
    );
    expect(screen.getAllByTestId("tool-card")).toHaveLength(1);

    rerender(
      <TurnWorkLog tools={tools} startedAt={new Date(0)} completedAt={new Date(9_000)} running={false} />
    );
    expect(screen.getByText("chat.work_log_finished:9s")).toBeInTheDocument();
    expect(screen.queryByTestId("tool-card")).not.toBeInTheDocument();
  });

  it("counts failed steps without hiding them", async () => {
    render(
      <TurnWorkLog
        tools={[tool("shell_exec", { is_error: true }), tool("read_file")]}
        startedAt={new Date(0)}
        completedAt={new Date(5_000)}
      />
    );
    expect(await screen.findByText("1")).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button"));
    expect(screen.getAllByTestId("tool-card")).toHaveLength(2);
  });

  it("renders nothing without tools", () => {
    const { container } = render(<TurnWorkLog tools={[]} />);
    expect(container.firstChild).toBeNull();
  });
});
