import { fireEvent, render, screen } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ChatPage } from "./ChatPage";
import { clearChatSessionCacheForAgent } from "../lib/chatSessionCache";
import { useUIStore } from "../lib/store";
import type { ReactNode } from "react";
import type { AgentItem, SessionListItem } from "../api";

// Harness shared with the other ChatPage suites: the page needs the whole query
// surface mocked to mount at all. What this file adds is a recording stub for
// the terminal panel, because the rail's whole contract is "mount the panel
// embedded, and only when the feature is on".
const translation = {
  t: (key: string, opts?: Record<string, unknown>) =>
    typeof opts?.defaultValue === "string" ? opts.defaultValue : key,
};
vi.mock("react-i18next", async () => {
  const actual = await vi.importActual<typeof import("react-i18next")>("react-i18next");
  return { ...actual, useTranslation: () => translation };
});

const router = vi.hoisted(() => {
  const search = { agentId: "agent-a", sessionId: "s2" };
  return {
    navigate: vi.fn(),
    search,
    reset: () => {
      search.agentId = "agent-a";
      search.sessionId = "s2";
    },
  };
});
vi.mock("@tanstack/react-router", () => ({
  useNavigate: () => router.navigate,
  useSearch: () => router.search,
}));

vi.mock("../lib/queries/commands", () => ({
  useChatCommands: () => ({ data: [], isPending: false }),
}));

vi.mock("../lib/mutations/agents", () => ({
  useCreateAgentSession: () => ({ mutateAsync: vi.fn(), isPending: false }),
  useDeleteAgentSession: () => ({ mutateAsync: vi.fn(), isPending: false }),
  usePatchAgentRuntimeConfig: () => ({ mutateAsync: vi.fn(), isPending: false }),
  useResolveApproval: () => ({ mutateAsync: vi.fn(), isPending: false }),
  useSendAgentMessage: () => ({ mutateAsync: vi.fn(), isPending: false }),
  useStopAgent: () => ({ mutateAsync: vi.fn(), isPending: false }),
  useUploadAgentFile: () => ({ mutateAsync: vi.fn(), isPending: false }),
}));

const AGENTS = [{ id: "agent-a", name: "Agent A" }] as AgentItem[];
const SESSIONS: SessionListItem[] = [
  { session_id: "s2", agent_id: "agent-a", label: "Two", created_at: "2026-09-12T17:05:00Z" },
];

vi.mock("../lib/queries/authz", async () => {
  const actual = await vi.importActual<typeof import("../lib/queries/authz")>("../lib/queries/authz");
  return { ...actual, useWhoami: () => ({ data: { name: "root", role: "owner", principal: null } }) };
});

vi.mock("../lib/queries/agents", () => ({
  agentQueries: {
    session: () => ({
      queryKey: ["agent-session", "agent-a", "s2"],
      queryFn: () =>
        Promise.resolve({
          messages: [{ role: "User", content: "hello there", timestamp: "2026-09-12T17:18:00Z" }],
        }),
    }),
    sessionContext: () => ({
      queryKey: ["ctx"],
      queryFn: () => Promise.resolve({ used_tokens: 10, max_context_tokens: 100, pct: 10, pressure: "low" }),
    }),
  },
  useAgents: () => ({ data: AGENTS, truncated: false, refetch: vi.fn(), isFetching: false }),
  useAgentSessions: () => ({ data: SESSIONS, dataUpdatedAt: 0, refetch: vi.fn() }),
  useAgentAvatarUrl: () => undefined,
}));

