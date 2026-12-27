import { fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";

import { WorkspacePreviewPanel } from "./WorkspacePreviewPanel";
import type { WorkspaceFileContent, WorkspaceFileEntry } from "../api";

const translation = {
  t: (key: string, opts?: Record<string, unknown>) =>
    typeof opts?.defaultValue === "string" ? opts.defaultValue : key,
};
vi.mock("react-i18next", async () => {
  const actual = await vi.importActual<typeof import("react-i18next")>("react-i18next");
  return { ...actual, useTranslation: () => translation };
});

type QueryState<T> = {
  data?: T;
  isPending: boolean;
  isError: boolean;
  isFetching: boolean;
  refetch: () => void;
};

function pending<T>(): QueryState<T> {
  return { isPending: true, isError: false, isFetching: false, refetch: vi.fn() };
}

function ready<T>(data: T): QueryState<T> {
  return { data, isPending: false, isError: false, isFetching: false, refetch: vi.fn() };
}

const listState = vi.hoisted(() => ({ current: pending<WorkspaceFileEntry[]>() }));
const fileQuery = vi.hoisted(() => ({
  current: pending<WorkspaceFileContent>(),
  path: "" as string,
  agentId: "" as string,
}));

vi.mock("../lib/queries/agentWorkspace", () => ({
  useAgentWorkspace: () => listState.current,
  useAgentWorkspaceFile: (agentId: string, path: string) => {
    fileQuery.agentId = agentId;
    fileQuery.path = path;
    return fileQuery.current;
  },
}));

describe("workspace preview panel", () => {
  beforeEach(() => {
    listState.current = pending<WorkspaceFileEntry[]>();
    fileQuery.current = pending<WorkspaceFileContent>();
    fileQuery.path = "";
    fileQuery.agentId = "";
  });

  it("lists the workspace and shows the file the operator picks", async () => {
    listState.current = ready([
      { path: "notes/report.md", size_bytes: 2048, modified_at_unix: 0 },
      { path: "out/build.log", size_bytes: 12, modified_at_unix: 0 },
    ]);
    render(<WorkspacePreviewPanel agentId="agent-a" />);

    expect(await screen.findByText("notes/report.md")).toBeInTheDocument();
    expect(screen.getByText("out/build.log")).toBeInTheDocument();
    // The count in the header is what tells the operator the list is the whole
    // answer and not one page of it.
    expect(screen.getByTestId("workspace-count")).toHaveTextContent("2");

    fireEvent.click(screen.getByText("out/build.log"));
    expect(fileQuery.agentId).toBe("agent-a");
    expect(fileQuery.path).toBe("out/build.log");
  });

  it("says what it found for a binary or a truncated file instead of failing", async () => {
    listState.current = ready([{ path: "blob.bin", size_bytes: 10, modified_at_unix: 0 }]);
    const { rerender } = render(<WorkspacePreviewPanel agentId="agent-a" />);
    fireEvent.click(await screen.findByText("blob.bin"));

    fileQuery.current = ready({
      path: "blob.bin",
      size_bytes: 10,
      binary: true,
      truncated: false,
      content: null,
    });
    rerender(<WorkspacePreviewPanel agentId="agent-a" />);
    expect(await screen.findByText("chat.rail_files_binary")).toBeInTheDocument();

    fileQuery.current = ready({
      path: "blob.bin",
      size_bytes: 900_000,
      binary: false,
      truncated: true,
      content: "first part",
    });
    rerender(<WorkspacePreviewPanel agentId="agent-a" />);
    expect(await screen.findByText("first part")).toBeInTheDocument();
    // The cap has to be visible: a cut-off file that looks complete is a lie.
    expect(screen.getByText(/chat.rail_files_truncated/)).toBeInTheDocument();
  });

  it("distinguishes an empty workspace from a workspace it could not read", async () => {
    listState.current = ready([]);
    const { rerender } = render(<WorkspacePreviewPanel agentId="agent-a" />);
    expect(await screen.findByText("chat.rail_files_empty")).toBeInTheDocument();

    listState.current = { isPending: false, isError: true, isFetching: false, refetch: vi.fn() };
    rerender(<WorkspacePreviewPanel agentId="agent-a" />);
    expect(await screen.findByText("chat.rail_files_error")).toBeInTheDocument();
  });

  it("asks for an agent instead of waiting forever when none is selected", async () => {
    // The query is disabled without an agent, so `isPending` never resolves: the
    // panel has to say what is missing rather than show a loading line.
    render(<WorkspacePreviewPanel agentId="" />);
    expect(await screen.findByText("agents.select_an_agent")).toBeInTheDocument();
    expect(screen.queryByText("chat.rail_files_loading")).toBeNull();
  });

  it("shows an empty file as empty rather than as no preview", async () => {
    listState.current = ready([{ path: "empty.txt", size_bytes: 0, modified_at_unix: 0 }]);
    const { container, rerender } = render(<WorkspacePreviewPanel agentId="agent-a" />);
    fireEvent.click(await screen.findByText("empty.txt"));

    fileQuery.current = ready({
      path: "empty.txt",
      size_bytes: 0,
      binary: false,
      truncated: false,
      content: "",
    });
    rerender(<WorkspacePreviewPanel agentId="agent-a" />);

    const preview = await vi.waitFor(() => {
      const pre = container.querySelector("pre");
      expect(pre).not.toBeNull();
      return pre as HTMLElement;
    });
    expect(preview.textContent).toBe("");
  });

  it("clears the preview when the agent changes", async () => {
    listState.current = ready([{ path: "secret.txt", size_bytes: 6, modified_at_unix: 0 }]);
    const { rerender } = render(<WorkspacePreviewPanel agentId="agent-a" />);
    fireEvent.click(await screen.findByText("secret.txt"));
    expect(fileQuery.path).toBe("secret.txt");

    rerender(<WorkspacePreviewPanel agentId="agent-b" />);
    expect(fileQuery.path).toBe("");
  });
});
