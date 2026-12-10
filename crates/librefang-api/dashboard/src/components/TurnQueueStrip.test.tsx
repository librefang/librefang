import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { TurnQueueStrip } from "./TurnQueueStrip";
import * as http from "../lib/http/client";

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
    expect(await screen.findByText("2 waiting")).toBeInTheDocument();
    expect(screen.getByText("first")).toBeInTheDocument();
    expect(screen.getByText("second")).toBeInTheDocument();

    await userEvent.click(screen.getByLabelText("Discard queued message 1"));
    expect(http.discardQueuedTurn).toHaveBeenCalledWith("a1", "adm-1");
    await waitFor(() => expect(screen.queryByText("first")).not.toBeInTheDocument());
  });

  it("surfaces an interrupted turn and pauses the lane", async () => {
    vi.mocked(http.getTurnQueue)
      .mockResolvedValueOnce(lane({ lost: [entry("adm-lost", "was running")] }))
      .mockResolvedValueOnce(lane({ paused: true, lost: [entry("adm-lost", "was running")] }));
    vi.mocked(http.setTurnQueuePaused).mockResolvedValue();

    render(<TurnQueueStrip agentId="a1" sessionId="s1" />);
    expect(await screen.findByText(/Interrupted turn/)).toBeInTheDocument();

    await userEvent.click(screen.getByRole("button", { name: "Pause" }));
    expect(http.setTurnQueuePaused).toHaveBeenCalledWith("a1", "s1", true);
    await waitFor(() => expect(screen.getByText("Queue paused")).toBeInTheDocument());
  });
});
