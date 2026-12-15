vi.mock("react-i18next", async () => {
  const actual = await vi.importActual<typeof import("react-i18next")>(
    "react-i18next",
  );
  return {
    ...actual,
    useTranslation: () => ({
      t: (key: string, opts?: Record<string, unknown>) => {
        if (opts && typeof opts === "object") {
          const value = "count" in opts ? opts.count : "position" in opts ? opts.position : "";
          return `${key}:${value}`;
        }
        return key;
      },
    }),
  };
});

import { render as rtlRender, screen, waitFor } from "@testing-library/react";
import type { ReactElement } from "react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { TurnQueueStrip } from "./TurnQueueStrip";
import * as http from "../lib/http/client";
import { createQueryClientWrapper } from "../lib/test/query-client";

function render(ui: ReactElement) {
  const { wrapper } = createQueryClientWrapper();
  return rtlRender(ui, { wrapper });
}

vi.mock("../lib/http/client", () => ({
  getTurnQueue: vi.fn(),
  discardQueuedTurn: vi.fn(),
  setTurnQueuePaused: vi.fn(),
}));

const lane = (over: Partial<Awaited<ReturnType<typeof http.getTurnQueue>>> = {}) => ({
  paused: false,
  pending: [],
  lost: [],
  ...over,
});

const entry = (id: string, body: string) => ({
  admission_id: id,
  body,
  sender_id: "u1",
  channel: "dashboard",
  created_at: "2026-12-10 10:00:00",
});

describe("TurnQueueStrip", () => {
  beforeEach(() => {
    vi.mocked(http.getTurnQueue).mockReset();
    vi.mocked(http.discardQueuedTurn).mockReset();
    vi.mocked(http.setTurnQueuePaused).mockReset();
  });

  it("renders nothing when the lane is empty", async () => {
    vi.mocked(http.getTurnQueue).mockResolvedValue(lane());
    const { container } = render(<TurnQueueStrip agentId="a1" sessionId="s1" />);
    await waitFor(() => expect(http.getTurnQueue).toHaveBeenCalled());
    expect(container.firstChild).toBeNull();
  });

  it("lists waiting turns in order and discards one", async () => {
    vi.mocked(http.getTurnQueue)
      .mockResolvedValueOnce(lane({ pending: [entry("adm-1", "first"), entry("adm-2", "second")] }))
      .mockResolvedValueOnce(lane({ pending: [entry("adm-2", "second")] }));
    vi.mocked(http.discardQueuedTurn).mockResolvedValue();

    render(<TurnQueueStrip agentId="a1" sessionId="s1" />);
    expect(await screen.findByText("chat.queue_waiting:2")).toBeInTheDocument();
    expect(screen.getByText("first")).toBeInTheDocument();
    expect(screen.getByText("second")).toBeInTheDocument();

    await userEvent.click(screen.getByLabelText("chat.queue_discard_entry:1"));
    expect(http.discardQueuedTurn).toHaveBeenCalledWith("a1", "adm-1");
    await waitFor(() => expect(screen.queryByText("first")).not.toBeInTheDocument());
  });

  it("refetches immediately when the refresh key changes", async () => {
    vi.mocked(http.getTurnQueue)
      .mockResolvedValueOnce(lane())
      .mockResolvedValueOnce(lane({ pending: [entry("adm-9", "queued just now")] }));
    const { rerender } = render(
      <TurnQueueStrip agentId="a1" sessionId="s1" refreshKey={0} />
    );
    await waitFor(() => expect(http.getTurnQueue).toHaveBeenCalledTimes(1));

    // A `queued` frame from the turn bumps the key; the strip must not wait
    // for its poll to show the new entry.
    rerender(<TurnQueueStrip agentId="a1" sessionId="s1" refreshKey={1} />);
    expect(await screen.findByText("queued just now")).toBeInTheDocument();
  });

  it("surfaces an interrupted turn and pauses the lane", async () => {
    vi.mocked(http.getTurnQueue)
      .mockResolvedValueOnce(lane({ lost: [entry("adm-lost", "was running")] }))
      .mockResolvedValueOnce(lane({ paused: true, lost: [entry("adm-lost", "was running")] }));
    vi.mocked(http.setTurnQueuePaused).mockResolvedValue();

    render(<TurnQueueStrip agentId="a1" sessionId="s1" />);
    expect(await screen.findByText("chat.queue_interrupted_hint")).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: /chat.queue_pause/ }));
    expect(http.setTurnQueuePaused).toHaveBeenCalledWith("a1", "s1", true);
    await waitFor(() => expect(screen.getByText("chat.queue_paused")).toBeInTheDocument());
  });
});
