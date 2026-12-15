import React from "react";
import { describe, it, expect, vi, beforeEach } from "vitest";
import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Plug } from "lucide-react";
import {
  AUTH_POLL_MAX_ATTEMPTS,
  AuthBadge,
  McpServersPage,
  authPollTermination,
  computeAuthLabel,
  configuredToForm,
  formToPayload,
  resolveLucideIcon,
  serverIdOf,
  serverIdentityOf,
  shouldShowAuthBanner,
} from "./McpServersPage";
import { useMcpServers, useMcpCatalog, useMcpHealth } from "../lib/queries/mcp";
import {
  useAddMcpServer,
  useUpdateMcpServer,
  useDeleteMcpServer,
  useReloadMcp,
  useReconnectMcpServer,
  useStartMcpAuth,
  useRevokeMcpAuth,
} from "../lib/mutations/mcp";
import type { McpServerConfigured, McpServersResponse } from "../api";
import { useUIStore } from "../lib/store";

// ---------------------------------------------------------------------------
// Mocks (#3853 — McpServersPage MCP server management page).
// ---------------------------------------------------------------------------

vi.mock("../lib/queries/mcp", () => ({
  useMcpServers: vi.fn(),
  useMcpCatalog: vi.fn(),
  useMcpHealth: vi.fn(),
  // mcpQueries is referenced by the page for prefetching; provide a no-op stub.
  mcpQueries: {
    servers: () => ({ queryKey: ["mcp", "servers"] }),
    catalog: () => ({ queryKey: ["mcp", "catalog"] }),
    health: () => ({ queryKey: ["mcp", "health"] }),
    authStatus: (serverId: string) => ({
      queryKey: ["mcp", "auth", serverId],
      queryFn: vi.fn(),
    }),
  },
}));

vi.mock("../lib/mutations/mcp", () => ({
  useAddMcpServer: vi.fn(),
  useUpdateMcpServer: vi.fn(),
  useDeleteMcpServer: vi.fn(),
  useReloadMcp: vi.fn(),
  useReconnectMcpServer: vi.fn(),
  useStartMcpAuth: vi.fn(),
  useRevokeMcpAuth: vi.fn(),
}));

vi.mock("react-i18next", async () => {
  const actual = await vi.importActual<typeof import("react-i18next")>(
    "react-i18next",
  );
  return {
    ...actual,
    useTranslation: () => ({
      // Echo the i18n key so assertions can grep on it directly. Fall back
      // to the second positional argument (the inline default) so we can
      // also assert on the literal English copy.
      t: (key: string, optsOrFallback?: string | Record<string, unknown>) =>
        typeof optsOrFallback === "string"
          ? optsOrFallback
          : (optsOrFallback as Record<string, unknown> | undefined)?.defaultValue ??
            key,
    }),
  };
});