vi.mock("../lib/queries/config", () => ({
  useFullConfig: () => ({ data: {}, isSuccess: true }),
}));
vi.mock("../lib/queries/media", () => ({ useMediaProviders: () => ({ data: [] }) }));
vi.mock("../lib/queries/models", () => ({
  useModels: () => ({ data: { models: [] }, isLoading: false, isFetching: false, error: null, refetch: vi.fn() }),
}));
vi.mock("../lib/queries/approvals", () => ({ usePendingApprovals: () => ({ data: [] }) }));
vi.mock("../lib/queries/sessions", () => ({
  useSessionStream: () => ({ events: [], isAttached: false, lastError: null }),
  useSessionDetails: () => ({ data: undefined, isPending: false }),
}));
vi.mock("../lib/queries/hands", () => ({ useActiveHandsWhen: () => ({ data: [] }) }));
vi.mock("../lib/tts", () => ({
  useTtsManager: () => ({
    speakingMessageId: null,
    status: "idle",
    error: null,
    toggle: vi.fn(),
    stop: vi.fn(),
    clearCache: vi.fn(),
  }),
}));
vi.mock("../lib/useVoiceInput", () => ({
  useVoiceInput: () => ({
    isRecording: false,
    isTranscribing: false,
    isSupported: false,
    startRecording: vi.fn(),
    stopRecording: vi.fn(),
    toggleRecording: vi.fn(),
  }),
}));
vi.mock("../lib/hooks/useMathPlugins", () => ({
  useMathPlugins: () => ({ remarkPlugins: [], rehypePlugins: [] }),
}));
vi.mock("../components/ui/MarkdownContent", () => ({
  MarkdownContent: ({ children }: { children?: ReactNode }) => <div>{children}</div>,
}));
vi.mock("../components/Typewriter_v2", () => ({
  Typewriter_v2: ({ text }: { text: string }) => <span>{text}</span>,
}));
vi.mock("../components/AuthenticatedImage", () => ({ AuthenticatedImage: () => null }));
vi.mock("../components/ui/TurnWorkLog", () => ({ TurnWorkLog: () => null }));

// Records what the rail asks for, and stands in for xterm (jsdom has no canvas).
const panelProps = vi.hoisted(() => [] as Array<{ embedded?: boolean }>);
vi.mock("../components/TerminalPanel", () => ({
  TerminalPanel: (props: { embedded?: boolean }) => {
    panelProps.push(props);
    return <div data-testid="terminal-panel-stub" />;
  },
}));

// The workspace panel carries its own queries; what is under test here is which
// panel the rail mounts and with which agent, so it is stood in for.
const previewProps = vi.hoisted(() => [] as Array<{ agentId: string }>);
vi.mock("../components/WorkspacePreviewPanel", () => ({
  WorkspacePreviewPanel: (props: { agentId: string }) => {
    previewProps.push(props);
    return <div data-testid="workspace-panel-stub" />;
  },
}));

vi.mock("../api", async () => {
  const actual = await vi.importActual<typeof import("../api")>("../api");
  return {
    ...actual,
    buildAuthenticatedWebSocket: (path: string) => ({ url: `ws://test${path}`, protocols: [] as string[] }),
  };
});

class MockWebSocket {
  static CONNECTING = 0;
  static OPEN = 1;
  static CLOSED = 3;
  readyState = MockWebSocket.CONNECTING;
  onopen: (() => void) | null = null;
  onclose: ((event: { code: number }) => void) | null = null;
  onerror: (() => void) | null = null;
  send() {}
  close() {
    this.readyState = MockWebSocket.CLOSED;
  }
  addEventListener() {}
  removeEventListener() {}
}

function renderPage() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false, gcTime: 0, staleTime: 0 } },
  });
  return render(
    <QueryClientProvider client={queryClient}>
      <ChatPage />
    </QueryClientProvider>,
  );
}