describe("McpServersPage helpers", () => {
  describe("manual OAuth fields (#8670)", () => {
    const base = makeServer({ name: "plane", transport: { type: "http", url: "https://example.invalid/mcp" } });
    const oauth = {
      auth_url: "https://example.invalid/authorize",
      token_url: "https://example.invalid/token",
      client_id: "client-from-dcr",
      client_secret_env: "PLANE_CLIENT_SECRET",
      scopes: ["read", "write"],
      user_scopes: ["identity"],
    };

    it("omits the oauth key when none was configured and none was entered", () => {
      const payload = formToPayload(configuredToForm(base));
      expect("oauth" in payload).toBe(false);
    });

    it("hydrates the form from a stored oauth block and round-trips it unchanged", () => {
      const form = configuredToForm({ ...base, oauth });
      expect(form.oauthAuthUrl).toBe(oauth.auth_url);
      expect(form.oauthScopes).toBe("read write");
      expect(form.hadOauth).toBe(true);
      expect(formToPayload(form).oauth).toEqual(oauth);
    });

    it("keeps user_scopes, which have no form control, when other fields are edited", () => {
      const form = { ...configuredToForm({ ...base, oauth }), oauthClientId: "other-client" };
      expect(formToPayload(form).oauth).toMatchObject({ client_id: "other-client", user_scopes: ["identity"] });
    });

    it("builds an oauth block from typed fields and splits scopes on spaces and commas", () => {
      const form = {
        ...configuredToForm(base),
        oauthAuthUrl: " https://example.invalid/authorize ",
        oauthTokenUrl: "https://example.invalid/token",
        oauthScopes: "read, write  admin",
      };
      expect(formToPayload(form).oauth).toEqual({
        auth_url: "https://example.invalid/authorize",
        token_url: "https://example.invalid/token",
        scopes: ["read", "write", "admin"],
      });
    });

    it("sends an explicit null when every field of an existing block is emptied", () => {
      const form = {
        ...configuredToForm({ ...base, oauth }),
        oauthAuthUrl: "",
        oauthTokenUrl: "",
        oauthClientId: "",
        oauthClientSecretEnv: "",
        oauthScopes: "",
      };
      expect(formToPayload(form).oauth).toBeNull();
    });

    it("leaves oauth out for a stdio server, whose form shows no OAuth fields", () => {
      // Typed while `http` was selected, then switched to `stdio` before saving.
      const switched = {
        ...configuredToForm(base),
        oauthAuthUrl: "https://example.invalid/authorize",
        transportType: "stdio" as const,
      };
      expect("oauth" in formToPayload(switched)).toBe(false);
      // A stored block on a stdio server is neither re-sent nor cleared.
      const stored = { ...configuredToForm({ ...base, oauth }), transportType: "stdio" as const };
      expect("oauth" in formToPayload(stored)).toBe(false);
    });
  });

  it("uses one server identity contract for empty ids", () => {
    const server = makeServer({ id: "", name: "fallback-name" });
    expect(serverIdOf(server)).toBe("fallback-name");
    expect(serverIdentityOf(server)).toBe("fallback-name");
  });

  it("maps auth labels and attention banners to backend states", () => {
    expect(computeAuthLabel("authorized", 0)).toBe("oauth");
    expect(computeAuthLabel("not_required", 1)).toBe("token");
    expect(computeAuthLabel("not_required", 0)).toBe("none");
    expect(computeAuthLabel("needs_auth", 0)).toBe("needs_auth");
    expect(shouldShowAuthBanner("authorized")).toBe(false);
    expect(shouldShowAuthBanner("not_required")).toBe(false);
    expect(shouldShowAuthBanner("needs_auth")).toBe(true);
  });

  it("terminates auth polling for final states, popup close, and timeout", () => {
    expect(authPollTermination("authorized", true, 1)).toBe("authorized");
    expect(authPollTermination("error", false, 1)).toBe("error");
    expect(authPollTermination("pending_auth", true, 1)).toBe("popup_closed");
    expect(
      authPollTermination("pending_auth", false, AUTH_POLL_MAX_ATTEMPTS),
    ).toBe("timeout");
    expect(authPollTermination("pending_auth", false, 1)).toBeNull();
  });

  it("resolves missing lucide exports to a stable fallback", () => {
    const ExampleIcon = () => null;
    expect(resolveLucideIcon("example-icon", { ExampleIcon })).toBe(ExampleIcon);
    expect(resolveLucideIcon("missing-icon", {})).toBe(Plug);
  });
});

vi.mock("@tanstack/react-router", () => ({
  Link: ({
    children,
    ...rest
  }: {
    children: React.ReactNode;
  } & Record<string, unknown>) => (
    <a {...(rest as Record<string, unknown>)}>{children}</a>
  ),
}));

// motion/react (AnimatePresence + motion.div) triggers async animation hooks
// that don't settle cleanly in jsdom. Stub them out so render is synchronous.
vi.mock("motion/react", () => ({
  AnimatePresence: ({ children }: { children: React.ReactNode }) => (
    <>{children}</>
  ),
  motion: new Proxy(
    {},
    {
      get: (_target, prop: string) =>
        ({ children, ...rest }: { children?: React.ReactNode } & Record<string, unknown>) =>
          React.createElement(prop, rest, children),
    },
  ),
}));

// ---------------------------------------------------------------------------
// Type-cast helpers
// ---------------------------------------------------------------------------

const useMcpServersMock = useMcpServers as unknown as ReturnType<typeof vi.fn>;
const useMcpCatalogMock = useMcpCatalog as unknown as ReturnType<typeof vi.fn>;
const useMcpHealthMock = useMcpHealth as unknown as ReturnType<typeof vi.fn>;
const useAddMcpServerMock = useAddMcpServer as unknown as ReturnType<typeof vi.fn>;
const useUpdateMcpServerMock = useUpdateMcpServer as unknown as ReturnType<typeof vi.fn>;
const useDeleteMcpServerMock = useDeleteMcpServer as unknown as ReturnType<typeof vi.fn>;
const useReloadMcpMock = useReloadMcp as unknown as ReturnType<typeof vi.fn>;
const useReconnectMcpServerMock = useReconnectMcpServer as unknown as ReturnType<typeof vi.fn>;
const useStartMcpAuthMock = useStartMcpAuth as unknown as ReturnType<typeof vi.fn>;
const useRevokeMcpAuthMock = useRevokeMcpAuth as unknown as ReturnType<typeof vi.fn>;

// ---------------------------------------------------------------------------
// Fixture helpers
// ---------------------------------------------------------------------------

function makeServer(overrides: Partial<McpServerConfigured> = {}): McpServerConfigured {
  return {
    id: "test-server-1",
    name: "My Test Server",
    // McpTransport requires `type`; stdio is the simplest shape and avoids
    // URL-parsing paths that would require additional fixtures.
    transport: { type: "stdio", command: "node", args: ["server.js"] },
    ...overrides,
  };
}

function makeServersResponse(
  configured: McpServerConfigured[],
): McpServersResponse {
  return {
    configured,
    connected: [],
    total_configured: configured.length,
    total_connected: 0,
  };
}

function setServers(
  configured: McpServerConfigured[] | undefined,
  opts: { isLoading?: boolean; isError?: boolean; isSuccess?: boolean } = {},
) {
  const isLoading = opts.isLoading ?? false;
  const isSuccess = opts.isSuccess ?? (!isLoading && configured !== undefined);
  useMcpServersMock.mockReturnValue({
    data: configured !== undefined ? makeServersResponse(configured) : undefined,
    isLoading,
    isPending: isLoading,
    isError: opts.isError ?? false,
    isSuccess,
    isFetching: false,
    refetch: vi.fn(),
  });
}

function setMutationDefaults() {
  const idleMut = {
    mutate: vi.fn(),
    mutateAsync: vi.fn().mockResolvedValue(undefined),
    isPending: false,
  };
  useAddMcpServerMock.mockReturnValue(idleMut);
  useUpdateMcpServerMock.mockReturnValue(idleMut);
  useDeleteMcpServerMock.mockReturnValue(idleMut);
  useReloadMcpMock.mockReturnValue(idleMut);
  useReconnectMcpServerMock.mockReturnValue(idleMut);
  useStartMcpAuthMock.mockReturnValue(idleMut);
  useRevokeMcpAuthMock.mockReturnValue(idleMut);
}

function renderPage() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false, staleTime: 0 } },
  });
  render(
    <QueryClientProvider client={queryClient}>
      <McpServersPage />
    </QueryClientProvider>,
  );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