describe("chat side panel", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    panelProps.length = 0;
    previewProps.length = 0;
    vi.stubGlobal("WebSocket", MockWebSocket);
    router.reset();
    clearChatSessionCacheForAgent("agent-a");
    localStorage.removeItem("librefang.chat.side_panel");
    localStorage.removeItem("librefang.chat.side_panel_tab");
    localStorage.removeItem("librefang.chat.show_hand_agents");
    useUIStore.setState({ openChatTabs: { "agent-a": ["s2"] }, chatTabRecency: {}, terminalEnabled: true });
    // The panel only mounts at the app's `lg` (1000px, #4873). These tests are
    // about the panel itself, so they run at a desktop width; the narrow case is
    // its own test below. Same cast the other desktop-gated suites use.
    (window.matchMedia("(min-width: 1000px)") as unknown as { matches: boolean }).matches = true;
  });

  it("opens the terminal beside the conversation and mounts it embedded", async () => {
    renderPage();
    await screen.findByText("hello there");
    expect(screen.queryByTestId("terminal-panel-stub")).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "chat.terminal_rail_toggle" }));

    await screen.findByTestId("terminal-panel-stub");
    // Embedded is what keeps the panel from drawing the /terminal page header
    // and from redirecting away when the feature is off.
    expect(panelProps[panelProps.length - 1]?.embedded).toBe(true);
    expect(screen.getByRole("button", { name: "chat.terminal_rail_toggle" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
  });

  it("closes the panel and remembers the choice", async () => {
    renderPage();
    await screen.findByText("hello there");
    fireEvent.click(screen.getByRole("button", { name: "chat.terminal_rail_toggle" }));
    await screen.findByTestId("terminal-panel-stub");

    fireEvent.click(screen.getByRole("button", { name: "chat.side_panel_close" }));

    expect(screen.queryByTestId("terminal-panel-stub")).toBeNull();
    expect(localStorage.getItem("librefang.chat.side_panel")).toBe("0");
  });

  it("shows the current conversation's agent in the files panel", async () => {
    renderPage();
    await screen.findByText("hello there");

    fireEvent.click(screen.getByRole("button", { name: "chat.rail_files_toggle" }));

    await screen.findByTestId("workspace-panel-stub");
    expect(previewProps[previewProps.length - 1]?.agentId).toBe("agent-a");
    // One panel at a time: switching tabs must not leave the terminal mounted
    // with its PTY running behind the panel.
    expect(screen.queryByTestId("terminal-panel-stub")).toBeNull();
    expect(localStorage.getItem("librefang.chat.side_panel_tab")).toBe("files");
  });

  it("wires the rail tabs to the panel they control", async () => {
    renderPage();
    await screen.findByText("hello there");
    fireEvent.click(screen.getByRole("button", { name: "chat.rail_files_toggle" }));
    await screen.findByTestId("workspace-panel-stub");

    const filesTab = screen.getByRole("tab", { name: "chat.rail_files_tab" });
    const panel = screen.getByRole("tabpanel");
    expect(filesTab).toHaveAttribute("aria-selected", "true");
    expect(filesTab.getAttribute("aria-controls")).toBe(panel.id);
    expect(panel).toHaveAttribute("aria-labelledby", filesTab.id);
    // Only the selected tab is in the tab order; the other is reached by arrow.
    expect(screen.getByRole("tab", { name: "chat.terminal_rail" })).toHaveAttribute("tabindex", "-1");

    fireEvent.keyDown(filesTab, { key: "ArrowLeft", code: "ArrowLeft" });
    await screen.findByTestId("terminal-panel-stub");
    expect(screen.queryByTestId("workspace-panel-stub")).toBeNull();
  });

  it("keeps the files panel and drops the terminal tab when the host has no terminal", async () => {
    useUIStore.setState({ terminalEnabled: false });
    renderPage();
    await screen.findByText("hello there");

    expect(screen.queryByRole("button", { name: "chat.terminal_rail_toggle" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "chat.rail_files_toggle" }));
    await screen.findByTestId("workspace-panel-stub");
    expect(panelProps).toHaveLength(0);
  });

  it("falls back to the files panel when the remembered tab is a disabled terminal", async () => {
    localStorage.setItem("librefang.chat.side_panel", "1");
    localStorage.setItem("librefang.chat.side_panel_tab", "terminal");
    useUIStore.setState({ terminalEnabled: false });
    renderPage();
    await screen.findByText("hello there");

    expect(panelProps).toHaveLength(0);
    await screen.findByTestId("workspace-panel-stub");
  });

  it("does not mount the panel at a narrow width, even when it is remembered open", async () => {
    // A phone viewport: the shared matchMedia stub answers false unless a test
    // opts into the desktop width, which this one does not. The panel is
    // `hidden lg:flex`, so mounting it anyway would leave a live PTY (and a
    // WebSocket to the host's shell) that nobody can see or use.
    (window.matchMedia("(min-width: 1000px)") as unknown as { matches: boolean }).matches = false;
    localStorage.setItem("librefang.chat.side_panel", "1");
    renderPage();
    await screen.findByText("hello there");

    expect(localStorage.getItem("librefang.chat.side_panel")).toBe("1");
    expect(panelProps).toHaveLength(0);
    expect(previewProps).toHaveLength(0);
  });

  it("unmounts the panel when the window narrows below the breakpoint", async () => {
    const media = window.matchMedia("(min-width: 1000px)") as unknown as {
      matches: boolean;
      dispatchEvent: (event: Event) => boolean;
    };
    localStorage.setItem("librefang.chat.side_panel", "1");
    localStorage.setItem("librefang.chat.side_panel_tab", "files");
    renderPage();
    await screen.findByText("hello there");
    await screen.findByTestId("workspace-panel-stub");

    // Resizing a desktop window is how this is reached in practice. Without the
    // subscription the panel would sit behind `display: none` with a live PTY.
    media.matches = false;
    media.dispatchEvent(new Event("change"));

    await screen.findByText("hello there");
    await vi.waitFor(() => expect(screen.queryByTestId("workspace-panel-stub")).toBeNull());
  });
});