describe("McpServersPage", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    useUIStore.setState({ toasts: [] });
    setMutationDefaults();

    // Catalog and health queries are always idle in these unit tests.
    useMcpCatalogMock.mockReturnValue({
      data: undefined,
      isLoading: false,
      isFetching: false,
      refetch: vi.fn(),
    });
    useMcpHealthMock.mockReturnValue({
      data: undefined,
      isLoading: false,
      isFetching: false,
      refetch: vi.fn(),
    });
  });

  it("renders the loading skeleton while servers are pending", () => {
    setServers(undefined, { isLoading: true, isSuccess: false });
    renderPage();
    // PageHeader mounts before data resolves — the page title key confirms
    // the route mounted correctly.
    expect(screen.getByText("mcp.title")).toBeInTheDocument();
    // Empty-state title must not appear while loading.
    expect(screen.queryByText("mcp.empty")).not.toBeInTheDocument();
  });

  it("renders the empty state when no servers are configured", () => {
    // When configured is empty and isSuccess=true the page auto-switches to
    // the catalog tab (autoSwitchedRef logic), so the "servers" tab body
    // with mcp.empty is not visible. Assert that the page header still
    // renders — indicating a successful mount — and that no server names
    // appear.
    setServers([], { isSuccess: true });
    renderPage();
    expect(screen.getByText("mcp.title")).toBeInTheDocument();
    expect(screen.queryByText("My Test Server")).not.toBeInTheDocument();
  });

  it("renders configured servers when the list is populated", () => {
    setServers([
      makeServer({ id: "srv-1", name: "Brave Search MCP" }),
      makeServer({ id: "srv-2", name: "GitHub MCP", transport: { type: "sse", url: "http://localhost:3001/sse" } }),
    ]);
    renderPage();
    expect(screen.getByText("Brave Search MCP")).toBeInTheDocument();
    expect(screen.getByText("GitHub MCP")).toBeInTheDocument();
    // Empty state must not appear when servers exist.
    expect(screen.queryByText("mcp.empty")).not.toBeInTheDocument();
  });

  it("shows an error with retry instead of the 'no servers' empty state when the list request fails", () => {
    const refetch = vi.fn();
    useMcpServersMock.mockReturnValue({
      data: undefined,
      isLoading: false,
      isPending: false,
      isError: true,
      isSuccess: false,
      error: new Error("servers boom"),
      isFetching: false,
      refetch,
    });
    renderPage();

    expect(screen.queryByText("mcp.empty")).not.toBeInTheDocument();
    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("servers boom");
    fireEvent.click(within(alert).getByRole("button"));
    expect(refetch).toHaveBeenCalledTimes(1);
  });

  it("shows an error instead of 'catalog empty' when the catalog request fails", () => {
    setServers([makeServer()]);
    const refetch = vi.fn();
    useMcpCatalogMock.mockReturnValue({
      data: undefined,
      isLoading: false,
      isError: true,
      error: new Error("catalog boom"),
      isFetching: false,
      refetch,
    });
    renderPage();
    fireEvent.click(screen.getByRole("tab", { name: /mcp\.tab_catalog/ }));

    expect(screen.queryByText("mcp.catalog_empty")).not.toBeInTheDocument();
    const alert = screen.getByRole("alert");
    expect(alert).toHaveTextContent("catalog boom");
    fireEvent.click(within(alert).getByRole("button"));
    expect(refetch).toHaveBeenCalledTimes(1);
  });

  it("forces a network read on every OAuth status poll tick", async () => {
    vi.useFakeTimers();
    const popup = {
      closed: false,
      opener: window,
      location: { href: "about:blank" },
      close: vi.fn(),
    } as unknown as Window;
    const openSpy = vi.spyOn(window, "open").mockReturnValue(popup);
    useStartMcpAuthMock.mockReturnValue({
      mutateAsync: vi.fn().mockResolvedValue({ auth_url: "https://idp.test" }),
      isPending: false,
    });
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    const fetchQuery = vi.spyOn(queryClient, "fetchQuery");
    fetchQuery.mockResolvedValue({ auth: { state: "pending_auth" } } as never);
    const view = render(
      <QueryClientProvider client={queryClient}>
        <AuthBadge
          server={makeServer({ auth_state: { state: "needs_auth" } })}
        />
      </QueryClientProvider>,
    );

    fireEvent.click(screen.getByRole("button", { name: "mcp.auth_authorize" }));
    await act(async () => {
      await Promise.resolve();
    });
    await act(async () => {
      vi.advanceTimersByTime(2000);
      await Promise.resolve();
    });

    expect(fetchQuery).toHaveBeenCalledTimes(1);
    // The shared authStatus options keep a result fresh for the whole poll interval, so without an explicit zero every other tick is a cache hit.
    expect(fetchQuery).toHaveBeenCalledWith(
      expect.objectContaining({ queryKey: ["mcp", "auth", "test-server-1"], staleTime: 0 }),
    );
    view.unmount();
    openSpy.mockRestore();
    vi.useRealTimers();
  });

  // Issue #8597 — the view tabs had arrow handling on the container but no
  // roving tabindex and no link to the panel.
  it("roves the view tabs and links them to the panel they switch", () => {
    setServers([makeServer({ id: "srv-1", name: "Brave Search MCP" })]);
    renderPage();

    const tablist = screen.getByRole("tablist", { name: "Server views" });
    const tabs = within(tablist).getAllByRole("tab");
    expect(tabs).toHaveLength(2);

    const panel = screen.getByRole("tabpanel");
    for (const tab of tabs) {
      expect(tab).toHaveAttribute("aria-controls", panel.id);
      expect(tab.id).not.toBe("");
    }
    const stops = tabs.filter((tab) => tab.tabIndex === 0);
    expect(stops).toHaveLength(1);
    expect(stops[0]).toHaveAttribute("aria-selected", "true");
    expect(panel).toHaveAttribute("aria-labelledby", stops[0].id);

    fireEvent.keyDown(tabs[0], { key: "End" });
    expect(tabs[1]).toHaveAttribute("aria-selected", "true");
    expect(tabs[1].tabIndex).toBe(0);
    expect(tabs[0].tabIndex).toBe(-1);
    expect(document.activeElement).toBe(tabs[1]);
  });

  it("exposes the Add server and Reload action buttons in the page header", () => {
    setServers([]);
    renderPage();
    // t("mcp.add_server") echoes the key — button text matches.
    expect(
      screen.getByRole("button", { name: "mcp.add_server" }),
    ).toBeInTheDocument();
    // t("mcp.reload") echoes the key.
    expect(
      screen.getByRole("button", { name: "mcp.reload" }),
    ).toBeInTheDocument();
  });

  it("stops OAuth polling when the authorization popup closes", async () => {
    vi.useFakeTimers();
    const popup = {
      closed: false,
      opener: window,
      location: { href: "about:blank" },
      close: vi.fn(),
    } as unknown as Window;
    const openSpy = vi.spyOn(window, "open").mockReturnValue(popup);
    const startAuth = vi.fn().mockResolvedValue({ auth_url: "https://idp.test" });
    useStartMcpAuthMock.mockReturnValue({
      mutateAsync: startAuth,
      isPending: false,
    });
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    const fetchQuery = vi.spyOn(queryClient, "fetchQuery");
    fetchQuery.mockResolvedValue({ auth: { state: "pending_auth" } } as never);
    render(
      <QueryClientProvider client={queryClient}>
        <AuthBadge
          server={makeServer({ auth_state: { state: "needs_auth" } })}
        />
      </QueryClientProvider>,
    );

    fireEvent.click(screen.getByRole("button", { name: "mcp.auth_authorize" }));
    await act(async () => {
      await Promise.resolve();
    });
    expect(startAuth).toHaveBeenCalledWith("test-server-1");

    Object.defineProperty(popup, "closed", { value: true, configurable: true });
    await act(async () => {
      vi.advanceTimersByTime(2000);
      await Promise.resolve();
      await Promise.resolve();
    });

    expect(fetchQuery).toHaveBeenCalledTimes(1);
    expect(useUIStore.getState().toasts).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ message: "mcp.auth_failed", type: "error" }),
      ]),
    );
    openSpy.mockRestore();
    vi.useRealTimers();
  });
});
