import { formatBytes, formatCost, formatNumber } from "../lib/format";
import { safeStorageGet, safeStorageSet } from "../lib/safeStorage";
import { downloadBlob } from "../lib/download";
import { memo, useEffect, useMemo, useRef, useState, useCallback } from "react";
import { useTranslation } from "react-i18next";
import { motion } from "motion/react";
import { messageIn, fadeInUp } from "../lib/motion";
import { useNavigate, useSearch } from "@tanstack/react-router";
import { buildAuthenticatedWebSocket } from "../api";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { ApprovalItem, SessionListItem, ModelItem, AgentTool, AgentItem } from "../api";
import { ApiError, clearAgentHistory } from "../lib/http/client";
import { useFullConfig } from "../lib/queries/config";
import { useMediaProviders } from "../lib/queries/media";
import { useModels } from "../lib/queries/models";
import { usePendingApprovals } from "../lib/queries/approvals";
import { agentQueries, useAgentAvatarUrl, useAgents, useAgentSessions } from "../lib/queries/agents";
import { useSessionDetails, useSessionStream } from "../lib/queries/sessions";
import { useActiveHandsWhen } from "../lib/queries/hands";
import { useChatCommands, type ChatCommand } from "../lib/queries/commands";
import { backendCommandNames, commandLabel, menuCommands, shouldHoldSlashSend } from "../lib/chatCommands";
import { agentKeys, approvalKeys } from "../lib/queries/keys";
import { groupedPicker } from "../lib/chatPicker";
import { appendCanvas, applyForeignTerminalFrame, isTerminalFrameType, normalizeToolOutput, parseCanvasFrame, terminalFrameOwner, type ChatCanvas as ChatCanvasData } from "../lib/chat";
import { ChatCanvas } from "../components/ChatCanvas";
import {
  deriveDropdownActiveSessionId,
  pickSessionDropdownLabel,
  sessionAfterClose,
  shouldAutoPinResolvedSession,
} from "../lib/sessionSelector";
import {
  chatSessionCacheKey,
  deleteCachedChatMessages,
  getCachedChatMessages,
  setCachedChatMessages,
} from "../lib/chatSessionCache";
import { useTtsManager } from "../lib/tts";
import { MessageCircle, Send, Square, Bot, User, RefreshCw, AlertCircle, Wifi, Sparkles, X, ArrowRight, ArrowLeft, Zap, ShieldAlert, CheckCircle, XCircle, Clock, Plus, Trash2, ChevronDown, Loader2, Copy, Volume2, Pause, Download, Brain, Eye, EyeOff, Mic, MicOff, Globe, Paperclip, FileText, Menu, Minus, CheckSquare, Terminal as TerminalIcon, FolderOpen } from "lucide-react";
import { Badge } from "../components/ui/Badge";
import { MarkdownContent } from "../components/ui/MarkdownContent";
import { ReasoningEffortMenu } from "../components/ReasoningEffortMenu";
import { modelReasoningEfforts } from "../lib/reasoningEffort";
import {
  useUIStore,
  MIN_CHAT_SCALE,
  MAX_CHAT_SCALE,
  DEFAULT_CHAT_SCALE,
  CHAT_SCALE_STEP,
} from "../lib/store";
import { conversationToMarkdown, exportFilename } from "../lib/chatExport";
import { copyToClipboard } from "../lib/clipboard";
import { TurnWorkLog } from "../components/ui/TurnWorkLog";
import { filterVisible } from "../lib/hiddenModels";
import { useVoiceInput } from "../lib/useVoiceInput";
import { Typewriter_v2 } from "../components/Typewriter_v2";
import { AuthenticatedImage } from "../components/AuthenticatedImage";
import { AgentAvatar } from "../components/AgentAvatar";
import { Avatar } from "../components/ui/Avatar";
import { canListAllAgents, useWhoami, whoamiPersonName } from "../lib/queries/authz";
import { useUserAvatarUrl } from "../lib/queries/users";
import { useMathPlugins } from "../lib/hooks/useMathPlugins";
import { useRovingTabs } from "../lib/useRovingTabs";
import {
  useCreateAgentSession,
  useDeleteAgentSession,
  usePatchAgentRuntimeConfig,
  useResolveApproval,
  useSendAgentMessage,
  useStopAgent,
  useUploadAgentFile,
} from "../lib/mutations/agents";
import { useSetSessionReasoning } from "../lib/mutations/sessions";
import { TurnQueueStrip } from "../components/TurnQueueStrip";
import { SidePanelRail } from "../components/SidePanelRail";
import { TerminalPanel } from "../components/TerminalPanel";
import { WorkspacePreviewPanel } from "../components/WorkspacePreviewPanel";

const isAuthUnavailable = (status?: string) =>
  !!status && status !== "configured" && status !== "validated_key" && status !== "configured_cli" && status !== "not_required" && status !== "auto_detected";

// Tab↔panel wiring for the session strip (#8597). The message area is a
// single panel whose contents follow the active session — switching tabs
// swaps the conversation inside it rather than mounting one panel per tab —
// so every tab controls the same panel and the panel is labelled by whichever
// tab is selected. Ids are derived from the session id to stay unique.
const CHAT_SESSION_PANEL_ID = "chat-session-panel";
const chatSessionTabId = (sessionId: string) => `chat-session-tab-${sessionId}`;
const CHAT_COMPOSER_ID = "chat-composer";

/**
 * Format a chat message's timestamp for the message footer.
 *
 * Shows time only when the message is from today, otherwise prepends a
 * short locale date so resumed sessions don't misleadingly show every
 * message as if it arrived at "today, 3:45 PM" (#2934).
 */
function formatMessageTimestamp(ts: Date): string {
  const now = new Date();
  const sameDay =
    ts.getFullYear() === now.getFullYear() &&
    ts.getMonth() === now.getMonth() &&
    ts.getDate() === now.getDate();
  const time = ts.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  if (sameDay) return time;
  return `${ts.toLocaleDateString([], { month: "short", day: "numeric" })} ${time}`;
}

interface ChatToolCall extends AgentTool {
  _call_id?: string;
}

interface ChatMessage {
  id: string;
  role: "user" | "assistant" | "system";
  content: string;
  timestamp: Date;
  /** When the turn finished; the work log folds with its duration. */
  completedAt?: Date;
  isStreaming?: boolean;
  error?: string;
  errorCode?: string;
  tokens?: { input?: number; output?: number };
  cost_usd?: number;
  memories_saved?: string[];
  memories_used?: string[];
  tools?: ChatToolCall[];
  /** Accumulated reasoning trace streamed via `thinking_delta` events. */
  thinking?: string;
  /** Whether the thinking block is collapsed in the UI. */
  thinkingCollapsed?: boolean;
  /** Image attachments — {file_id, filename} sourced from session history
   *  (`AgentSessionMessage.images`) or the user's pending uploads at send. */
  images?: ChatAttachment[];
  /** Canvases the agent presented with `canvas_present` during this turn, from the WS `canvas` frame.
   *  Live-only: session history does not carry them, so a reloaded transcript shows the tool call without the rendering. */
  canvases?: ChatCanvasData[];
}

interface ChatAttachment {
  file_id: string;
  filename?: string;
  content_type?: string;
}

// Slash commands come from `GET /api/commands`, which projects the central
// `COMMAND_REGISTRY` (see `librefang_channels::commands`). This list used to be
// hard-coded here, which is why `/goal` worked in Telegram and nowhere else —
// upstream #3355. Adding a command to the registry with `Scope::DASHBOARD` now
// surfaces it here with no dashboard change at all. Client-resolved commands
// are handled inline in `sendMessage`; the rest go out as WS command frames.

let _nextMessageId = 0;
function makeMessageId(prefix: string): string {
  _nextMessageId += 1;
  return `${prefix}-${Date.now()}-${_nextMessageId}`;
}


// WebSocket hook with auto-reconnect
// Max reconnect attempts before giving up and surfacing an error
const WS_MAX_RETRIES = 10;
// Auth-failure close codes — do not reconnect on these
const WS_AUTH_ERROR_CODES = new Set([4401, 4403]);
// How long a liveness probe waits for the daemon to say anything at all.
// Generous for a round trip on any link worth keeping, and far below the 180s
// turn watchdog, so a socket found dead here is replaced long before that
// watchdog would re-send the message over HTTP.
const WS_PROBE_TIMEOUT_MS = 5_000;

function useWebSocket(
  agentId: string | null,
  sessionId: string | null = null,
  onAuthError?: (msg: string) => void,
) {
  const wsRef = useRef<WebSocket | null>(null);
  const [wsConnected, setWsConnected] = useState(false);
  // Bug #3849 / audit of #3930: announce connection state changes
  // to screen readers.  Use a (msg, nonce) tuple instead of a bare
  // string so re-emitting the same announcement (e.g. two
  // 'Disconnected — reconnecting…' lines after a transient flap)
  // still triggers a React commit — bare-string state updates with
  // the same value are no-ops, and the live-region textContent
  // therefore doesn't change, so VoiceOver / NVDA / Orca skip the
  // re-announcement.  The JSX applies key={ariaNonce} so the
  // live-region node remounts on every announce, forcing
  // re-announcement.
  const [ariaState, setAriaState] = useState({ msg: "", nonce: 0 });
  const ariaAnnouncement = ariaState.msg;
  const ariaNonce = ariaState.nonce;
  const setAriaAnnouncement = useCallback((msg: string) => {
    setAriaState(prev => ({ msg, nonce: prev.nonce + 1 }));
  }, []);
  const reconnectTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const retriesRef = useRef(0);
  // Callback fired when the WS goes away while a response is pending.
  // The `intentional` flag separates the two ways that happens, because they imply
  // opposite recoveries: an unplanned close leaves delivery of the last frame in
  // doubt, so the turn retries over HTTP, while a close we perform ourselves on an
  // agent/session switch followed a healthy `send`, so the daemon already has the
  // turn and retrying would run it twice.
  const onDropRef = useRef<((intentional: boolean) => void) | null>(null);
  // Issue #3550: every in-flight slash-command listener registers its
  // AbortController here so ws.onclose can detach them all at once.
  // Without this the listeners stay attached on the dead WebSocket
  // reference and re-issuing the command silently no-ops on the new
  // socket. Each registrant is responsible for removing its own entry
  // on the success/error/timeout paths.
  const pendingCommandsRef = useRef<Set<AbortController>>(new Set());
  // Bug #3847: store the current URL + WS sub-protocols in refs so the
  // reconnect closure always reads the latest values rather than capturing
  // them from the previous agent via a stale closure.
  const urlRef = useRef<string>("");
  const protocolsRef = useRef<string[]>([]);
  // Bug #3854: track whether we've hit a terminal auth-error state
  const authErrorRef = useRef(false);
  // Audit of #3930: when retries are exhausted we used to silently
  // park the connection forever; gaveUpRef lets the
  // visibilitychange / online listeners below recover the socket
  // when the user comes back or the network reappears.
  const gaveUpRef = useRef(false);
  // Armed while a liveness probe is outstanding, so a burst of visibilitychange
  // events cannot stack probes on one socket.
  const probeTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  // Keep onAuthError in a ref to avoid triggering the effect when the caller
  // passes a fresh inline lambda on every render.
  const onAuthErrorRef = useRef(onAuthError);
  useEffect(() => { onAuthErrorRef.current = onAuthError; }, [onAuthError]);

  useEffect(() => {
    const pendingCommands = pendingCommandsRef.current;
    if (!agentId) {
      setWsConnected(false);
      setAriaAnnouncement("");
      return;
    }

    // Issue #2959: per-connection session_id override. When the active
    // session is set (usually from the `?sessionId=` URL), append it to the
    // WS URL so every send on this socket targets that session regardless of
    // the agent's registry-canonical session — enabling multi-tab isolation.
    const base = `/api/agents/${encodeURIComponent(agentId)}/ws`;
    const wsPath = sessionId
      ? `${base}?session_id=${encodeURIComponent(sessionId)}`
      : base;
    // Bug #3847: keep urlRef + protocolsRef current so the reconnect closure
    // always uses the latest agent's URL even after an agent switch and
    // reconnect cycle. #3963 carries the bearer via WebSocket sub-protocols
    // so the token never appears in the URL or proxy access logs.
    {
      const { url: latestUrl, protocols: latestProtocols } =
        buildAuthenticatedWebSocket(wsPath);
      urlRef.current = latestUrl;
      protocolsRef.current = latestProtocols;
    }
    retriesRef.current = 0;
    authErrorRef.current = false;
    gaveUpRef.current = false;

    function connect() {
      // Bug #3847: read from the refs, not closed-over locals, so we always
      // target the current agent on reconnect.
      const currentUrl = urlRef.current;
      const currentProtocols = protocolsRef.current;
      try {
        const ws = new WebSocket(
          currentUrl,
          currentProtocols.length > 0 ? currentProtocols : undefined,
        );

        ws.onopen = () => {
          setWsConnected(true);
          retriesRef.current = 0;
          // Bug #3849: announce successful connection
          setAriaAnnouncement(`Connected to agent`);
        };

        ws.onclose = (event) => {
          setWsConnected(false);
          // Notify pending response handler
          if (onDropRef.current) {
            onDropRef.current(false);
            onDropRef.current = null;
          }
          // Issue #3550: detach any pending slash-command listeners.
          // Their handlers were registered with { signal } so abort()
          // both removes the listener from the (about-to-be-replaced)
          // socket AND fires the abort handler that surfaces a system
          // message to the user.
          if (pendingCommandsRef.current.size > 0) {
            const pending = Array.from(pendingCommandsRef.current);
            pendingCommandsRef.current.clear();
            for (const ctrl of pending) ctrl.abort();
          }

          // Bug #3854: stop reconnecting on auth-failure close codes
          if (WS_AUTH_ERROR_CODES.has(event.code)) {
            authErrorRef.current = true;
            const msg = "Authentication required — please refresh the page";
            setAriaAnnouncement(msg);
            onAuthErrorRef.current?.(msg);
            return;
          }

          // Bug #3854: cap total retry attempts; surface an error after max
          if (retriesRef.current >= WS_MAX_RETRIES) {
            // Mark the giveup state so the visibilitychange / online
            // listeners below can wake the connection back up when the
            // user returns or the network reappears — without a wakeup
            // path the user is stuck on a dead WS until full page
            // refresh (audit of #3930 caught the silent giveup).
            gaveUpRef.current = true;
            const msg = "Connection failed — unable to reach the agent";
            setAriaAnnouncement(msg);
            onAuthErrorRef.current?.(msg);
            return;
          }

          // Bug #3849: announce disconnect
          setAriaAnnouncement(`Disconnected from agent — reconnecting…`);

          // Auto-reconnect with exponential backoff (max 15s)
          const delay = Math.min(1000 * 2 ** retriesRef.current, 15000);
          retriesRef.current++;
          reconnectTimer.current = setTimeout(connect, delay);
        };

        ws.onerror = () => {
          // onclose will fire after onerror, reconnect handled there
        };

        wsRef.current = ws;
      } catch {
        setWsConnected(false);
      }
    }

    connect();

    // Recover from the retries-exhausted parked state when the tab
    // becomes visible or the browser reports the network is back.
    // Without these listeners the user is permanently stuck on a
    // dead socket until they refresh the page (audit of #3930
    // 'silent giveup' finding).  Auth-error termination is left
    // alone — that genuinely needs a refresh to pick up new auth.
    // Ask the daemon to prove the link is alive, because `readyState` cannot.
    // `ws.rs` has answered {"type":"ping"} with {"type":"pong"} since the socket
    // was written and nothing had ever called it; this is that caller, not a new
    // protocol.
    const probeLiveness = () => {
      const socket = wsRef.current;
      // CONNECTING / CLOSING / CLOSED already have their own paths; only a socket
      // claiming OPEN can be lying.
      if (!socket || socket.readyState !== WebSocket.OPEN) return;
      // One probe per socket: visibilitychange and online can both fire on the
      // same wake-up.
      if (probeTimer.current) return;
      // A turn in flight owns this window instead. `ws.rs` awaits the whole agent
      // turn inside its main loop, so while one runs the daemon is not reading
      // the socket and cannot answer a probe — timing out here would close a
      // healthy chat mid-answer. `onDropRef` is non-null exactly while this
      // socket is awaiting a response, and that turn's own 180s watchdog already
      // covers it. Do not remove this guard without moving the daemon's turn off
      // the socket's read loop first.
      if (onDropRef.current) return;

      const settle = () => {
        if (probeTimer.current) clearTimeout(probeTimer.current);
        probeTimer.current = null;
        socket.removeEventListener("message", onAnyFrame);
      };
      // Any frame answers the probe, not just the pong — a stream delta is the
      // same proof that the link carries traffic.
      const onAnyFrame = () => settle();
      socket.addEventListener("message", onAnyFrame);
      probeTimer.current = setTimeout(() => {
        settle();
        // Hand off to the machinery that already exists: close() fires onclose,
        // which runs the pending-turn recovery and the backoff reconnect.
        socket.close();
      }, WS_PROBE_TIMEOUT_MS);
      socket.send(JSON.stringify({ type: "ping" }));
    };

    const wakeUp = () => {
      if (authErrorRef.current) return;
      if (gaveUpRef.current) {
        gaveUpRef.current = false;
        retriesRef.current = 0;
        setAriaAnnouncement("Reconnecting…");
        connect();
        return;
      }
      // Not having given up is not the same as being alive. A link that dies
      // while the tab is hidden — suspend, wifi roam, a NAT drop — never fires
      // `onclose`, so no retry is ever attempted, `gaveUpRef` stays false and
      // this listener used to return here having done nothing. That silent case
      // is the one it exists for; the retries-exhausted case above is the one
      // where the browser already noticed (#3854, #3930, #4063).
      probeLiveness();
    };
    const onVisibility = () => {
      if (document.visibilityState === "visible") wakeUp();
    };
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("online", wakeUp);

    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("online", wakeUp);
      if (reconnectTimer.current) clearTimeout(reconnectTimer.current);
      if (probeTimer.current) {
        // An outstanding probe would otherwise fire against the socket this
        // teardown is replacing and close the new one's predecessor by surprise.
        clearTimeout(probeTimer.current);
        probeTimer.current = null;
      }
      retriesRef.current = 0;
      authErrorRef.current = false;
      gaveUpRef.current = false;
      // Invoke before dropping. `ws.onclose` is nulled below so the handler that
      // normally settles a pending turn will never run on this socket, and without
      // this call the in-flight turn is abandoned outright: its loading flag stays
      // raised, its bubble keeps spinning, and its 180s watchdog stays armed to
      // re-send a message the daemon already accepted.
      onDropRef.current?.(true);
      onDropRef.current = null;
      // Issue #3550: agent/session change tears down the socket. Any
      // command listener still pending would be orphaned, so abort
      // them here too — abort() detaches the listener via the
      // AbortSignal we registered with addEventListener.
      if (pendingCommands.size > 0) {
        const pending = Array.from(pendingCommands);
        pendingCommands.clear();
        for (const ctrl of pending) ctrl.abort();
      }
      const ws = wsRef.current;
      if (ws) {
        ws.onclose = null; // prevent reconnect on intentional close
        if (ws.readyState === WebSocket.CONNECTING) {
          // Closing a CONNECTING socket triggers a noisy browser warning;
          // defer the close until it actually opens.
          ws.onopen = () => ws.close();
        } else if (ws.readyState === WebSocket.OPEN) {
          ws.close();
        }
        wsRef.current = null;
      }
    };
  }, [agentId, sessionId, setAriaAnnouncement]);

  return { ws: wsRef, wsConnected, onDropRef, pendingCommandsRef, ariaAnnouncement, ariaNonce };
}

// Per-(agent, session) message cache — survives agent/session switches within
// the same page lifecycle. Keying by agent alone (issue #4295) returned the
// previously-viewed session's messages whenever the user switched sessions on
// the same agent, because the cache hit on a fresh mount didn't consult the
// requested sessionId.
const cacheKey = chatSessionCacheKey;
const cacheGet = getCachedChatMessages<ChatMessage>;
const cacheSet = setCachedChatMessages<ChatMessage>;

// The chat's side panel is `hidden lg:flex`, and this app's `lg` is 1000px
// (#4873). Below that width the panel would stay mounted behind `display: none`
// with a live PTY or a live query behind it, so the mount is gated on the same
// boundary and follows it while the window is resized. The query stays out of
// JSX because the i18n literal scan reads JSX expressions as copy.
const CHAT_DESKTOP_QUERY = "(min-width: 1000px)";

function readIsChatDesktopWidth(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return true;
  }
  return window.matchMedia(CHAT_DESKTOP_QUERY).matches;
}

function useIsChatDesktopWidth(): boolean {
  // Lazy-init from the query at first render, then subscribe: the same pattern
  // `components/ui/PushDrawer.tsx:42` uses for the other half of this boundary.
  const [isDesktop, setIsDesktop] = useState(readIsChatDesktopWidth);
  useEffect(() => {
    if (typeof window.matchMedia !== "function") return;
    const mql = window.matchMedia(CHAT_DESKTOP_QUERY);
    setIsDesktop(mql.matches);
    const handler = (event: MediaQueryListEvent) => setIsDesktop(event.matches);
    mql.addEventListener("change", handler);
    return () => mql.removeEventListener("change", handler);
  }, []);
  return isDesktop;
}

/**
 * The legacy `thinking` key for an outgoing turn frame or HTTP body.
 *
 * Refs #8616: the key was sent as `thinking: deepThinking` unconditionally, so
 * an untouched toggle sent `false` on every turn — and the kernel's boolean
 * arm clears the thinking config, erasing a per-session reasoning pin. While
 * the user has never touched the toggle the key is omitted and the kernel
 * inherits the pin / agent / global setting; once touched, the user's choice
 * travels as before.
 */
export function thinkingFrameField(
  deepThinking: boolean,
  deepThinkingTouched: boolean,
): { thinking?: boolean } {
  return deepThinkingTouched ? { thinking: deepThinking } : {};
}

// Chat message management - includes history loading and sending (with WS streaming)
// sessionVersion: bump to force reload after session switch
// Exported as a test seam: the turn lifecycle this hook owns (socket teardown, the
// per-agent loading flag, the HTTP fallback watchdog) is not reachable from `ChatPage`
// without standing up the whole page, and it is where the agent-switch hang lives.
export function useChatMessages(
  agentId: string | null,
  agents: AgentItem[] = [],
  sessionVersion = 0,
  onModelSwitch?: () => void,
  onClearError?: (message: string) => void,
  sessionId: string | null = null,
  onNewSession?: (sessionId: string) => void,
  // Issue #5199-B: distinct from `onNewSession`. Fired when the server
  // reports a session_id for a previously-unpinned connection (first
  // message of a bare `?agentId=` chat) so the URL can be pinned WITHOUT
  // wiping the just-rendered response. `onNewSession` semantically means
  // "start over" (used by /new) and bumps sessionVersion to force a
  // reload; auto-pin must NOT — it's the same session continuing, only
  // the URL needs to catch up.
  onAutoPinSession?: (sessionId: string) => void,
) {
  const { t } = useTranslation();
  // Server-owned slash-command catalog; drives both `/help` and the decision
  // to dispatch a command over the WS instead of sending it to the agent.
  // `isPending` gates the window before it arrives — see the guard in
  // `sendMessage`.
  const { data: chatCommands, isPending: commandsPending } = useChatCommands();
  const stopAgentMutation = useStopAgent();
  const sendAgentMessageMutation = useSendAgentMessage();
  // Used to fetch the agent's session snapshot through the queries layer so
  // hits get TanStack Query caching, dedup, and back/forward instant-load
  // (see agentQueries.session). Imperative fetchQuery rather than useQuery
  // because the load is gated on `sessionVersion` and `sessionCache`.
  const queryClient = useQueryClient();
  // Bumped whenever a send was queued instead of run; the page passes it to
  // the queue strip so a queued message shows at once, not on the next poll.
  const [queueRevision, setQueueRevision] = useState(0);
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [compactedSummary, setCompactedSummary] = useState<string | null>(null);
  const [isCompacting, setIsCompacting] = useState(false);
  // Per-agent loading state. A single shared `isLoading` would freeze the
  // ChatInput on every agent while one of them is streaming (#2322). Keyed
  // by agentId so switching away from a busy agent unblocks the new one,
  // and coming back still reflects the in-flight status of the original.
  const [loadingAgents, setLoadingAgents] = useState<Record<string, boolean>>({});
  const isLoading = agentId ? loadingAgents[agentId] === true : false;
  const setAgentLoading = useCallback((id: string, on: boolean) => {
    setLoadingAgents(prev => {
      if ((prev[id] ?? false) === on) return prev;
      const next = { ...prev };
      if (on) next[id] = true; else delete next[id];
      return next;
    });
  }, []);
  // Tracks the bot message id of the most recent send per agent. Message
  // handlers for an older turn must NOT clear `isLoading` when a newer turn
  // is already in flight (user can now type + send while the previous turn's
  // `response` event is still pending — see `ChatInput` inputDisabled split).
  const latestTurnRef = useRef<Record<string, string>>({});
  // Per-agent in-flight turn lifecycle state, hoisted out of sendMessage's
  // closure so stopMessage can reach `cleanup`, `fallbackTimer`, and
  // `responded`. Without this, stopMessage POSTs /stop but the WS fallback
  // watchdog stays armed and 180s later re-sends the stopped message over
  // HTTP (#2787 review).
  const activeTurnsRef = useRef<Record<string, {
    cleanup?: () => void;
    fallbackTimer?: ReturnType<typeof setTimeout> | null;
    responded: boolean;
  }>>({});
  const finishTurnIfCurrent = useCallback((agent: string, botId: string) => {
    if (latestTurnRef.current[agent] === botId) {
      setAgentLoading(agent, false);
      delete latestTurnRef.current[agent];
    }
  }, [setAgentLoading]);
  // Garbage-collect loading flags for agents that no longer exist so the
  // map doesn't accumulate dead entries over a long session.
  useEffect(() => {
    const alive = new Set(agents.map(a => a.id));
    setLoadingAgents(prev => {
      const next: Record<string, boolean> = {};
      let changed = false;
      for (const [id, on] of Object.entries(prev)) {
        if (alive.has(id)) next[id] = on; else changed = true;
      }
      return changed ? next : prev;
    });

    const latestTurns = latestTurnRef.current;
    for (const id of Object.keys(latestTurns)) {
      if (!alive.has(id)) delete latestTurns[id];
    }
  }, [agents]);
  const { ws, wsConnected, onDropRef, pendingCommandsRef, ariaAnnouncement, ariaNonce } = useWebSocket(agentId, sessionId, onClearError);
  const addSkillOutput = useUIStore((s) => s.addSkillOutput);
  const deepThinking = useUIStore((s) => s.deepThinking);
  const deepThinkingTouched = useUIStore((s) => s.deepThinkingTouched);
  const showThinkingProcess = useUIStore((s) => s.showThinkingProcess);
  // The one-shot reasoning effort armed on the composer control. Read here
  // rather than passed down, because `sendMessage` is the single point every
  // caller funnels through (the slash-command completion list included).
  const nextReasoningEffort = useUIStore((s) => s.nextReasoningEffort);
  const setNextReasoningEffort = useUIStore((s) => s.setNextReasoningEffort);

  // Track the currently-viewed agent in a ref so async handlers registered
  // during a previous render can tell whether their target is still on screen.
  const currentAgentRef = useRef<string | null>(agentId);
  useEffect(() => { currentAgentRef.current = agentId; }, [agentId]);
  // Track the currently-viewed sessionId too so off-screen cache writes target
  // the right (agent, session) bucket (issue #4295).
  const currentSessionRef = useRef<string | null>(sessionId);
  useEffect(() => { currentSessionRef.current = sessionId; }, [sessionId]);

  // Route a message update to either live React state (when the target agent
  // is on screen) or straight to the session cache (when the user has
  // switched away). Without this, updates against a swapped-out agent fall
  // into `setMessages(prev => prev.map(...))` whose `prev` is the OTHER
  // agent's array — the update becomes a silent no-op and the in-flight
  // response is lost once the user switches back.
  const updateAgentMessages = useCallback((
    id: string,
    updater: (msgs: ChatMessage[]) => ChatMessage[],
  ) => {
    if (id === currentAgentRef.current) {
      setMessages(updater);
    } else {
      // Off-screen update: route into the cache bucket for whichever session
      // was active for that agent at the time we swapped away. We don't track
      // per-agent session pointers, so fall back to the live currentSessionRef
      // when the off-screen agent matches; otherwise key by agent only with an
      // empty session segment (best-effort — the load-effect will overwrite on
      // next view anyway).
      const sid = id === currentAgentRef.current ? currentSessionRef.current : null;
      const key = cacheKey(id, sid);
      const current = cacheGet(key) ?? [];
      cacheSet(key, updater(current));
    }
  }, []);

  // Streaming content buffer — accumulates text_delta chunks keyed by
  // message id without triggering a React state update on every token.
  // A requestAnimationFrame flush drains the buffer into React state at
  // most once per paint frame (≈16 ms), reducing the O(n × tokens) map
  // cost to O(n × frames) where frames ≪ tokens during fast streams.
  const streamingBufferRef = useRef<Map<string, string>>(new Map());
  const rafHandleRef = useRef<Map<string, number>>(new Map());

  const flushStreamingContent = useCallback((agentId: string, msgId: string) => {
    const buffered = streamingBufferRef.current.get(msgId);
    if (buffered === undefined) return;
    streamingBufferRef.current.delete(msgId);
    rafHandleRef.current.delete(msgId);
    updateAgentMessages(agentId, prev => {
      const idx = prev.findIndex(m => m.id === msgId);
      if (idx === -1) return prev;
      const next = prev.slice();
      next[idx] = { ...next[idx], content: buffered, error: undefined, errorCode: undefined };
      return next;
    });
  }, [updateAgentMessages]);

  const scheduleStreamingFlush = useCallback((agentId: string, msgId: string) => {
    if (rafHandleRef.current.has(msgId)) return; // already scheduled
    const handle = requestAnimationFrame(() => {
      flushStreamingContent(agentId, msgId);
    });
    rafHandleRef.current.set(msgId, handle);
  }, [flushStreamingContent]);

  const thinkingBufferRef = useRef<Map<string, string>>(new Map());
  const thinkingRafHandleRef = useRef<Map<string, number>>(new Map());

  const flushThinkingContent = useCallback((agentId: string, msgId: string) => {
    const buffered = thinkingBufferRef.current.get(msgId);
    if (buffered === undefined) return;
    thinkingBufferRef.current.delete(msgId);
    thinkingRafHandleRef.current.delete(msgId);
    updateAgentMessages(agentId, prev => {
      const idx = prev.findIndex(m => m.id === msgId);
      if (idx === -1) return prev;
      const next = prev.slice();
      next[idx] = { ...next[idx], thinking: buffered, thinkingCollapsed: next[idx].thinkingCollapsed ?? false };
      return next;
    });
  }, [updateAgentMessages]);

  const scheduleThinkingFlush = useCallback((agentId: string, msgId: string) => {
    if (thinkingRafHandleRef.current.has(msgId)) return;
    const handle = requestAnimationFrame(() => {
      flushThinkingContent(agentId, msgId);
    });
    thinkingRafHandleRef.current.set(msgId, handle);
  }, [flushThinkingContent]);

  // Save current messages to cache when switching away. The cleanup must
  // read the LATEST messages at unmount/agent-swap time, so we keep a
  // ref that tracks messages and only fire the save effect on agentId
  // changes (previously had no deps, so cleanup+re-run every render).
  const prevAgentRef = useRef<string | null>(null);
  const messagesRef = useRef<ChatMessage[]>(messages);
  messagesRef.current = messages;
  useEffect(() => {
    if (!agentId) {
      prevAgentRef.current = null;
      return;
    }

    prevAgentRef.current = agentId;
    const ownedAgentId = agentId;
    const ownedSessionId = sessionId;

    return () => {
      cacheSet(cacheKey(ownedAgentId, ownedSessionId), messagesRef.current);
    };
  }, [agentId, sessionId]);

  // Load history — use cache if available, otherwise fetch
  // sessionVersion changes force a fresh load (skip cache)
  useEffect(() => {
    if (!agentId) { setMessages([]); return; }

    const key = cacheKey(agentId, sessionId);
    if (sessionVersion === 0) {
      const cached = cacheGet(key);
      if (cached) {
        setMessages(cached);
        return;
      }
    } else {
      deleteCachedChatMessages(key);
    }

    setMessages([]);
    setCompactedSummary(null);
    const loadId = agentId;
    setAgentLoading(loadId, true);
    queryClient
      .fetchQuery(agentQueries.session(loadId, sessionId))
      .then(session => {
        if (loadId === currentAgentRef.current && sessionId === currentSessionRef.current) {
          setCompactedSummary(session.compacted_summary ?? null);
        }
        if (session.messages?.length) {
          const historical: ChatMessage[] = session.messages.flatMap((msg, idx) => {
            // The agent-scoped session endpoint (which this page uses)
            // flattens `MessageContent::Blocks` server-side: visible text
            // joins via `\n`, thinking is surfaced through a separate
            // `thinking` field, tool_use lands in `tools`, and images in
            // `images`. So `msg.content` is always a string here. The
            // `extractAssistantHistoryParts` helper in `lib/chat.ts`
            // exists for the raw-blocks endpoint (`/api/sessions/{id}`,
            // unused on this page).
            const text = typeof msg.content === "string" ? msg.content : "";
            const thinking = msg.thinking ?? "";

            const hasTools = msg.tools && msg.tools.length > 0;
            const hasImages = msg.images && msg.images.length > 0;
            const hasThinking = thinking.trim().length > 0;
            // Drop messages with no displayable content. Thinking counts:
            // a turn that produced only reasoning (no visible text or tools)
            // should still render as an assistant turn with the collapsible
            // thinking drawer, otherwise reload silently loses it.
            if (!text.trim() && !hasTools && !hasImages && !hasThinking) return [];

            return [{
              id: `hist-${idx}`,
              role: msg.role === "User"
                ? "user"
                : msg.role === "System"
                  ? "system"
                  : "assistant",
              content: text,
              // Use the real server-side timestamp when available so
              // resumed sessions render the original send time instead of
              // the page-load time. Fall back to `now` only for messages
              // persisted before the backend started stamping (#2934).
              timestamp: msg.timestamp ? new Date(msg.timestamp) : new Date(),
              tools: msg.tools,
              images: msg.images?.map((img) => ({
                file_id: img.file_id,
                filename: img.filename,
                content_type: img.content_type,
              })),
              thinking: hasThinking ? thinking : undefined,
              // Collapsed by default on history reload — long sessions with
              // many reasoning turns would otherwise be a wall of text. Live
              // streaming keeps its expanded default so the user can watch
              // reasoning happen in real time. `|| undefined` keeps the
              // field absent when there's nothing to collapse.
              thinkingCollapsed: hasThinking || undefined,
            }];
          });
          // Refresh the cache unconditionally — the data is still correct
          // for loadId. Only touch live React state when the user is still
          // viewing loadId; otherwise a slow A load resolving after the
          // user has swapped to B would overwrite B's displayed messages.
          cacheSet(cacheKey(loadId, sessionId), historical);
          if (loadId === currentAgentRef.current && sessionId === currentSessionRef.current) {
            setMessages(historical);
          }
        }
      })
      .catch((error: unknown) => {
        // Surface load failures to the user — most commonly a stale
        // `?sessionId=` URL that no longer points at a session belonging to
        // this agent (404 from the cross-agent guard) or a malformed UUID
        // (400). Without this the chat just renders empty with no signal.
        const message = error instanceof Error ? error.message : t("common.error");
        onClearError?.(message);
      })
      .finally(() => setAgentLoading(loadId, false));
    // sessionId is in the deps so picking a different session in the dropdown
    // re-runs the loader. Without it, the navigate() URL update lands a render
    // after setSessionVersion, but the effect doesn't re-run on that render —
    // so the previous session's messages stay on screen until a second click
    // bumps sessionVersion again (issue #4295, Bug A).
  }, [agentId, onClearError, queryClient, sessionId, sessionVersion, setAgentLoading, t]);

  const clearHistory = useCallback(async () => {
    if (!agentId) {
      setMessages([]);
      return;
    }
    try {
      await clearAgentHistory(agentId);
      deleteCachedChatMessages(cacheKey(agentId, sessionId));
      if (prevAgentRef.current === agentId) {
        messagesRef.current = [];
      }
      setMessages([]);
    } catch (error) {
      onClearError?.(error instanceof Error ? error.message : t("common.error"));
    }
  }, [agentId, sessionId, onClearError, t]);

  // Send message - WS first, HTTP fallback. `attachments` is the list of
  // already-uploaded files that the agent should attach to this turn (image
  // bytes are pre-resolved by the backend at /upload time and looked up by
  // file_id; image blocks land on the user message, non-image bytes are
  // injected as text content blocks). Slash commands ignore attachments.
  const sendMessage = useCallback(async (content: string, attachments?: ChatAttachment[]) => {
    if (!content.trim() && !(attachments && attachments.length > 0)) return;
    const trimmed = content.trim();
    const hasAttachments = !!(attachments && attachments.length > 0);

    // Slash command handling
    if (trimmed.startsWith("/")) {
      const sysMsg = (text: string) => {
        setMessages(prev => [...prev,
          { id: makeMessageId("user"), role: "user" as const, content: trimmed, timestamp: new Date() },
          { id: makeMessageId("sys"), role: "system" as const, content: text, timestamp: new Date() }
        ]);
      };
      // Last line of defence for the catalog-still-loading window. ChatInput
      // holds the send earlier and keeps the typed text, but it is not the
      // only caller: the /model completion list calls `onSend` directly, and
      // it can resolve before the command catalog does. Guarding the single
      // point every caller funnels through is what makes the window closed
      // rather than closed-on-the-path-I-happened-to-check.
      if (shouldHoldSlashSend(trimmed, commandsPending)) {
        sysMsg(t("chat.commands_loading"));
        return;
      }
      if (trimmed === "/help") {
        sysMsg(menuCommands(chatCommands).map(c =>
          `- \`${c.cmd}${c.args_hint ? " " + c.args_hint : ""}\` — ${commandLabel(t, c)}`
        ).join("\n"));
        return;
      }
      if (trimmed === "/clear") {
        void clearHistory();
        return;
      }
      if (trimmed === "/agents") {
        const names = agents.map(a => `- **${a.name}** (${a.state || "unknown"})`).join("\n");
        sysMsg(names || t("chat.no_agents_available"));
        return;
      }
      if (trimmed === "/info") {
        const a = agents.find(a => a.id === agentId);
        sysMsg(a ? `**${a.name}**\n${t("chat.info_model")}: ${a.model_name || "-"}\n${t("chat.info_provider")}: ${a.model_provider || "-"}\n${t("chat.info_state")}: ${a.state}` : t("chat.no_agent_selected"));
        return;
      }

      // Backend commands: send as {"type": "command"} via WS, bypassing LLM
      const parts = trimmed.slice(1).split(/\s+/, 2);
      const cmd = parts[0];
      const cmdArgs = trimmed.slice(1 + cmd.length).trim();
      if (backendCommandNames(chatCommands).includes(cmd)) {
        setMessages(prev => [...prev,
          { id: makeMessageId("user"), role: "user" as const, content: trimmed, timestamp: new Date() },
        ]);
        if (ws.current && ws.current.readyState === WebSocket.OPEN) {
          // Issue #3550: a one-shot listener that's only removed inside the
          // handler leaks on dead-socket scenarios (network blip, daemon
          // restart, route navigation between send and response). The dead
          // socket is replaced by the reconnect path; the leaked listener
          // sits on the old reference and the user's retry silently no-ops.
          // Wrap the listener in an AbortController + 30s watchdog and
          // register the controller in `pendingCommandsRef` so the WS
          // close path (in useWebSocket) can mass-abort on disconnect.
          const ctrl = new AbortController();
          let settled = false;
          let timer: ReturnType<typeof setTimeout> | null = null;
          const finalize = () => {
            if (settled) return;
            settled = true;
            if (timer) { clearTimeout(timer); timer = null; }
            pendingCommandsRef.current.delete(ctrl);
            // abort() is idempotent and doubles as the listener removal —
            // calling it on success keeps us off the socket for any late
            // straggler frames.
            ctrl.abort();
          };
          const handleCmdResponse = (event: MessageEvent) => {
            try {
              const data = JSON.parse(event.data as string);
              // Compact command uses a two-phase ack/result protocol.
              if (cmd === "compact") {
                if (data.type === "compaction:started") {
                  // Ack received — reset watchdog and show inline state.
                  if (timer) clearTimeout(timer);
                  setIsCompacting(true);
                  setMessages(prev => [...prev,
                    { id: makeMessageId("sys"), role: "system" as const, content: data.message || "Compaction started…", timestamp: new Date() },
                  ]);
                  // Compaction can take longer than 30s — give it 5 minutes.
                  timer = setTimeout(() => { ctrl.abort(); }, 5 * 60_000);
                  return;
                }
                if (data.type === "compaction:complete" || data.type === "compaction:error") {
                  finalize();
                  setIsCompacting(false);
                  const responseText = data.message || data.content || "";
                  setMessages(prev => [...prev,
                    { id: makeMessageId("sys"), role: "system" as const, content: responseText, timestamp: new Date() },
                  ]);
                  if (data.type === "compaction:complete" && agentId) {
                    // Refresh session to pick up the new compacted_summary field.
                    queryClient
                      .fetchQuery(agentQueries.session(agentId, sessionId))
                      .then(session => { setCompactedSummary(session.compacted_summary ?? null); })
                      .catch(() => {/* non-fatal */});
                  }
                  return;
                }
                return;
              }
              if (data.type === "command_result" || data.type === "error") {
                finalize();
                const responseText = data.message || data.content || "";
                // /new and /reset clear the backend session, so clear frontend too
                if (data.type === "command_result" && (cmd === "new" || cmd === "reset")) {
                  setMessages([
                    { id: makeMessageId("sys"), role: "system" as const, content: responseText, timestamp: new Date() },
                  ]);
                } else {
                  setMessages(prev => [...prev,
                    { id: makeMessageId("sys"), role: "system" as const, content: responseText, timestamp: new Date() },
                  ]);
                }
                // Refresh agent data so model/provider badge reflects the change
                if (data.type === "command_result" && cmd === "model") {
                  onModelSwitch?.();
                }
                // /new created a fresh backend session; surface its id so the
                // URL + sessions dropdown reflect the switch in a single step.
                if (data.type === "command_result" && cmd === "new" && typeof data.session_id === "string" && data.session_id) {
                  onNewSession?.(data.session_id);
                }
              }
            } catch { /* ignore non-JSON */ }
          };
          // When the abort fires (timeout, ws close, or success), surface
          // a system message ONLY if we got there from timeout / drop,
          // not from the success path which already pushed its own reply.
          ctrl.signal.addEventListener("abort", () => {
            if (timer) { clearTimeout(timer); timer = null; }
            pendingCommandsRef.current.delete(ctrl);
            if (!settled) {
              // We got aborted before the response landed — either the
              // watchdog expired or the WS dropped. Ensure compacting
              // indicator is cleared.
              settled = true;
              if (cmd === "compact") setIsCompacting(false);
              setMessages(prev => [...prev,
                { id: makeMessageId("sys"), role: "system" as const, content: t("chat.command_timeout"), timestamp: new Date() }
              ]);
            }
          });
          pendingCommandsRef.current.add(ctrl);
          ws.current.addEventListener("message", handleCmdResponse, { signal: ctrl.signal });
          ws.current.send(JSON.stringify({ type: "command", command: cmd, args: cmdArgs }));
          // 30s watchdog mirrors the slash-command UX expectation that
          // backend commands are near-instant; LLM turns get the longer
          // 180s window further down.
          timer = setTimeout(() => { ctrl.abort(); }, 30_000);
        } else {
          sysMsg(t("chat.ws_not_connected"));
        }
        return;
      }
    }

    if (!agentId) return;
    // Snapshot the agent at send time. The user may switch agents before
    // the response finishes; all completion/cleanup paths must still target
    // the original sender so we don't flip loading state / HTTP routes on
    // the agent the user is now looking at.
    const sendAgentId = agentId;

    // The one-shot reasoning effort is armed on the composer and spent here:
    // this turn's frame (WS or HTTP fallback) carries it once as
    // `reasoning_effort`, then the store clears so the next message falls back
    // to the session pin / manifest default. `null` is not written to the
    // frame — an unset override is not a statement about the turn.
    const turnReasoningEffort = nextReasoningEffort ?? null;
    if (turnReasoningEffort !== null) setNextReasoningEffort(null);

    const userMsg: ChatMessage = {
      id: makeMessageId("user"),
      role: "user",
      content: trimmed,
      timestamp: new Date(),
      images: hasAttachments ? attachments : undefined,
    };

    const botMsg: ChatMessage = {
      id: makeMessageId("bot"),
      role: "assistant",
      content: "",
      timestamp: new Date(),
      isStreaming: true,
    };

    setMessages(prev => [...prev, userMsg, botMsg]);
    setAgentLoading(sendAgentId, true);
    latestTurnRef.current[sendAgentId] = botMsg.id;

    // Helper: send via HTTP (used as primary fallback and WS drop recovery)
    const sendViaHttp = async () => {
      try {
        const response = await sendAgentMessageMutation.mutateAsync({
          agentId: sendAgentId,
          message: trimmed,
          options: {
            // Refs #8616: omit the legacy boolean until the user actually
            // moves the toggle, so the kernel inherits the session pin.
            ...thinkingFrameField(deepThinking, deepThinkingTouched),
            show_thinking: showThinkingProcess,
            reasoning_effort: turnReasoningEffort,
            session_id: sessionId,
            attachments: hasAttachments ? attachments : undefined,
          },
        });
        if (response.queued_admission_id) {
          // The conversation was busy: the message waits in the durable
          // queue. Pin the session first (the body carries it, same as a
          // normal response), then drop the empty bubble and release the
          // busy flag — no turn ran, so nothing else will.
          const autoPinArgs = {
            sendAgentId,
            currentAgentId: currentAgentRef.current,
            currentSessionId: currentSessionRef.current,
            urlSessionId: sessionId,
            resolvedSessionId: response.session_id,
          };
          if (shouldAutoPinResolvedSession(autoPinArgs)) {
            onAutoPinSession?.(autoPinArgs.resolvedSessionId);
          }
          setQueueRevision((key) => key + 1);
          updateAgentMessages(sendAgentId, prev => prev.filter(m => m.id !== botMsg.id));
          finishTurnIfCurrent(sendAgentId, botMsg.id);
          return;
        }
        const fullContent = response.response || "";
        // Reify the response patch as a pure mapper so the cache seed
        // below sees the same fields the live state update enqueues.
        // Same pattern as the WS `response` handler (issue #5199-B);
        // without it the post-nav load effect would refetch from the
        // server instead of taking the just-rendered cache hit.
        const applyResponsePatch = (msgs: ChatMessage[]) => msgs.map(m =>
          m.id === botMsg.id
            ? {
                ...m, content: fullContent, isStreaming: false, completedAt: new Date(),
                tokens: { output: response.output_tokens, input: response.input_tokens },
                cost_usd: response.cost_usd,
                memories_saved: response.memories_saved,
                memories_used: response.memories_used,
                thinking: response.thinking ?? m.thinking,
                thinkingCollapsed: m.thinkingCollapsed ?? true,
                error: undefined,
                errorCode: undefined,
              }
            : m
        );
        updateAgentMessages(sendAgentId, applyResponsePatch);
        if (response.memories_saved?.length) {
          const agentName = agents.find(a => a.id === sendAgentId)?.name;
          response.memories_saved.forEach((mem: string) => {
            addSkillOutput({ skillName: "memory", agentId: sendAgentId, agentName, content: mem });
          });
        }
        // Issue #5199 — HTTP fallback parity with the WS `response` path.
        // The server returns `session_id` in the body only when the
        // request omitted `session_id` (mirrors ws.rs's
        // `explicit_session.is_none()` branch). Without this branch a
        // first send before WS connects — or any send that takes the
        // WS-drop fallback timer — would leave the URL on bare
        // `?agentId=` even though the kernel persisted to a concrete
        // session, leaving the chat bookmarkable into a different
        // canonical session after a daemon restart. See the matching
        // comment block in the WS handler for the cache-seed rationale.
        const autoPinArgs = {
          sendAgentId,
          currentAgentId: currentAgentRef.current,
          currentSessionId: currentSessionRef.current,
          urlSessionId: sessionId,
          resolvedSessionId: response.session_id,
        };
        if (shouldAutoPinResolvedSession(autoPinArgs)) {
          const newSid = autoPinArgs.resolvedSessionId;
          const nextMessages = applyResponsePatch(messagesRef.current);
          cacheSet(cacheKey(sendAgentId, newSid), nextMessages);
          onAutoPinSession?.(newSid);
        }
      } catch (err) {
        const errorMsg = err instanceof Error ? err.message : "Unknown error";
        const errorCode = err instanceof ApiError ? err.code : undefined;
        updateAgentMessages(sendAgentId, prev => prev.map(m =>
          m.id === botMsg.id ? { ...m, isStreaming: false, completedAt: new Date(), error: errorMsg, errorCode } : m
        ));
      } finally {
        finishTurnIfCurrent(sendAgentId, botMsg.id);
      }
    };

    // Try WebSocket streaming first
    if (wsConnected && ws.current && ws.current.readyState === WebSocket.OPEN) {
      try {
        // Hoist per-turn lifecycle state onto the ref so stopMessage can tear
        // down the WS listener + watchdog. Any prior entry for this agent
        // should already have been cleaned up by its own terminal path, but
        // be defensive and clear it.
        const prevTurn = activeTurnsRef.current[sendAgentId];
        if (prevTurn) {
          prevTurn.responded = true;
          if (prevTurn.fallbackTimer) clearTimeout(prevTurn.fallbackTimer);
          prevTurn.cleanup?.();
        }
        const turn: {
          cleanup?: () => void;
          fallbackTimer?: ReturnType<typeof setTimeout> | null;
          responded: boolean;
        } = { responded: false, fallbackTimer: null };
        activeTurnsRef.current[sendAgentId] = turn;

        const resetFallbackTimer = () => {
          if (turn.responded) return;
          if (turn.fallbackTimer) clearTimeout(turn.fallbackTimer);
          turn.fallbackTimer = setTimeout(() => {
            if (!turn.responded) {
              cleanup();
              sendViaHttp();
            }
          }, 180000);
        };

        const cleanup = () => {
          turn.responded = true;
          if (turn.fallbackTimer) { clearTimeout(turn.fallbackTimer); turn.fallbackTimer = null; }
          onDropRef.current = null;
          ws.current?.removeEventListener("message", handleMessage);
          if (activeTurnsRef.current[sendAgentId] === turn) {
            delete activeTurnsRef.current[sendAgentId];
          }
        };
        turn.cleanup = cleanup;

        // Set up message handler for this response
        const handleMessage = (event: MessageEvent) => {
          // Reset inactivity timeout on every event
          resetFallbackTimer();
          try {
            const data = JSON.parse(event.data as string);
            // #6390: a previous turn's terminal frame can land here after this turn replaced the socket listener — post-turn memory extraction delays `response` past the next user send.
            // The daemon echoes the `message_id` we sent, so route a foreign frame to the bubble that owns it (patch / silent-remove / error-mark) and leave this turn's own bubble and lifecycle (cleanup / finishTurn) untouched.
            if (
              isTerminalFrameType(data.type) &&
              terminalFrameOwner(data.message_id, botMsg.id) === "foreign"
            ) {
              updateAgentMessages(sendAgentId, prev => applyForeignTerminalFrame(prev, data));
              // #6390 + #5199-B: a foreign `response` can be the frame that first carries the resolved session id for a still-unpinned chat — the first turn is usually the one that creates the session — so run the same auto-pin gate here too.
              // Without this the chat stays unpinned for the rest of the tab's life whenever the current (newer) turn ends as `silent_complete` / `error` and never re-resolves the id itself.
              if (data.type === "response" && shouldAutoPinResolvedSession({
                sendAgentId,
                currentAgentId: currentAgentRef.current,
                currentSessionId: currentSessionRef.current,
                urlSessionId: sessionId,
                resolvedSessionId: data.session_id,
              })) {
                const newSid = data.session_id as string;
                cacheSet(cacheKey(sendAgentId, newSid), applyForeignTerminalFrame(messagesRef.current, data));
                onAutoPinSession?.(newSid);
              }
              return;
            }
            if (data.type === "text_delta") {
              const chunk = data.content || "";
              // Accumulate into the buffer without a React state update on every token.
              // The RAF flush drains the buffer into state at most once per paint frame.
              const prev = streamingBufferRef.current.get(botMsg.id);
              // Seed from the current live message content on the first delta so we
              // don't lose any content that arrived before this batch started.
              if (prev === undefined) {
                // Read current content from the latest messages snapshot via ref
                const currentContent = (messagesRef.current.find(m => m.id === botMsg.id)?.content) ?? "";
                streamingBufferRef.current.set(botMsg.id, currentContent + chunk);
              } else {
                streamingBufferRef.current.set(botMsg.id, prev + chunk);
              }
              scheduleStreamingFlush(sendAgentId, botMsg.id);
            } else if (data.type === "thinking_delta") {
              const chunk = data.content || "";
              const tPrev = thinkingBufferRef.current.get(botMsg.id);
              if (tPrev === undefined) {
                const currentThinking = (messagesRef.current.find(m => m.id === botMsg.id)?.thinking) ?? "";
                thinkingBufferRef.current.set(botMsg.id, currentThinking + chunk);
              } else {
                thinkingBufferRef.current.set(botMsg.id, tPrev + chunk);
              }
              scheduleThinkingFlush(sendAgentId, botMsg.id);
            } else if (data.type === "queued") {
              // The conversation was busy: the message waits in the durable
              // queue and the turn runs later, outside this socket. Drop the
              // empty bubble and detach: the kernel still emits its synthetic
              // `typing:stop` and placeholder `response` for this request, and
              // letting them through would paint the bubble back.
              setQueueRevision((key) => key + 1);
              const rafHandle = rafHandleRef.current.get(botMsg.id);
              if (rafHandle !== undefined) cancelAnimationFrame(rafHandle);
              streamingBufferRef.current.delete(botMsg.id);
              rafHandleRef.current.delete(botMsg.id);
              updateAgentMessages(sendAgentId, prev => prev.filter(m => m.id !== botMsg.id));
              finishTurnIfCurrent(sendAgentId, botMsg.id);
              turn.responded = true;
              cleanup();
            } else if (data.type === "typing") {
              if (data.state === "stop") {
                const rafHandle = rafHandleRef.current.get(botMsg.id);
                if (rafHandle !== undefined) cancelAnimationFrame(rafHandle);
                flushStreamingContent(sendAgentId, botMsg.id);
                const tRaf = thinkingRafHandleRef.current.get(botMsg.id);
                if (tRaf !== undefined) cancelAnimationFrame(tRaf);
                flushThinkingContent(sendAgentId, botMsg.id);
                updateAgentMessages(sendAgentId, prev => prev.map(m =>
                  m.id === botMsg.id ? { ...m, isStreaming: false, completedAt: new Date() } : m
                ));
              }
            } else if (data.type === "tool_start") {
              // Agent started a tool call — add a running tool entry
              const toolName = typeof data.tool === "string" ? data.tool : "unknown";
              const toolId = data.id || makeMessageId("tool");
              updateAgentMessages(sendAgentId, prev => prev.map(m =>
                m.id === botMsg.id
                  ? { ...m, tools: [...(m.tools || []), { name: toolName, running: true, expanded: false, is_error: false, input: undefined, result: undefined, _call_id: toolId }] }
                  : m
              ));
            } else if (data.type === "tool_end") {
              // LLM finished specifying the tool call — attach input but keep running
              // (tool_end means the LLM output is complete, NOT that the tool finished executing;
              // the tool stays "running" until tool_result arrives)
              const toolId = data.id;
              let parsedInput: unknown;
              try { parsedInput = typeof data.input === "string" ? JSON.parse(data.input) : data.input; } catch { parsedInput = data.input; }
              updateAgentMessages(sendAgentId, prev => prev.map(m => {
                if (m.id !== botMsg.id) return m;
                const tools = (m.tools || []).map(t =>
                  t._call_id === toolId ? { ...t, input: parsedInput } : t
                );
                return { ...m, tools };
              }));
            } else if (data.type === "tool_result") {
              // Attach result to the most recent tool matching by name
              const toolName = typeof data.tool === "string" ? data.tool : "";
              const isError = Boolean(data.is_error);
              const result = typeof data.result === "string" ? data.result : data.result != null ? JSON.stringify(data.result) : "";
              updateAgentMessages(sendAgentId, prev => prev.map(m => {
                if (m.id !== botMsg.id) return m;
                const tools = [...(m.tools || [])];
                // Find last tool with this name that has no result yet
                for (let i = tools.length - 1; i >= 0; i--) {
                  if (tools[i].name === toolName && tools[i].result === undefined) {
                    tools[i] = { ...tools[i], result, is_error: isError, running: false };
                    break;
                  }
                }
                return { ...m, tools };
              }));
              // Also keep the skill output panel behavior
              const entry = normalizeToolOutput(data);
              if (entry) {
                addSkillOutput({ skillName: entry.tool, agentId: sendAgentId, content: entry.content });
              }
            } else if (data.type === "canvas") {
              // `canvas_present` replaces its `tool_end` with this frame; without a branch here the rendered canvas was dropped and only the tool's server-side file path reached the user.
              const canvas = parseCanvasFrame(data);
              if (canvas) {
                updateAgentMessages(sendAgentId, prev => appendCanvas(prev, botMsg.id, canvas));
              }
            } else if (data.type === "silent_complete") {
              const rafHandle = rafHandleRef.current.get(botMsg.id);
              if (rafHandle !== undefined) cancelAnimationFrame(rafHandle);
              streamingBufferRef.current.delete(botMsg.id);
              rafHandleRef.current.delete(botMsg.id);
              const tRaf = thinkingRafHandleRef.current.get(botMsg.id);
              if (tRaf !== undefined) cancelAnimationFrame(tRaf);
              thinkingBufferRef.current.delete(botMsg.id);
              thinkingRafHandleRef.current.delete(botMsg.id);
              updateAgentMessages(sendAgentId, prev => prev.filter(m => m.id !== botMsg.id));
              finishTurnIfCurrent(sendAgentId, botMsg.id);
              cleanup();
            } else if (data.type === "error") {
              // Flush any buffered streaming content before showing the error
              const rafHandle = rafHandleRef.current.get(botMsg.id);
              if (rafHandle !== undefined) cancelAnimationFrame(rafHandle);
              flushStreamingContent(sendAgentId, botMsg.id);
              const tRaf = thinkingRafHandleRef.current.get(botMsg.id);
              if (tRaf !== undefined) cancelAnimationFrame(tRaf);
              flushThinkingContent(sendAgentId, botMsg.id);
              const error = data.content || "WebSocket error";
              const errorCode = typeof data.code === "string" ? data.code : undefined;
              updateAgentMessages(sendAgentId, prev => prev.map(m =>
                m.id === botMsg.id ? { ...m, isStreaming: false, completedAt: new Date(), error, errorCode } : m
              ));
              // Stop automatic transport fallback immediately so a socket drop cannot replay the failed turn over HTTP.
              // Keep the listener briefly so a defensive late response for this `message_id` can still replace the error without resending the request.
              finishTurnIfCurrent(sendAgentId, botMsg.id);
              turn.responded = true;
              if (turn.fallbackTimer) clearTimeout(turn.fallbackTimer);
              turn.fallbackTimer = setTimeout(cleanup, 30_000);
            } else if (data.type === "response") {
              const rafHandle = rafHandleRef.current.get(botMsg.id);
              if (rafHandle !== undefined) cancelAnimationFrame(rafHandle);
              streamingBufferRef.current.delete(botMsg.id);
              rafHandleRef.current.delete(botMsg.id);
              const tRaf = thinkingRafHandleRef.current.get(botMsg.id);
              if (tRaf !== undefined) cancelAnimationFrame(tRaf);
              thinkingBufferRef.current.delete(botMsg.id);
              thinkingRafHandleRef.current.delete(botMsg.id);
              // Reify the response patch as a pure mapper so the same
              // transform feeds both the live React state update and the
              // pre-navigation cache seed (issue #5199-B). Without a
              // shared mapper the cache snapshot would diverge from what
              // setMessages enqueues, since messagesRef hasn't picked up
              // the update yet at this point in the event-loop tick.
              const applyResponsePatch = (msgs: ChatMessage[]) => msgs.map(m =>
                m.id === botMsg.id
                  ? {
                      ...m, content: data.content || m.content, isStreaming: false, completedAt: new Date(),
                      tokens: { output: data.output_tokens, input: data.input_tokens },
                      cost_usd: data.cost_usd,
                      memories_saved: data.memories_saved,
                      memories_used: data.memories_used,
                      thinking: typeof data.thinking === "string" ? data.thinking : m.thinking,
                      thinkingCollapsed: m.thinkingCollapsed ?? true,
                      error: undefined,
                      errorCode: undefined,
                    }
                  : m
              );
              updateAgentMessages(sendAgentId, applyResponsePatch);
              // Issue #5199-B: when the connection was not pinned to a
              // specific session (?sessionId= absent), the server includes
              // the resolved session id in the response so the URL can be
              // updated. Pinning makes the chat bookmarkable and ensures
              // a daemon restart does not silently switch context.
              //
              // Before navigating, copy the just-patched messages into
              // the cache under the NEW (agent, sessionId) key so the
              // post-nav load effect takes a cache hit instead of wiping
              // the response and refetching from the server.  Without
              // this seed, the URL change cascades into:
              //   urlSessionId(null→new) → useChatMessages.sessionId
              //   change → load effect re-runs with sessionVersion=0,
              //   sees no cached entry for the new key, setMessages([])
              //   then refetches — visible flicker.
              // Auto-pin gate is shared with the HTTP fallback path so
              // a future refactor cannot drift the two transports apart;
              // see `shouldAutoPinResolvedSession` for the full guard
              // breakdown (issue #5199 — Codex round-2 review).
              const autoPinArgs = {
                sendAgentId,
                currentAgentId: currentAgentRef.current,
                currentSessionId: currentSessionRef.current,
                urlSessionId: sessionId,
                resolvedSessionId: data.session_id,
              };
              if (shouldAutoPinResolvedSession(autoPinArgs)) {
                const newSid = autoPinArgs.resolvedSessionId;
                const nextMessages = applyResponsePatch(messagesRef.current);
                cacheSet(cacheKey(sendAgentId, newSid), nextMessages);
                onAutoPinSession?.(newSid);
              }
              finishTurnIfCurrent(sendAgentId, botMsg.id);
              cleanup();
            }
          } catch {
            // Non-JSON text chunk — treat as a streaming delta
            const prevBuf = streamingBufferRef.current.get(botMsg.id);
            if (prevBuf === undefined) {
              const currentContent = (messagesRef.current.find(m => m.id === botMsg.id)?.content) ?? "";
              streamingBufferRef.current.set(botMsg.id, currentContent + (event.data as string));
            } else {
              streamingBufferRef.current.set(botMsg.id, prevBuf + (event.data as string));
            }
            scheduleStreamingFlush(sendAgentId, botMsg.id);
          }
        };

        // What to do when the socket goes away mid-turn.
        //
        // Unplanned drop: the `send` below may or may not have reached the daemon, so the
        // turn is retried over HTTP — the recovery this ref has always provided.
        //
        // Intentional teardown (agent or session switch): the frame went out on a healthy
        // socket, so the daemon has the turn and is still running it. Retrying would execute
        // the same turn twice against one session's history, and stopping it would cancel
        // work nobody asked to cancel — switching agents is not a cancel, and a long run
        // should survive the user looking at something else. So the turn is detached: the
        // watchdog is disarmed and the input released, the run is left alone, and its result
        // reaches the user through session history on the next load.
        // Re-attaching to the live stream is not available here — `ws.rs` writes terminal
        // frames to the socket that sent the message and has no per-session fan-out, so a
        // reconnected socket never sees them.
        onDropRef.current = (intentional: boolean) => {
          if (turn.responded) return;
          if (intentional) {
            cleanup();
            updateAgentMessages(sendAgentId, prev => prev.map(m =>
              m.id === botMsg.id ? { ...m, isStreaming: false, completedAt: new Date() } : m,
            ));
            finishTurnIfCurrent(sendAgentId, botMsg.id);
            return;
          }
          ws.current?.removeEventListener("message", handleMessage);
          if (activeTurnsRef.current[sendAgentId] === turn) {
            delete activeTurnsRef.current[sendAgentId];
          }
          sendViaHttp();
        };

        ws.current.addEventListener("message", handleMessage);
        ws.current.send(JSON.stringify({
          type: "message",
          content: trimmed,
          // Refs #8616: see thinkingFrameField — an untouched toggle sends no
          // `thinking` key, so a session pin is not erased on every frame.
          ...thinkingFrameField(deepThinking, deepThinkingTouched),
          show_thinking: showThinkingProcess,
          // Per-message reasoning effort, only when the operator armed one
          // this turn (see `turnReasoningEffort` above).
          ...(turnReasoningEffort !== null ? { reasoning_effort: turnReasoningEffort } : {}),
          // Turn correlation id (#6390): the daemon echoes it on every terminal frame so late frames bind to this bubble, not the newest one.
          // Reuses the bubble id — no extra mapping needed.
          message_id: botMsg.id,
          // Backend ws handler reads `parsed["attachments"]` (ws.rs) and
          // resolves them via the same path as the HTTP /message endpoint.
          ...(hasAttachments ? { attachments } : {}),
        }));

        // Start inactivity timeout — resets on every received event
        resetFallbackTimer();

        return;
      } catch {
        // Fall through to HTTP
      }
    }

    // HTTP fallback — direct, no fake streaming
    await sendViaHttp();
  }, [addSkillOutput, agentId, agents, chatCommands, commandsPending, clearHistory, deepThinking, deepThinkingTouched, finishTurnIfCurrent, flushStreamingContent, flushThinkingContent, nextReasoningEffort, onAutoPinSession, onDropRef, onModelSwitch, onNewSession, pendingCommandsRef, queryClient, scheduleStreamingFlush, scheduleThinkingFlush, sendAgentMessageMutation, sessionId, setAgentLoading, setNextReasoningEffort, showThinkingProcess, t, updateAgentMessages, ws, wsConnected]);

  // Abort an in-flight agent run. Hits the backend stop endpoint (which aborts
  // the tokio task on the kernel side) and optimistically finalizes any
  // streaming messages for this agent so the input re-enables immediately —
  // we don't wait for the WS to emit a terminal event.
  const stopMessage = useCallback(async () => {
    if (!agentId) return;
    const targetId = agentId;
    updateAgentMessages(targetId, prev => prev.map(m =>
      m.isStreaming ? { ...m, isStreaming: false, completedAt: new Date() } : m,
    ));
    const pendingBotId = latestTurnRef.current[targetId];
    if (pendingBotId) finishTurnIfCurrent(targetId, pendingBotId);
    // Tear down the in-flight WS turn: mark responded, clear the inactivity watchdog, and detach the message listener.
    // Without this the watchdog would fire after the backend aborts (WS goes silent) and re-send the stopped message over HTTP (#2787 review).
    const turn = activeTurnsRef.current[targetId];
    if (turn) {
      turn.responded = true;
      if (turn.fallbackTimer) {
        clearTimeout(turn.fallbackTimer);
        turn.fallbackTimer = null;
      }
      turn.cleanup?.();
      // cleanup() deletes the entry itself, but guard against custom
      // cleanup implementations.
      delete activeTurnsRef.current[targetId];
    }
    try {
      await stopAgentMutation.mutateAsync(targetId);
    } catch {
      // Backend stop failure is non-fatal for the UI — the run may have
      // completed between user click and request. UI is already unblocked.
    }
  }, [agentId, updateAgentMessages, finishTurnIfCurrent, stopAgentMutation]);

  return { messages, isLoading, sendMessage, stopMessage, clearHistory, wsConnected, ariaAnnouncement, ariaNonce, compactedSummary, isCompacting, queueRevision };
}

/**
 * The session's pinned reasoning level, with a local override for the window
 * between a PATCH and the server echoing it back.
 *
 * Two sources, one answer:
 *
 *   - `serverValue` is the session record's `reasoning_effort`. `undefined`
 *     means the field is absent — an older daemon that has no such column —
 *     and reading it as "nothing pinned" would make a successful PATCH look
 *     like it silently failed.
 *   - the optimistic value is what this window last PATCHed. It wins until the
 *     server echo catches up to it, the same "clear when the real value
 *     arrives" shape the header's model switcher uses. The comparison is
 *     normalized (trim + case): the route validates and normalizes the token,
 *     so a request for `" High "` can come back as `"high"`, and the pill must
 *     not keep showing the spelling it sent. When the server value changes to
 *     something else — another client pinned a different level — the server is
 *     the authority and the override is dropped with it.
 *
 * `clearOptimistic` is the error path: a failed PATCH must not keep claiming
 * the level it never wrote.
 */
export function useOptimisticPinnedReasoning(
  activeSessionId: string | null,
  serverValue: string | null | undefined,
) {
  const [optimistic, setOptimistic] = useState<string | null | undefined>(undefined);

  // The override belongs to one session; carrying it across a switch would
  // paint the previous conversation's pin onto the new one.
  useEffect(() => {
    setOptimistic(undefined);
  }, [activeSessionId]);

  useEffect(() => {
    const same =
      optimistic === null
        ? serverValue === null
        : typeof optimistic === "string" &&
          typeof serverValue === "string" &&
          serverValue.trim().toLowerCase() ===
            optimistic.trim().toLowerCase();
    if (same) setOptimistic(undefined);
  }, [serverValue, optimistic]);

  const clearOptimistic = useCallback(() => setOptimistic(undefined), []);

  return {
    pinned: optimistic !== undefined ? optimistic : serverValue ?? null,
    setOptimistic,
    clearOptimistic,
  };
}

// Message bubble component — memoized to skip re-render during streaming of other messages
interface MessageBubbleProps {
  message: ChatMessage;
  usageFooter: string;
  /** The agent this session belongs to — what the bubble's avatar renders.
   *  Undefined before the agent list resolves, in which case the bubble keeps
   *  the generic bot icon it used to show.
   *
   *  The identity arrives as two primitives rather than as one `AgentIdentity`
   *  object: this component is memoised against the streaming re-renders, and
   *  the agent list it is read from is rebuilt every poll, so an object prop
   *  would be a new reference every 30 s and drop the memo each time.
   *
   *  `agentAvatarSrc` is already the object URL, resolved once by `ChatPage`
   *  for the agent the whole transcript belongs to. Each bubble used to mount
   *  its own `AgentAvatar` and mint its own URL over the same cached Blob —
   *  hundreds of live handles for one image on a long conversation. */
  agentId?: string;
  agentName?: string;
  agentAvatarSrc?: string;
  agentEmoji?: string;
  /** The signed-in user, for the other side of the same bubble. Undefined while
   *  `whoami` is in flight or if it failed, where the bubble keeps the generic
   *  person icon it used to show.
   *
   *  Primitives for the reason the agent's are: this component is memoised. */
  userName?: string;
  userEmoji?: string;
  /** The user's picture as an object URL, resolved once by `ChatPage` for the whole transcript — the same arrangement as `agentAvatarSrc`. */
  userAvatarSrc?: string;
  onCopy?: (messageId: string, content: string) => void;
  copied?: boolean;
  onSpeak?: (messageId: string, content: string) => void;
  isSpeaking?: boolean;
  ttsStatus?: "idle" | "loading" | "playing" | "paused";
  ttsAvailable?: boolean;
  /**
   * Selection state for export. `undefined` means selection is off entirely,
   * which is the normal case — the checkbox column only exists while the
   * operator is choosing what to take out, so a transcript is not permanently
   * fringed with controls nobody uses.
   */
  selected?: boolean;
  onToggleSelected?: (messageId: string) => void;
}

/**
 * Exported for its tests, like `AgentAppearanceSection` on the users page:
 * mounting `ChatPage` to reach it would mean standing up a session, a selected
 * agent and a streaming transcript to assert two lines of avatar selection.
 */
export const MessageBubble = memo(function MessageBubble({ message, usageFooter, agentId, agentName, agentAvatarSrc, agentEmoji, userName, userEmoji, userAvatarSrc, onCopy, copied, onSpeak, isSpeaking, ttsStatus, ttsAvailable, selected, onToggleSelected }: MessageBubbleProps) {
  const { t } = useTranslation();
  const isUser = message.role === "user";
  const isSystem = message.role === "system";
  const [thinkingExpanded, setThinkingExpanded] = useState(() => !(message.thinkingCollapsed ?? false));

  // Hooks must run for every message role. System messages skip the expensive
  // math plugin load while preserving a stable hook order.
  const displayContent = useMemo(() => {
    if (isUser || isSystem) return message.content;
    return message.content
      .replace(/<tool_call>[\s\S]*?<\/tool_call>/g, "")
      .replace(/<\/?tool_calls?>/g, "")
      .trim();
  }, [isSystem, isUser, message.content]);
  const mathPlugins = useMathPlugins(isSystem ? "" : displayContent);

  if (isSystem) {
    const isMultiLine = message.content.includes("\n");
    if (isMultiLine) {
      return (
        <div className="flex justify-start py-2">
          <div className="max-w-[min(90%,56ch)] text-xs text-text-dim/70 [&_code]:text-brand [&_code]:font-mono [&_ul]:space-y-1 [&_ul>li]:list-none [&_ul>li]:flex [&_ul>li]:gap-2">
            <MarkdownContent>{message.content}</MarkdownContent>
          </div>
        </div>
      );
    }
    return (
      <div className="flex justify-center py-6">
        <div className="flex items-center gap-4">
          <div className="h-px w-16 bg-linear-to-r from-transparent to-border-subtle" />
          <span className="text-[10px] font-medium text-text-dim/40 tracking-[0.2em] uppercase">{message.content}</span>
          <div className="h-px w-16 bg-linear-to-l from-transparent to-border-subtle" />
        </div>
      </div>
    );
  }

  const selectable = onToggleSelected !== undefined;

  return (
    <motion.div
      className={`flex items-start gap-2 ${isUser ? "justify-end" : "justify-start"}`}
      variants={messageIn}
      initial="initial"
      animate="animate"
    >
      {/*
        The checkbox only exists while the operator is choosing what to export.
        A transcript permanently fringed with controls nobody uses is worse
        than one extra click to start selecting, and `print:hidden` keeps it
        out of the paper copy.
      */}
      {selectable && (
        <label className="mt-1 shrink-0 cursor-pointer print:hidden">
          <input
            type="checkbox"
            checked={selected ?? false}
            onChange={() => onToggleSelected?.(message.id)}
            aria-label={t("chat.export_select_message", { defaultValue: "Include this message in the export" })}
            className="h-3.5 w-3.5 accent-brand"
          />
        </label>
      )}
      <div className={`flex flex-col min-w-0 w-fit max-w-[90%] sm:max-w-[min(75%,70ch)] ${isUser ? "items-end" : "items-start"}`}>
        {/* Avatar + name */}
        <div className={`flex items-center gap-2 mb-1.5 ${isUser ? "self-end flex-row-reverse" : "self-start"}`}>
          {/* Both sides are real. The user's keeps the generic person icon when there is nobody to name — `whoami` still in flight, failed, or answering with the synthetic `root` that stands in for no user at all; otherwise it draws their image, then their emoji, then their initials. Both sides take an object URL that `ChatPage` resolved once and handed to every bubble. */}
          {isUser ? (
            userName ? (
              <Avatar
                src={userAvatarSrc}
                emoji={userEmoji}
                fallback={userName}
                size="sm"
              />
            ) : (
              <div className="h-8 w-8 shrink-0 grid place-items-center rounded-full bg-brand text-white shadow-sm">
                <User className="h-3.5 w-3.5" />
              </div>
            )
          ) : agentId ? (
            <AgentAvatar
              agentId={agentId}
              resolvedSrc={agentAvatarSrc}
              emoji={agentEmoji}
              fallback={agentName ?? t("chat.bot")}
              size="sm"
            />
          ) : (
            <div className="h-8 w-8 shrink-0 grid place-items-center rounded-full bg-surface border border-border-subtle">
              <Bot className="h-3.5 w-3.5 text-brand" />
            </div>
          )}
          <span className={`text-[11px] font-bold uppercase tracking-wider ${isUser ? "text-brand" : "text-text-dim"}`}>
            {isUser ? t("chat.you") : t("chat.bot")}
          </span>
        </div>

        {/* Thinking trace — collapsible, above tools */}
        {!isUser && message.thinking && message.thinking.trim().length > 0 && (
          <div className="w-full mb-1.5">
            <button
              type="button"
              onClick={() => setThinkingExpanded((v) => !v)}
              aria-expanded={thinkingExpanded}
              aria-controls={`thinking-block-${message.id}`}
              className="inline-flex items-center gap-1.5 px-2 py-1 rounded-md border border-border-subtle bg-surface text-[10px] font-medium text-text-dim hover:text-text hover:border-border transition-colors"
            >
              <Brain className="h-3 w-3" aria-hidden="true" />
              <span>{t("chat.thinking_label")}</span>
              <ChevronDown
                className={`h-3 w-3 transition-transform ${thinkingExpanded ? "rotate-180" : ""}`}
                aria-hidden="true"
              />
            </button>
            {thinkingExpanded && (
              <div
                id={`thinking-block-${message.id}`}
                role="region"
                aria-label={t("chat.thinking_label")}
                className="mt-1 px-3 py-2 rounded-lg border border-border-subtle bg-surface/50 text-[12px] leading-relaxed text-text-dim break-words prose-sm"
              >
                <MarkdownContent>{message.thinking ?? ""}</MarkdownContent>
              </div>
            )}
          </div>
        )}

        {/* Tool calls — an inline work log per assistant turn, open while it runs and folded to one line once it ends. */}
        {!isUser && message.tools && message.tools.length > 0 && (
          <TurnWorkLog
            tools={message.tools}
            startedAt={message.timestamp}
            completedAt={message.completedAt}
            running={message.isStreaming}
          />
        )}

        {!isUser && message.canvases && message.canvases.length > 0 && (
          <div className="w-full mb-1.5 flex flex-col gap-1.5">
            {message.canvases.map((canvas) => (
              <ChatCanvas key={canvas.id} canvas={canvas} />
            ))}
          </div>
        )}

        {/* Image attachments — rendered above the text bubble. Backend
            stores all uploaded files (image/audio/text/pdf) under the
            same `images` field of `AgentSessionMessage`; we still render
            non-image entries because text/pdf attachments are otherwise
            invisible in the transcript. */}
        {message.images && message.images.length > 0 && (
          <div className={`flex flex-wrap gap-2 mb-1.5 ${isUser ? "justify-end" : "justify-start"}`}>
            {message.images.map((img) => {
              const src = `/api/uploads/${encodeURIComponent(img.file_id)}`;
              const isImage = !img.content_type || img.content_type.startsWith("image/");
              if (isImage) {
                return (
                  <AuthenticatedImage
                    key={img.file_id}
                    src={src}
                    alt={img.filename || "attachment"}
                    className="block max-h-[240px] w-auto object-contain bg-main/30"
                    linkProps={{
                      target: "_blank",
                      rel: "noopener noreferrer",
                      className: "block rounded-lg overflow-hidden border border-border-subtle hover:border-brand/40 transition-colors max-w-[240px]",
                    }}
                  />
                );
              }
              const label = img.filename || img.file_id;
              return (
                <a
                  key={img.file_id}
                  href={src}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="inline-flex items-center gap-1.5 px-2 py-1 rounded-md border border-border-subtle bg-surface text-[11px] text-text hover:border-brand/40 transition-colors max-w-[220px]"
                >
                  <FileText className="h-3 w-3 text-text-dim shrink-0" />
                  <span className="truncate">{label}</span>
                </a>
              );
            })}
          </div>
        )}

        {/* Message content */}
        {(displayContent || isUser || message.isStreaming || message.error) && (
        <div className={`relative px-3.5 py-2.5 rounded-2xl text-sm leading-relaxed shadow-sm min-w-0 [overflow-wrap:anywhere] ${
          isUser
            ? "bg-brand text-white rounded-tr-md"
            : message.error
              ? "bg-error/10 border border-error/20 text-error rounded-tl-md"
              : "bg-surface border border-border-subtle rounded-tl-md"
        }`}>
          {message.isStreaming ? (
            displayContent ? (
              <Typewriter_v2 text={displayContent} speed={10} />
            ) : (
              <div className="flex items-center gap-1 py-0.5">
                <span className="w-1.5 h-1.5 bg-brand/60 rounded-full animate-bounce" style={{ animationDelay: "0ms" }} />
                <span className="w-1.5 h-1.5 bg-brand/60 rounded-full animate-bounce" style={{ animationDelay: "150ms" }} />
                <span className="w-1.5 h-1.5 bg-brand/60 rounded-full animate-bounce" style={{ animationDelay: "300ms" }} />
              </div>
            )
          ) : message.error ? (
            <div className="flex items-start gap-2">
              <AlertCircle className="h-4 w-4 shrink-0 mt-0.5" />
              <span>{message.error}</span>
            </div>
          ) : isUser ? (
            // `break-words` only splits on spaces, so a bare URL/token
            // long enough to overflow its parent used to push the whole
            // 75%-wide bubble out of frame. `overflow-wrap: anywhere` is
            // the standard safe-wrap value that only kicks in when the
            // word would otherwise overflow, so normal text is untouched.
            <p className="whitespace-pre-line [overflow-wrap:anywhere]">{displayContent}</p>
          ) : (
            // `diagrams` only here: this is the settled turn, where the fence
            // is complete. The streaming view renders through `Typewriter_v2`
            // and the thinking panel grows token by token, so a diagram in
            // either would be re-parsed and re-laid-out on every frame.
            <MarkdownContent
              remarkPlugins={mathPlugins.remarkPlugins}
              rehypePlugins={mathPlugins.rehypePlugins}
              diagrams
            >
              {displayContent}
            </MarkdownContent>
          )}
        </div>
        )}

        {/* Meta info + action buttons */}
        <div className={`flex items-center justify-between w-full mt-1.5 ${isUser ? "flex-row-reverse" : ""}`}>
          <div className="flex items-center gap-2 text-[10px] text-text-dim/50">
            <span>{formatMessageTimestamp(message.timestamp)}</span>
            {!message.isStreaming && usageFooter !== "off" && (() => {
              const showTokens = usageFooter === "full" || usageFooter === "tokens";
              const showCost = (usageFooter === "full" || usageFooter === "cost") && message.cost_usd !== undefined && message.cost_usd > 0;
              const hasInput = message.tokens?.input !== undefined && message.tokens.input > 0;
              const hasOutput = message.tokens?.output !== undefined && message.tokens.output > 0;
              if (!showTokens && !showCost) return null;
              if (showTokens && !hasInput && !hasOutput && !showCost) return null;
              const parts: string[] = [];
              if (showTokens && (hasInput || hasOutput)) parts.push(`${message.tokens?.input ?? 0} in, ${message.tokens?.output ?? 0} out`);
              if (showCost) parts.push(formatCost(message.cost_usd!));
              if (parts.length === 0) return null;
              return (
                <span className="px-1.5 py-0.5 rounded bg-brand/10 text-brand/70 font-mono text-[9px]">
                  {parts.join(" | ")}
                </span>
              );
            })()}
          </div>
          <div className="flex items-center gap-1">
            {!message.isStreaming && !message.error && message.role === "assistant" && ttsAvailable && onSpeak && (
              <button
                onClick={() => onSpeak(message.id, message.content)}
                className="h-6 w-6 rounded-md flex items-center justify-center text-text-dim/60 hover:text-brand hover:bg-surface-hover transition-colors"
                title={
                  ttsStatus === "loading" ? t("chat.tts_generating") :
                  isSpeaking && ttsStatus === "playing" ? t("chat.pause") :
                  isSpeaking && ttsStatus === "paused" ? t("chat.resume") :
                  t("chat.speak")
                }
                disabled={ttsStatus === "loading"}
              >
                {ttsStatus === "loading" && isSpeaking ? (
                  <Loader2 size={12} className="animate-spin" />
                ) : isSpeaking && ttsStatus === "playing" ? (
                  <Pause size={12} />
                ) : (
                  <Volume2 size={12} />
                )}
              </button>
            )}
            {!message.error && onCopy && (
              <button
                onClick={() => onCopy(message.id, message.content)}
                className={`h-6 w-6 rounded-md flex items-center justify-center transition-colors ${
                  copied
                    ? "text-success"
                    : "text-text-dim/60 hover:text-brand hover:bg-surface-hover"
                }`}
                title={copied ? t("chat.copied") : t("chat.copy")}
              >
                {copied ? <CheckCircle size={12} /> : <Copy size={12} />}
              </button>
            )}
          </div>
        </div>
        {message.memories_saved && message.memories_saved.length > 0 && (
          <div className="mt-1 flex flex-wrap gap-1">
            {message.memories_saved.map((m, i) => (
              <span key={i} className="text-[8px] px-1.5 py-0.5 rounded bg-warning/10 text-warning/70 truncate max-w-[200px]">
                {m}
              </span>
            ))}
          </div>
        )}
      </div>
    </motion.div>
  );
});

function AttachmentChip({ attachment, onRemove }: { attachment: PendingAttachment; onRemove: (localId: string) => void }) {
  const { t } = useTranslation();
  const isImage = attachment.contentType.startsWith("image/");
  const isError = attachment.status === "error";
  const isUploading = attachment.status === "uploading";
  // Once uploaded, prefer the served URL so the chip survives without
  // holding a blob URL — but during upload the local preview is all we
  // have, so fall through to it for images.
  const imageSrc = attachment.fileId
    ? `/api/uploads/${encodeURIComponent(attachment.fileId)}`
    : attachment.previewUrl;
  return (
    <div className={`group relative flex items-center gap-2 pl-1 pr-7 py-1 rounded-xl border text-[11px] max-w-[220px] ${
      isError
        ? "border-error/30 bg-error/5 text-error"
        : "border-border-subtle bg-surface"
    }`}>
      <div className="flex h-9 w-9 shrink-0 items-center justify-center overflow-hidden rounded-lg bg-main/40">
        {isImage && imageSrc ? (
          <AuthenticatedImage src={imageSrc} alt={attachment.filename} className="h-full w-full object-cover" />
        ) : (
          <FileText className="h-4 w-4 text-text-dim" />
        )}
      </div>
      <div className="flex-1 min-w-0">
        <div className="truncate font-medium text-text">{attachment.filename}</div>
        <div className="flex items-center gap-1 text-[10px] text-text-dim">
          {isUploading && <Loader2 className="h-3 w-3 animate-spin" />}
          <span className="truncate">
            {isUploading
              ? t("chat.attachment_uploading", { defaultValue: "Uploading…" })
              : isError
                ? (attachment.errorMessage ?? t("common.error"))
                : `${(attachment.size / 1024).toFixed(0)} KB`}
          </span>
        </div>
      </div>
      <button
        type="button"
        onClick={() => onRemove(attachment.localId)}
        title={t("chat.attachment_remove", { defaultValue: "Remove attachment" })}
        aria-label={t("chat.attachment_remove", { defaultValue: "Remove attachment" })}
        className="absolute right-1 top-1 h-5 w-5 rounded-md flex items-center justify-center text-text-dim/70 hover:text-text hover:bg-main"
      >
        <X className="h-3 w-3" />
      </button>
    </div>
  );
}

// Fallback for the server's `max_upload_size_bytes`, used only until `GET /api/config` resolves.
// The real value is read from the config query (#8181): hardcoding the mirror meant an operator who raised the cap to 100 MB still had the browser refuse at 10 MB, so the setting did nothing — the same failure the server-side layer ordering had, one floor up.
// Matches `default_max_upload_size_bytes()` in `librefang-types`; the backend still enforces the real limit.
const DEFAULT_MAX_ATTACHMENT_BYTES = 10 * 1024 * 1024;
// Types the agent loop currently consumes via
// `routes/agents.rs::resolve_attachments()`:
//   - image/* — passed inline as base64 image blocks
//   - application/pdf — text-extracted via pdf-extract
//   - text-like files (text/*, JSON, YAML, TOML, code/data extensions) —
//     read as UTF-8 and inlined as a text block, truncated at 200K chars
// audio/* is accepted by `/upload` (auto-transcribed via the media engine)
// but the transcription path returns a stub today, so it's left out here.
//
// Extensions in the accept attribute are needed because browsers commonly
// set empty / `application/octet-stream` for code files like .rs / .py.
const PDF_MIME = "application/pdf";
const TEXT_LIKE_EXTENSIONS = [
  // Plain text & docs
  ".txt", ".md", ".markdown", ".rst", ".csv", ".tsv", ".log",
  // Config & data
  ".json", ".yaml", ".yml", ".toml", ".xml", ".ini", ".conf", ".cfg", ".env", ".properties",
  // Web
  ".html", ".htm", ".css", ".scss", ".sass", ".less",
  // JS/TS family
  ".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs", ".vue", ".svelte",
  // Other languages
  ".py", ".rs", ".go", ".java", ".kt", ".kts", ".swift", ".scala", ".clj", ".ex", ".exs",
  ".c", ".cpp", ".cc", ".cxx", ".h", ".hpp", ".hh", ".m", ".mm",
  ".rb", ".php", ".pl", ".lua", ".r", ".jl", ".dart", ".zig", ".nim",
  // Shell
  ".sh", ".bash", ".zsh", ".fish", ".ps1",
  // Query / schema
  ".sql", ".graphql", ".gql", ".proto",
  // Notebooks
  ".ipynb",
];
const TEXT_LIKE_MIMES = [
  "text/*",
  "application/json",
  "application/xml",
  "application/yaml",
  "application/x-yaml",
  "application/toml",
  "application/x-toml",
  "application/x-ipynb+json",
  "application/javascript",
  "application/x-javascript",
  "application/typescript",
  "application/sql",
  "application/graphql",
];
const ATTACHMENT_ACCEPT = [
  "image/png", "image/jpeg", "image/webp", "image/gif",
  PDF_MIME,
  ...TEXT_LIKE_MIMES,
  ...TEXT_LIKE_EXTENSIONS,
].join(",");

const isImageMime = (mime: string) => mime.startsWith("image/");
const isPdfMime = (mime: string) => mime === PDF_MIME;
const isTextLikeMime = (mime: string) => {
  if (mime.startsWith("text/")) return true;
  return TEXT_LIKE_MIMES.includes(mime);
};
const hasTextLikeExtension = (filename: string) => {
  const lower = filename.toLowerCase();
  return TEXT_LIKE_EXTENSIONS.some(ext => lower.endsWith(ext));
};
const isSupportedFile = (file: File) =>
  isImageMime(file.type)
  || isPdfMime(file.type)
  || isTextLikeMime(file.type)
  || hasTextLikeExtension(file.name);

interface PendingAttachment {
  /** Stable client id used to track this entry across upload state changes. */
  localId: string;
  filename: string;
  size: number;
  contentType: string;
  /** Local preview URL for images while the upload is in flight. */
  previewUrl?: string;
  status: "uploading" | "ready" | "error";
  /** Set on `status === "ready"`; absent until the server returns. */
  fileId?: string;
  errorMessage?: string;
}

// Collapsed banner surfacing the LLM-generated compaction summary above kept
// messages. Click-to-expand reveals the full summary text; collapsed by default
// because it can be long and the kept messages are what the user cares about.
function CompactionSummaryBanner({ summary, isCompacting }: { summary: string | null; isCompacting: boolean }) {
  const { t } = useTranslation();
  const [expanded, setExpanded] = useState(false);
  if (isCompacting) {
    return (
      <div className="flex items-center gap-2 px-3 py-2 rounded-xl bg-brand/10 border border-brand/20 text-xs text-brand font-medium">
        <Loader2 className="h-3.5 w-3.5 animate-spin shrink-0" />
        <span>{t("chat.compacting_session", { defaultValue: "Compacting session…" })}</span>
      </div>
    );
  }
  if (!summary) return null;
  return (
    <div className="rounded-xl border border-border-subtle bg-surface-raised overflow-hidden">
      <button
        type="button"
        onClick={() => setExpanded(v => !v)}
        className="w-full flex items-center gap-2 px-3 py-2 text-xs font-semibold text-text-dim hover:text-text transition-colors text-left"
      >
        <Brain className="h-3.5 w-3.5 shrink-0" />
        <span className="flex-1">{t("chat.session_summary_compacted", { defaultValue: "Session summary (older messages compacted)" })}</span>
        <ChevronDown className={`h-3.5 w-3.5 shrink-0 transition-transform ${expanded ? "rotate-180" : ""}`} />
      </button>
      {expanded && (
        <div className="px-3 pb-3 pt-0 text-xs text-text-dim whitespace-pre-wrap border-t border-border-subtle">
          {summary}
        </div>
      )}
    </div>
  );
}

const CONTEXT_LIMIT_CODES = new Set(["context_length_exceeded"]);
const SEMANTIC_ERROR_CODE = /^[a-z][a-z0-9_-]*$/;
const GENERIC_HTTP_ERROR_CODE = /^http_\d+$/;

// Backward compatibility for daemons that predate structured WS error codes.
const CONTEXT_LIMIT_PATTERNS = [
  "context window",
  "context_window",
  "context length",
  "context_length",
  "context length exceeded",
  "context_length_exceeded",
  "maximum context",
  "max context",
  // Canonical phrase the kernel collapses provider context-overflow errors to.
  "context is full",
  "input_too_long",
  "prompt_too_long",
  "request_too_long",
  "string too long",
  "prompt is too long",
  "input is too long",
  "request is too long",
  "request too long",
  "exceeds the maximum allowed tokens",
  "exceeds maximum context",
  "reduce the length",
];

// Explicit non-context failures from older WS/HTTP surfaces.
// These must win over positive substring matches because a budget message may explain that it is "not a full context window".
const NON_CONTEXT_LIMIT_PATTERNS = [
  "usage budget",
  "spending/usage cap",
  "/compact will not help",
  "resource quota exceeded",
  "budget exceeded",
  "token limit would be exceeded",
  "token burst limit",
  "rate limit",
  "rate_limit",
  "rate limited",
  "too many requests",
  "http 429",
  "exceeded your quota",
];

export function isContextLimitError(
  text: string | undefined | null,
  code?: string | null,
): boolean {
  if (code) {
    const normalizedCode = code.trim().toLowerCase();
    if (CONTEXT_LIMIT_CODES.has(normalizedCode)) return true;
    // A daemon-supplied semantic code is authoritative: only explicit context codes may show the context banner.
    // Generic HTTP_<status> codes and legacy flat error strings still use the text fallback for compatibility with older daemons.
    if (
      SEMANTIC_ERROR_CODE.test(normalizedCode) &&
      !GENERIC_HTTP_ERROR_CODE.test(normalizedCode)
    ) return false;
  }
  if (!text) return false;
  const lowered = text.toLowerCase();
  if (NON_CONTEXT_LIMIT_PATTERNS.some((p) => lowered.includes(p))) return false;
  return CONTEXT_LIMIT_PATTERNS.some((p) => lowered.includes(p));
}

function LimitReachedBanner({ onNewSession, creating }: { onNewSession: () => void; creating: boolean }) {
  const { t } = useTranslation();
  return (
    <div className="rounded-xl border border-warning/30 bg-warning/10 px-4 py-3" role="status">
      <div className="flex items-start gap-3">
        <AlertCircle className="h-4 w-4 shrink-0 mt-0.5 text-warning" aria-hidden="true" />
        <div className="flex-1 min-w-0">
          <p className="text-sm font-semibold text-warning">{t("chat.limit_reached_title")}</p>
          <p className="mt-1 text-xs text-text-dim leading-relaxed">{t("chat.limit_reached_desc")}</p>
          <button
            type="button"
            onClick={onNewSession}
            disabled={creating}
            className="mt-2.5 inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-warning/20 hover:bg-warning/30 text-warning text-xs font-semibold transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
          >
            {creating ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" aria-hidden="true" />
            ) : (
              <Plus className="h-3.5 w-3.5" aria-hidden="true" />
            )}
            <span>{t("chat.limit_reached_action")}</span>
          </button>
        </div>
      </div>
    </div>
  );
}

// Input box - with shortcut hints
function ChatInput({ agentId, onSend, onStop, isStreaming, disabled, inputDisabled, placeholder, authMissing, authStatus, providerName, supportsThinking, sttAvailable, reasoningEfforts, modelName, sessionReasoningEffort, onPinReasoning, onUnpinReasoning, reasoningPinPending, reasoningPinError, canPinReasoning }: { agentId: string; onSend: (msg: string, attachments?: ChatAttachment[]) => void; onStop?: () => void; isStreaming?: boolean; disabled: boolean; inputDisabled?: boolean; placeholder: string; authMissing?: boolean; authStatus?: string; providerName?: string; supportsThinking?: boolean; sttAvailable?: boolean; reasoningEfforts?: string[]; modelName?: string; sessionReasoningEffort?: string | null; onPinReasoning?: (level: string) => void; onUnpinReasoning?: () => void; reasoningPinPending?: boolean; reasoningPinError?: string | null; canPinReasoning?: boolean }) {
  const { t } = useTranslation();
  const [message, setMessage] = useState("");
  const [activeIndex, setActiveIndex] = useState(-1);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const [attachments, setAttachments] = useState<PendingAttachment[]>([]);
  const [isDropping, setIsDropping] = useState(false);
  const dragDepthRef = useRef(0);
  const uploadMutation = useUploadAgentFile();
  // Same query key as the page-level `useFullConfig`, so this shares one cache entry and one refetch rather than issuing a second request.
  const configQuery = useFullConfig();
  const serverUploadCap = (configQuery.data as Record<string, unknown> | undefined)?.max_upload_size_bytes;
  // While `configQuery` is still in flight, `serverUploadCap` is undefined — falling back to
  // `DEFAULT_MAX_ATTACHMENT_BYTES` there would enforce the 10 MB mirror as if it were the real
  // cap for the first few hundred ms of every page load, refusing files a raised
  // `max_upload_size_bytes` allows. The server enforces the real limit regardless, so it's safe
  // to not refuse locally until the cap is actually known.
  const maxAttachmentBytes = typeof serverUploadCap === "number"
    ? serverUploadCap
    : configQuery.isSuccess
      ? DEFAULT_MAX_ATTACHMENT_BYTES
      : Number.POSITIVE_INFINITY;
  const deepThinking = useUIStore((s) => s.deepThinking);
  const showThinkingProcess = useUIStore((s) => s.showThinkingProcess);
  const setDeepThinking = useUIStore((s) => s.setDeepThinking);
  const setShowThinkingProcess = useUIStore((s) => s.setShowThinkingProcess);
  const nextReasoningEffort = useUIStore((s) => s.nextReasoningEffort);
  const setNextReasoningEffort = useUIStore((s) => s.setNextReasoningEffort);

  const voiceInput = useVoiceInput(useCallback((text: string) => {
    setMessage((prev) => (prev ? prev + " " + text : text));
  }, []));

  // ── Slash command completion ──────────────────────────────────────────────
  const isSlashPrefix = message.startsWith("/") && !message.includes(" ");
  const isModelArg = /^\/model\s/i.test(message);

  const { data: chatCommands, isPending: commandsPending } = useChatCommands();

  // A slash command typed before the catalog lands would be sent to the agent
  // as plain text, because the list that identifies it as a command has not
  // arrived yet — burning tokens on a prompt like `/goal ship it` and
  // answering with nonsense. The hard-coded array this replaced was there on
  // the first frame, so blocking the send is what preserves that guarantee
  // without reintroducing a second copy of the catalog.
  //
  // Derived, not stateful: it appears the moment a `/` is typed inside the
  // window and clears itself when the query resolves. See
  // `shouldHoldSlashSend` for why a failed fetch is deliberately not held.
  const commandsLoading = shouldHoldSlashSend(message, commandsPending);

  const filteredCmds = useMemo(
    () => isSlashPrefix
      ? menuCommands(chatCommands).filter(c => c.cmd.startsWith(message.toLowerCase()))
      : [],
    [chatCommands, isSlashPrefix, message],
  );

  const modelQuery = useModels({}, { enabled: isModelArg });

  const modelArg = isModelArg ? message.slice(message.indexOf(" ") + 1).toLowerCase() : "";
  const filteredModels = useMemo(() => {
    if (!isModelArg || !modelQuery.data?.models) return [];
    const all = modelQuery.data.models;
    const q = modelArg.trim();
    const matched = q
      ? all.filter(m =>
          m.id.toLowerCase().includes(q) ||
          m.provider.toLowerCase().includes(q) ||
          (m.display_name || "").toLowerCase().includes(q),
        )
      : all;
    return matched.slice(0, 12);
  }, [isModelArg, modelQuery.data, modelArg]);

  const hasDropdown = (isSlashPrefix && filteredCmds.length > 0) || (isModelArg && filteredModels.length > 0);
  const dropdownLen = isSlashPrefix ? filteredCmds.length : filteredModels.length;

  // Reset selection when list changes
  useEffect(() => { setActiveIndex(-1); }, [message]);

  const selectCmd = useCallback((c: ChatCommand) => {
    if (c.no_args) {
      onSend(c.cmd);
      setMessage("");
    } else {
      setMessage(c.cmd + " ");
      setTimeout(() => textareaRef.current?.focus(), 0);
    }
  }, [onSend]);

  const selectModel = useCallback((m: ModelItem) => {
    onSend(`/model ${m.provider}/${m.id}`);
    setMessage("");
  }, [onSend]);

  const handleKeyDown = useCallback((e: React.KeyboardEvent<HTMLTextAreaElement>) => {
    if (!hasDropdown) return;
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setActiveIndex(i => Math.min(i + 1, dropdownLen - 1));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setActiveIndex(i => Math.max(i - 1, 0));
    } else if (e.key === "Escape") {
      e.preventDefault();
      setMessage("");
    } else if ((e.key === "Enter" || e.key === "Tab") && activeIndex >= 0) {
      e.preventDefault();
      if (isSlashPrefix) selectCmd(filteredCmds[activeIndex]);
      else if (isModelArg) selectModel(filteredModels[activeIndex]);
    }
  }, [hasDropdown, dropdownLen, activeIndex, isSlashPrefix, isModelArg, filteredCmds, filteredModels, selectCmd, selectModel]);

  // ─────────────────────────────────────────────────────────────────────────
  // ── Attachment upload pipeline ────────────────────────────────────────────

  const enqueueFiles = useCallback((files: File[]) => {
    if (!agentId || files.length === 0) return;
    for (const file of files) {
      const localId = `att-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
      const tooLarge = file.size > maxAttachmentBytes;
      const isImage = isImageMime(file.type);
      // Local preview only makes sense for images; PDFs render as a file chip.
      const previewUrl = isImage ? URL.createObjectURL(file) : undefined;
      // Drop/paste bypasses <input accept>, so we still enforce the
      // supported-type check here — anything else would upload but the agent
      // loop would silently discard it.
      if (!isSupportedFile(file)) {
        setAttachments(prev => [...prev, {
          localId,
          filename: file.name,
          size: file.size,
          contentType: file.type || "application/octet-stream",
          previewUrl,
          status: "error",
          errorMessage: t("chat.attachment_unsupported_type", { defaultValue: "Unsupported file type. Allowed: images, PDF, and common text/code files." }),
        }]);
        continue;
      }
      if (tooLarge) {
        setAttachments(prev => [...prev, {
          localId,
          filename: file.name,
          size: file.size,
          contentType: file.type || "application/octet-stream",
          previewUrl,
          status: "error",
          errorMessage: t("chat.attachment_too_large", { max: formatBytes(maxAttachmentBytes), defaultValue: "File too large (max {{max}})" }),
        }]);
        continue;
      }
      setAttachments(prev => [...prev, {
        localId,
        filename: file.name,
        size: file.size,
        contentType: file.type || "application/octet-stream",
        previewUrl,
        status: "uploading",
      }]);
      uploadMutation.mutate({ agentId, file }, {
        onSuccess: (result) => {
          setAttachments(prev => prev.map(a =>
            a.localId === localId
              ? { ...a, status: "ready" as const, fileId: result.file_id, contentType: result.content_type || a.contentType }
              : a
          ));
        },
        onError: (err) => {
          const msg = err instanceof Error ? err.message : t("common.error");
          setAttachments(prev => prev.map(a =>
            a.localId === localId
              ? { ...a, status: "error" as const, errorMessage: msg }
              : a
          ));
        },
      });
    }
  }, [agentId, maxAttachmentBytes, uploadMutation, t]);

  // Revoke any object URLs we created when the component unmounts so we
  // don't leak memory in a long-lived chat session. We mirror `attachments`
  // into a ref because the cleanup runs on unmount and would otherwise
  // capture the empty initial state from first render.
  const attachmentsRef = useRef<PendingAttachment[]>([]);
  useEffect(() => {
    attachmentsRef.current = attachments;
  }, [attachments]);
  useEffect(() => {
    return () => {
      attachmentsRef.current.forEach(a => { if (a.previewUrl) URL.revokeObjectURL(a.previewUrl); });
    };
  }, []);

  const removeAttachment = useCallback((localId: string) => {
    setAttachments(prev => {
      const target = prev.find(a => a.localId === localId);
      if (target?.previewUrl) URL.revokeObjectURL(target.previewUrl);
      return prev.filter(a => a.localId !== localId);
    });
  }, []);

  const handleFilePick = useCallback((e: React.ChangeEvent<HTMLInputElement>) => {
    const list = e.target.files;
    if (list && list.length > 0) {
      enqueueFiles(Array.from(list));
    }
    // Reset value so the same file can be re-picked after removal.
    e.target.value = "";
  }, [enqueueFiles]);

  const handlePaste = useCallback((e: React.ClipboardEvent<HTMLTextAreaElement>) => {
    const items = e.clipboardData?.items;
    if (!items) return;
    const files: File[] = [];
    for (const item of items) {
      if (item.kind === "file") {
        const f = item.getAsFile();
        if (f) files.push(f);
      }
    }
    if (files.length > 0) {
      e.preventDefault();
      enqueueFiles(files);
    }
  }, [enqueueFiles]);

  const handleDragEnter = useCallback((e: React.DragEvent) => {
    if (!e.dataTransfer?.types.includes("Files")) return;
    dragDepthRef.current += 1;
    setIsDropping(true);
  }, []);
  const handleDragOver = useCallback((e: React.DragEvent) => {
    if (e.dataTransfer?.types.includes("Files")) {
      e.preventDefault();
    }
  }, []);
  const handleDragLeave = useCallback(() => {
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
    if (dragDepthRef.current === 0) setIsDropping(false);
  }, []);
  const handleDrop = useCallback((e: React.DragEvent) => {
    if (!e.dataTransfer?.files || e.dataTransfer.files.length === 0) return;
    e.preventDefault();
    dragDepthRef.current = 0;
    setIsDropping(false);
    enqueueFiles(Array.from(e.dataTransfer.files));
  }, [enqueueFiles]);

  // ─────────────────────────────────────────────────────────────────────────

  const anyUploading = attachments.some(a => a.status === "uploading");
  const readyAttachments = attachments.filter(a => a.status === "ready" && a.fileId);
  const hasSendableAttachments = readyAttachments.length > 0;

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    if (effectiveDisabled || anyUploading) return;
    if (!message.trim() && !hasSendableAttachments) return;
    // Hold the send rather than letting the command through as a prompt. The
    // typed text is kept so the user only has to press Enter again.
    if (commandsLoading) return;
    // Slash commands bypass the LLM send path (they're handled in
    // useChatMessages.sendMessage), so they cannot carry attachments.
    // Preserve the chips through a slash so the user doesn't silently lose
    // their uploads when they run e.g. `/info` with an image already queued.
    const isSlashCommand = message.trim().startsWith("/");
    const payload: ChatAttachment[] | undefined = (!isSlashCommand && hasSendableAttachments)
      ? readyAttachments.map(a => ({
          file_id: a.fileId!,
          filename: a.filename,
          content_type: a.contentType,
        }))
      : undefined;
    onSend(message, payload);
    setMessage("");
    if (!isSlashCommand) {
      // Revoke previews and clear the strip — the optimistic user bubble
      // already references fileIds via /api/uploads/{id}, so we don't need
      // the local blob URLs anymore.
      attachments.forEach(a => { if (a.previewUrl) URL.revokeObjectURL(a.previewUrl); });
      setAttachments([]);
    }
  };

  useEffect(() => {
    if (textareaRef.current) {
      textareaRef.current.style.height = "auto";
      textareaRef.current.style.height = Math.min(textareaRef.current.scrollHeight, 150) + "px";
    }
  }, [message]);

  const effectiveDisabled = disabled || !!authMissing;
  // Both the textarea and the send button unlock on `typing:stop` (`disabled` and `inputDisabled` both track `isStreaming`).
  // The `response` frame still arrives later; the daemon echoes our `message_id` on it, and the foreign-terminal router in `handleMessage` binds it to the bubble that owns it even when a newer turn has already replaced the listener (#6390) — so the send-button gate does not need to wait for it.
  const textareaDisabled = (inputDisabled ?? disabled) || !!authMissing;

  return (
    <form
      onSubmit={handleSubmit}
      className={`relative space-y-2 ${isDropping ? "ring-2 ring-brand/40 rounded-2xl" : ""}`}
      onDragEnter={handleDragEnter}
      onDragOver={handleDragOver}
      onDragLeave={handleDragLeave}
      onDrop={handleDrop}
    >
      {isDropping && (
        <div className="pointer-events-none absolute inset-0 z-10 flex items-center justify-center rounded-2xl bg-brand/5 border border-dashed border-brand/40 text-xs font-medium text-brand">
          {t("chat.attachment_drop_hint", { defaultValue: "Drop to attach" })}
        </div>
      )}
      <input
        ref={fileInputRef}
        type="file"
        multiple
        accept={ATTACHMENT_ACCEPT}
        onChange={handleFilePick}
        className="hidden"
      />
      {/* Pending / uploaded attachment chips */}
      {attachments.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {attachments.map(att => (
            <AttachmentChip key={att.localId} attachment={att} onRemove={removeAttachment} />
          ))}
        </div>
      )}
      {/* Auth missing warning */}
      {authMissing && (
        <div className="flex items-center gap-2 rounded-xl border border-warning/30 bg-warning/5 px-4 py-2.5 text-sm text-warning">
          <AlertCircle className="h-4 w-4 shrink-0" />
          <span>{authStatus === "local_offline"
            ? t("chat.provider_offline", { provider: providerName || "unknown" })
            : t("chat.auth_missing", { provider: providerName || "unknown" })}</span>
        </div>
      )}
      {/* Slash command catalog still in flight — send is held, not swallowed */}
      {commandsLoading && (
        <div className="flex items-center gap-2 rounded-xl border border-border-subtle bg-surface px-4 py-2.5 text-sm text-text-dim">
          <Loader2 className="h-4 w-4 shrink-0 animate-spin" />
          <span>{t("chat.commands_loading")}</span>
        </div>
      )}
      {/* Slash command autocomplete */}
      {isSlashPrefix && filteredCmds.length > 0 && (
        <div className="rounded-xl border border-border-subtle bg-surface shadow-lg p-1 mb-1">
          {filteredCmds.map((c, i) => (
            <button key={c.cmd} type="button"
              onClick={() => selectCmd(c)}
              className={`w-full flex items-center gap-2 px-3 py-1.5 rounded-lg text-left transition-colors ${i === activeIndex ? "bg-main" : "hover:bg-main"}`}>
              <span className="text-xs font-mono font-bold text-brand">{c.cmd}</span>
              {c.args_hint && <span className="text-[10px] font-mono text-text-dim/60">{c.args_hint}</span>}
              <span className="text-[10px] text-text-dim ml-auto">{commandLabel(t, c)}</span>
            </button>
          ))}
        </div>
      )}
      {/* /model second-level model completion */}
      {isModelArg && filteredModels.length > 0 && (
        <div className="rounded-xl border border-border-subtle bg-surface shadow-lg p-1 mb-1 max-h-48 overflow-y-auto">
          {filteredModels.map((m, i) => (
            <button key={`${m.provider}/${m.id}`} type="button"
              onClick={() => selectModel(m)}
              className={`w-full flex items-center gap-2 px-3 py-1.5 rounded-lg text-left transition-colors ${i === activeIndex ? "bg-main" : "hover:bg-main"}`}>
              <span className="text-xs font-mono font-bold text-brand">{m.provider}</span>
              <span className="text-xs font-mono text-text">/</span>
              <span className="text-xs font-mono text-text">{m.id}</span>
              {m.display_name && <span className="text-[10px] text-text-dim ml-auto truncate max-w-[120px]">{m.display_name}</span>}
            </button>
          ))}
        </div>
      )}
      {/* Thinking mode toggles — only shown when the model supports thinking */}
      {supportsThinking && (
      <div className="flex items-center gap-2 flex-wrap">
        <button
          type="button"
          onClick={() => setDeepThinking(!deepThinking)}
          title={t("chat.deep_thinking_hint")}
          className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border text-[11px] font-medium transition-colors ${
            deepThinking
              ? "border-brand/40 bg-brand/10 text-brand"
              : "border-border-subtle bg-surface text-text-dim hover:text-text hover:border-border"
          }`}
        >
          <Brain className="h-3 w-3" />
          <span>{t("chat.deep_thinking")}</span>
        </button>
        <button
          type="button"
          onClick={() => setShowThinkingProcess(!showThinkingProcess)}
          title={t("chat.show_thinking_hint")}
          className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border text-[11px] font-medium transition-colors ${
            showThinkingProcess
              ? "border-brand/40 bg-brand/10 text-brand"
              : "border-border-subtle bg-surface text-text-dim hover:text-text hover:border-border"
          }`}
        >
          {showThinkingProcess ? <Eye className="h-3 w-3" /> : <EyeOff className="h-3 w-3" />}
          <span>{t("chat.show_thinking")}</span>
        </button>
        {/* Reasoning effort — the level the next message uses (one-shot) and the
            level pinned to the session. Sits with the thinking controls because
            it is the same decision at a finer grain. */}
        <ReasoningEffortMenu
          efforts={reasoningEfforts}
          modelName={modelName}
          nextReasoningEffort={nextReasoningEffort}
          sessionReasoningEffort={sessionReasoningEffort ?? null}
          onUseOnce={setNextReasoningEffort}
          onPin={canPinReasoning ? onPinReasoning : undefined}
          onUnpin={canPinReasoning ? onUnpinReasoning : undefined}
          pinPending={reasoningPinPending}
          pinError={reasoningPinError}
        />
      </div>
      )}
      <div className="flex gap-2 sm:gap-3 items-start">
        <div className="flex-1">
          <textarea
            ref={textareaRef}
            id={CHAT_COMPOSER_ID}
            value={message}
            onChange={(e) => setMessage(e.target.value)}
            onPaste={handlePaste}
            onKeyDown={(e) => {
              // Dropdown navigation takes priority
              if (hasDropdown) {
                handleKeyDown(e);
                if (e.defaultPrevented) return;
              }
              if (e.key === "Enter" && !e.shiftKey && !e.metaKey) {
                e.preventDefault();
                handleSubmit(e);
              }
            }}
            placeholder={voiceInput.isRecording ? t("chat.voice_recording") : voiceInput.isTranscribing ? t("chat.voice_transcribing") : placeholder}
            disabled={textareaDisabled}
            rows={1}
            className="w-full min-h-[44px] sm:min-h-[52px] max-h-[150px] rounded-2xl border border-border-subtle bg-surface px-3 sm:px-5 py-2.5 sm:py-3.5 text-sm focus:border-brand focus:ring-2 focus:ring-brand/10 outline-none resize-none placeholder:text-text-dim/40 shadow-sm"
          />
        </div>
        <button
          type="button"
          onClick={() => fileInputRef.current?.click()}
          disabled={!agentId || textareaDisabled}
          title={t("chat.attachment_add", { defaultValue: "Attach file" })}
          aria-label={t("chat.attachment_add", { defaultValue: "Attach file" })}
          className="group relative inline-flex items-center justify-center min-h-[44px] sm:min-h-[52px] px-3 sm:px-3.5 rounded-2xl font-bold text-sm transition-all duration-300 disabled:opacity-40 disabled:cursor-not-allowed bg-surface text-text-dim border border-border-subtle hover:text-text hover:border-border hover:-translate-y-0.5"
        >
          <Paperclip className="h-4 w-4" />
        </button>
        {voiceInput.isSupported && (
          <button
            type="button"
            onClick={sttAvailable ? voiceInput.toggleRecording : undefined}
            disabled={!sttAvailable || textareaDisabled || voiceInput.isTranscribing}
            title={!sttAvailable ? t("chat.voice_not_configured") : voiceInput.isRecording ? t("chat.voice_stop") : t("chat.voice_input")}
            className={`group relative inline-flex items-center justify-center min-h-[44px] sm:min-h-[52px] px-3 sm:px-3.5 rounded-2xl font-bold text-sm transition-all duration-300 disabled:opacity-40 disabled:cursor-not-allowed ${
              voiceInput.isRecording
                ? "bg-error/10 text-error border border-error/30 animate-pulse"
                : voiceInput.isTranscribing
                  ? "bg-warning/10 text-warning border border-warning/30"
                  : "bg-surface text-text-dim border border-border-subtle hover:text-text hover:border-border hover:-translate-y-0.5"
            }`}
          >
            {voiceInput.isRecording ? <MicOff className="h-4 w-4" /> : voiceInput.isTranscribing ? <Loader2 className="h-4 w-4 animate-spin" /> : <Mic className="h-4 w-4" />}
          </button>
        )}
        {isStreaming && onStop ? (
          <button
            type="button"
            onClick={onStop}
            title={t("chat.stop_hint")}
            className="group relative inline-flex items-center justify-center min-h-[44px] sm:min-h-[52px] px-3.5 sm:px-5 rounded-2xl bg-linear-to-r from-error to-error/90 text-white font-bold text-sm shadow-lg shadow-error/20 hover:shadow-error/40 hover:-translate-y-0.5 transition-all duration-300"
          >
            <Square className="h-4 w-4 fill-current" />
            <span className="absolute -top-8 right-0 bg-surface border border-border-subtle rounded-lg px-2 py-1 text-[10px] text-text-dim opacity-0 group-hover:opacity-100 transition-opacity whitespace-nowrap hidden sm:block">
              {t("chat.stop_hint")}
            </span>
          </button>
        ) : (
          <button
            type="submit"
            disabled={effectiveDisabled || anyUploading || commandsLoading || (!message.trim() && !hasSendableAttachments)}
            className="group relative inline-flex items-center justify-center min-h-[44px] sm:min-h-[52px] px-3.5 sm:px-5 rounded-2xl bg-linear-to-r from-brand to-brand/90 text-white font-bold text-sm shadow-lg shadow-brand/20 hover:shadow-brand/40 hover:-translate-y-0.5 transition-all duration-300 disabled:opacity-40 disabled:cursor-not-allowed disabled:hover:translate-y-0"
          >
            {anyUploading ? <Loader2 className="h-4 w-4 animate-spin" /> : <Send className="h-4 w-4" />}
            <span className="absolute -top-8 right-0 bg-surface border border-border-subtle rounded-lg px-2 py-1 text-[10px] text-text-dim opacity-0 group-hover:opacity-100 transition-opacity whitespace-nowrap hidden sm:block">
              {t("chat.send_hint")}
            </span>
          </button>
        )}
      </div>
    </form>
  );
}

// Context-window usage indicator — a small progress bar plus an
// "X / Y tokens (Z%)" label showing how full the live session context is.
// `Y` (the model window) and `pct` come from the dedicated
// /agents/{id}/session/context endpoint; the estimate is approximate
// (chars/4 heuristic), so the copy reads "roughly how full", not exact.
//
// Two-state UI: a skeleton bar while loading and nothing on error (the
// indicator is non-critical and must not surface a chat error). The server
// always resolves the window to a positive value (8192 fallback for an
// unknown model), so there is no zero-denominator case to hide.
function ContextUsageIndicator({ agentId, sessionId }: { agentId: string; sessionId?: string }) {
  const { t } = useTranslation();
  const query = useQuery(agentQueries.sessionContext(agentId, sessionId ?? null));

  if (query.isError) return null;

  if (!query.data) {
    // A disabled query (no sessionId) reports isLoading=false / data=undefined,
    // so guarding on isLoading would pin a permanent skeleton. Show the skeleton
    // only while a fetch is genuinely in flight; otherwise render nothing.
    if (!query.isFetching) return null;
    return (
      <div
        className="hidden md:flex items-center gap-2 text-xs text-text-dim/60"
        aria-hidden="true"
      >
        <div className="h-1.5 w-20 rounded-full bg-border-subtle/60 animate-pulse" />
      </div>
    );
  }

  const {
    used_tokens: used,
    max_context_tokens: max,
    max_context_tokens_assumed: assumed,
    pct,
    pressure,
  } = query.data;

  // Theme-token fill color stepped by pressure. Neutral (brand) until the
  // context is genuinely tight, then amber, then red. Dark-mode aware via
  // the CSS-variable-backed Tailwind tokens (no literal hex).
  const fillClass =
    pressure === "critical"
      ? "bg-error"
      : pressure === "high"
        ? "bg-warning"
        : "bg-brand";

  const clampedPct = Math.max(0, Math.min(100, pct));
  const label = t("chat.context_usage", {
    used: formatNumber(used),
    max: formatNumber(max),
    pct: clampedPct.toFixed(1),
  });
  const ariaLabel = t("chat.context_usage_aria", { pct: clampedPct.toFixed(1) });

  // The denominator is only as trustworthy as its source. When nothing knows
  // this model's window the server says so (`max_context_tokens_assumed`), and
  // the bar has to say so too — a percentage measured against a guessed 8192 is
  // what turns a conversation inside the model's real window into an overflow
  // the operator cannot explain. Refs #7774.
  const assumedLabel = assumed ? t("chat.context_usage_assumed") : "";
  const assumedDetail = assumed
    ? t("chat.context_usage_assumed_detail", { max: formatNumber(max) })
    : "";

  return (
    <div
      className="hidden md:flex items-center gap-2 text-xs text-text-dim/70"
      title={assumed ? `${label} — ${assumedDetail}` : label}
    >
      <div
        role="progressbar"
        aria-label={ariaLabel}
        aria-valuenow={Math.round(clampedPct)}
        aria-valuemin={0}
        aria-valuemax={100}
        className="h-1.5 w-20 rounded-full bg-border-subtle/60 overflow-hidden"
      >
        <div
          className={`h-full rounded-full transition-[width] duration-500 ${fillClass}`}
          style={{ width: `${clampedPct}%` }}
        />
      </div>
      <span className="hidden lg:inline tabular-nums whitespace-nowrap">{label}</span>
      {assumed && (
        <span
          className="hidden lg:inline whitespace-nowrap rounded px-1.5 py-0.5 bg-warning/15 text-warning"
          title={assumedDetail}
        >
          {assumedLabel}
        </span>
      )}
    </div>
  );
}

// Connection status bar with session dropdown
function ConnectionBar({ agentName, isLoading, messageCount, onClear, onExport, onStartExportSelection, wsConnected, modelName, modelProvider, sessions, activeSessionId, onSwitchSession, onNewSession, onDeleteSession, agentId, isHand, onModelChange, webSearchAugmentation, onWebSearchChange, webSearchAvailable, onOpenConfig, attached, attachedEventCount, onOpenMobileSheet }: {
  agentName: string; isLoading: boolean; messageCount: number; onClear: () => void; onExport: () => void;
  /** Enter the pick-messages mode. Absent means the surface does not offer it. */
  onStartExportSelection?: () => void; wsConnected?: boolean; modelName?: string; modelProvider?: string;
  sessions?: SessionListItem[]; activeSessionId?: string;
  onSwitchSession?: (sessionId: string) => void; onNewSession?: () => void; onDeleteSession?: (sessionId: string) => void;
  /** Target agent id for the model picker PATCH. */
  agentId: string;
  /** True if `agentId` refers to a hand-role agent. Routes the model PATCH
   *  to /hand-runtime-config so the HAND.toml-driven live manifest stays
   *  consistent with the override; also fans out `handKeys.details()`
   *  invalidation via the hook. */
  isHand?: boolean;
  onModelChange: () => void;
  webSearchAugmentation?: "off" | "auto" | "always"; onWebSearchChange?: (mode: "off" | "auto" | "always") => void;
  webSearchAvailable?: boolean;
  onOpenConfig: () => void;
  /** True while the multi-client SSE attach stream is open. */
  attached?: boolean;
  /** Number of SSE events received on the attach stream (for operator visibility). */
  attachedEventCount?: number;
  /** Mobile-only — opens the agent/session picker sheet. */
  onOpenMobileSheet?: () => void;
}) {
  const { t } = useTranslation();
  const [sessionOpen, setSessionOpen] = useState(false);
  const dropdownRef = useRef<HTMLDivElement>(null);

  // Model popover state
  const [modelOpen, setModelOpen] = useState(false);
  const modelRef = useRef<HTMLDivElement>(null);
  const [modelSearch, setModelSearch] = useState("");
  const [patchError, setPatchError] = useState<string | null>(null);
  const [patchPending, setPatchPending] = useState(false);
  const [optimisticModel, setOptimisticModel] = useState<string | null>(null);
  const [selectedProvider, setSelectedProvider] = useState<string>("");

  const hiddenModelKeys = useUIStore((s) => s.hiddenModelKeys);
  const hiddenSet = useMemo(() => new Set(hiddenModelKeys), [hiddenModelKeys]);
  // Route by role: hand agents go through the hand-runtime-config endpoint,
  // everyone else hits the standalone /config route. Both hooks share the
  // same AgentConfigPatch payload shape.
  const modelConfigMutation = usePatchAgentRuntimeConfig();
  const modelsQuery = useModels(
    { available: true },
    {
      enabled: modelOpen,
      // Model picker opens on demand; keep query idle until popover visible.
      // 5-minute staleTime avoids a network round-trip on every popover open —
      // available models change rarely in normal usage.
      staleTime: 5 * 60 * 1000,
    },
  );

  // Clear optimistic model once the real modelName catches up
  useEffect(() => {
    if (optimisticModel && modelName === optimisticModel) {
      setOptimisticModel(null);
    }
  }, [modelName, optimisticModel]);

  // Close session dropdown on outside click
  useEffect(() => {
    if (!sessionOpen) return;
    const handler = (e: MouseEvent) => {
      if (dropdownRef.current && !dropdownRef.current.contains(e.target as Node)) {
        setSessionOpen(false);
      }
    };
    document.addEventListener("mousedown", handler);
    return () => document.removeEventListener("mousedown", handler);
  }, [sessionOpen]);

  // Close model popover on outside click
  useEffect(() => {
    if (!modelOpen) return;
    const handler = (e: MouseEvent) => {
      if (modelRef.current && !modelRef.current.contains(e.target as Node)) {
        setModelOpen(false);
        setSelectedProvider("");
        setModelSearch("");
      }
    };
    document.addEventListener("mousedown", handler);
    return () => document.removeEventListener("mousedown", handler);
  }, [modelOpen]);

  const models = useMemo(() => modelsQuery.data?.models ?? [], [modelsQuery.data?.models]);
  const modelLoading = modelsQuery.isLoading || modelsQuery.isFetching;
  const modelFetchError = modelsQuery.error ? t("chat.unable_to_load_models") : null;
  const visibleModels = useMemo(() => filterVisible(models, hiddenSet), [models, hiddenSet]);

  // Unique providers derived from loaded models, sorted alphabetically
  const providers = useMemo(() => {
    const map = new Map<string, number>();
    for (const m of visibleModels) {
      map.set(m.provider, (map.get(m.provider) ?? 0) + 1);
    }
    return Array.from(map.entries())
      .map(([id, count]) => ({ id, count }))
      .sort((a, b) => a.id.localeCompare(b.id));
  }, [visibleModels]);

  // Models filtered by selected provider, then by search
  const filteredModels = useMemo(() => {
    let list = visibleModels;
    if (selectedProvider) {
      list = list.filter(m => m.provider === selectedProvider);
    }
    if (modelSearch) {
      const q = modelSearch.toLowerCase();
      list = list.filter(m => (m.id || "").toLowerCase().includes(q) || (m.display_name || "").toLowerCase().includes(q));
    }
    return list;
  }, [visibleModels, selectedProvider, modelSearch]);

  // Filter providers by search when in provider view
  const filteredProviders = useMemo(() => {
    if (!modelSearch) return providers;
    const q = modelSearch.toLowerCase();
    return providers.filter(p => p.id.toLowerCase().includes(q));
  }, [providers, modelSearch]);

  const chatScale = useUIStore((s) => s.chatScale);
  const setChatScale = useUIStore((s) => s.setChatScale);
  const scalePercent = Math.round(chatScale * 100);

  async function handleSelectModel(model: ModelItem) {
    const prev = optimisticModel ?? modelName ?? null;
    setOptimisticModel(model.id);
    setPatchPending(true);
    setPatchError(null);
    try {
      await modelConfigMutation.mutateAsync({
        agentId,
        isHand: isHand === true,
        config: { model: model.id, provider: model.provider },
      });
      setModelOpen(false);
      setSelectedProvider("");
      setModelSearch("");
      onModelChange(); // invalidates queries; useEffect clears optimisticModel when modelName catches up
    } catch {
      setOptimisticModel(prev);
      setPatchError(t("chat.model_update_failed"));
    } finally {
      setPatchPending(false);
    }
  }

  return (
    <div className="px-2 sm:px-4 py-2 sm:py-2.5 border-b border-border-subtle/50 bg-linear-to-r from-surface to-transparent flex items-center justify-between">
      <div className="flex items-center gap-2 sm:gap-3 min-w-0 flex-1">
        {onOpenMobileSheet && (
          <button
            type="button"
            onClick={onOpenMobileSheet}
            className="lg:hidden -ml-0.5 inline-flex h-8 w-8 items-center justify-center rounded-lg text-text-dim hover:text-brand hover:bg-surface-hover transition-colors shrink-0"
            aria-label={t("chat.open_agent_picker", { defaultValue: "Open agent picker" })}
          >
            <Menu className="h-4 w-4" />
          </button>
        )}
        <div className="relative hidden lg:block">
          <Wifi className="h-3.5 w-3.5 text-success" />
          <span className="absolute inset-0 rounded-full bg-success/30 animate-pulse" />
        </div>
        <span className="text-xs font-semibold text-success uppercase tracking-wide hidden lg:inline">{t("chat.secure_link")}</span>
        {wsConnected && (
          <Badge variant="brand" dot>
            <Zap className="h-2.5 w-2.5 mr-0.5" />
            {t("chat.ws_connected")}
          </Badge>
        )}
        {attached && (
          <Badge variant="brand" dot>
            <Eye className="h-2.5 w-2.5 mr-0.5" />
            {t("chat.session_attach_watching", { defaultValue: "Watching" })}
            {typeof attachedEventCount === "number" && attachedEventCount > 0
              ? ` (${attachedEventCount})`
              : ""}
          </Badge>
        )}
        <span className="text-text-dim/30 hidden lg:inline">&bull;</span>
        <span className="text-xs font-semibold text-text-main truncate">{agentName}</span>
        {isLoading && (
          <span className="ml-2 px-2 py-0.5 rounded-full bg-brand/10 text-brand text-[10px] font-medium animate-pulse">
            {wsConnected ? t("chat.ws_streaming") : t("chat.generating")}
          </span>
        )}
      </div>
      <div className="flex items-center gap-2">
        {/* Model switcher */}
        <div className="relative hidden sm:block" ref={modelRef}>
          <button
            onClick={() => { setModelOpen(v => { if (v) { setSelectedProvider(""); setModelSearch(""); } return !v; }); }}
            className="flex items-center gap-1 px-2 py-1 rounded-lg text-[10px] font-mono text-text-dim/50 hover:text-text hover:bg-surface-hover transition-colors truncate max-w-[200px]"
            title={t("chat.switch_model")}
          >
            <span className="truncate">{optimisticModel ?? modelName ?? t("chat.no_model")}</span>
            <ChevronDown className={`h-2.5 w-2.5 shrink-0 transition-transform ${modelOpen ? "rotate-180" : ""}`} />
          </button>
          {modelOpen && (
            <div className="absolute right-0 top-full mt-1 w-80 bg-surface border border-border-subtle rounded-xl shadow-xl z-50 overflow-hidden">
              {/* Header */}
              <div className="p-2 border-b border-border-subtle/50 flex items-center gap-2">
                {selectedProvider && (
                  <button
                    onClick={() => { setSelectedProvider(""); setModelSearch(""); }}
                    className="p-0.5 rounded hover:bg-surface-hover transition-colors"
                  >
                    <ArrowLeft className="h-3.5 w-3.5 text-text-dim" />
                  </button>
                )}
                <span className="text-[10px] font-semibold text-text-dim/50 uppercase tracking-wider px-1">
                  {selectedProvider || t("chat.select_provider", { defaultValue: "Select Provider" })}
                </span>
              </div>
              {/* Search */}
              <div className="p-2 border-b border-border-subtle/50">
                <input
                  autoFocus
                  type="text"
                  value={modelSearch}
                  onChange={e => setModelSearch(e.target.value)}
                  placeholder={selectedProvider ? t("chat.search_models") : t("chat.search_providers", { defaultValue: "Search providers..." })}
                  className="w-full px-2.5 py-1.5 text-xs rounded-lg bg-main border border-border-subtle focus:outline-none focus:border-brand"
                />
                {patchError && (
                  <p className="text-error text-[10px] mt-1.5 px-1">{patchError}</p>
                )}
              </div>
              <div className={`max-h-64 overflow-y-auto scrollbar-thin p-1.5 space-y-0.5 ${patchPending ? "pointer-events-none opacity-60" : ""}`}>
                {modelLoading && (
                  <div className="flex items-center gap-2 px-2.5 py-2 text-xs text-text-dim">
                    <Loader2 className="h-3 w-3 animate-spin" />
                    {t("chat.loading_models")}
                  </div>
                )}
                {modelFetchError && (
                  <div className="px-2.5 py-2 space-y-1.5">
                    <p className="text-xs text-error">{modelFetchError}</p>
                    <button
                      onClick={() => { void modelsQuery.refetch(); }}
                      className="text-[10px] text-brand hover:underline"
                    >
                      {t("chat.retry")}
                    </button>
                  </div>
                )}

                {/* Provider list view */}
                {!modelLoading && !modelFetchError && !selectedProvider && (() => {
                  // Use the agent's known provider (from props) to highlight the current provider.
                  // Falls back to scanning the model list only if the prop is unavailable.
                  const agentProvider = modelProvider || models.find(m => m.id === (optimisticModel ?? modelName))?.provider;
                  return (
                  <>
                    {filteredProviders.length === 0 && (
                      <p className="px-2.5 py-2 text-xs text-text-dim">{t("chat.no_models_found")}</p>
                    )}
                    {filteredProviders.map(p => {
                      const isCurrent = p.id === agentProvider;
                      return (
                        <div
                          key={p.id}
                          onClick={() => { setSelectedProvider(p.id); setModelSearch(""); }}
                          className={`flex items-center justify-between px-2.5 py-2 rounded-lg cursor-pointer transition-colors ${isCurrent ? "bg-brand/10 text-brand" : "hover:bg-surface-hover text-text-dim"}`}
                        >
                          <div className="flex items-center gap-2">
                            {isCurrent && <span className="w-1.5 h-1.5 rounded-full bg-success shrink-0" />}
                            <span className="text-xs font-medium">{p.id}</span>
                          </div>
                          <div className="flex items-center gap-1.5">
                            <span className="text-[10px] text-text-dim/40">{p.count} {p.count === 1 ? "model" : "models"}</span>
                            <ArrowRight className="h-3 w-3 text-text-dim/30" />
                          </div>
                        </div>
                      );
                    })}
                  </>
                  );
                })()}

                {/* Model list view (filtered by selected provider) */}
                {!modelLoading && !modelFetchError && selectedProvider && (
                  <>
                    {filteredModels.length === 0 && (
                      <p className="px-2.5 py-2 text-xs text-text-dim">{t("chat.no_models_found")}</p>
                    )}
                    {filteredModels.map(model => {
                      const isActive = model.id === (optimisticModel ?? modelName) && model.provider === selectedProvider;
                      return (
                        <div
                          key={`${model.provider}/${model.id}`}
                          onClick={() => { if (!isActive) handleSelectModel(model); }}
                          className={`flex items-center gap-2 px-2.5 py-2 rounded-lg cursor-pointer transition-colors ${isActive ? "bg-brand/10 text-brand" : "hover:bg-surface-hover text-text-dim"}`}
                        >
                          {isActive && patchPending
                            ? <Loader2 className="h-3 w-3 animate-spin shrink-0" />
                            : isActive && <span className="w-1.5 h-1.5 rounded-full bg-success shrink-0" />
                          }
                          <span className="text-xs font-medium truncate">{model.display_name || model.id}</span>
                        </div>
                      );
                    })}
                  </>
                )}
              </div>
            </div>
          )}
        </div>
        {/*
          Transcript size. Live, and remembered — the size that reads well on a
          27" panel wastes a 13" one, so this is a setting rather than a default
          someone picked once. It scales the transcript only; the composer and
          this header keep their own size, so shrinking the text never shrinks
          the controls you need to hit.
        */}
        <div className="hidden sm:flex items-center gap-0.5" data-testid="chat-scale-control">
          <button
            type="button"
            onClick={() => setChatScale(chatScale - CHAT_SCALE_STEP)}
            disabled={chatScale <= MIN_CHAT_SCALE}
            aria-label={t("chat.scale_decrease", { defaultValue: "Smaller text" })}
            title={t("chat.scale_current", { defaultValue: "Text size: {{percent}}%", percent: scalePercent })}
            className="inline-flex h-6 w-6 items-center justify-center rounded-md text-text-dim/60 hover:text-brand hover:bg-surface-hover transition-colors disabled:opacity-30 disabled:hover:text-text-dim/60 disabled:hover:bg-transparent"
          >
            <Minus className="h-3 w-3" />
          </button>
          <button
            type="button"
            onClick={() => setChatScale(DEFAULT_CHAT_SCALE)}
            aria-label={t("chat.scale_reset", { defaultValue: "Reset text size" })}
            title={t("chat.scale_current", { defaultValue: "Text size: {{percent}}%", percent: scalePercent })}
            className="px-1 text-[10px] font-mono tabular-nums text-text-dim/50 hover:text-brand transition-colors"
          >
            {scalePercent}%
          </button>
          <button
            type="button"
            onClick={() => setChatScale(chatScale + CHAT_SCALE_STEP)}
            disabled={chatScale >= MAX_CHAT_SCALE}
            aria-label={t("chat.scale_increase", { defaultValue: "Larger text" })}
            title={t("chat.scale_current", { defaultValue: "Text size: {{percent}}%", percent: scalePercent })}
            className="inline-flex h-6 w-6 items-center justify-center rounded-md text-text-dim/60 hover:text-brand hover:bg-surface-hover transition-colors disabled:opacity-30 disabled:hover:text-text-dim/60 disabled:hover:bg-transparent"
          >
            <Plus className="h-3 w-3" />
          </button>
        </div>
        {/* Web Search toggle (off → auto → always → off) with config check */}
        {onWebSearchChange && (() => {
          const mode = webSearchAugmentation || "auto";
          const isActive = mode !== "off";
          const noKey = !webSearchAvailable;
          return (
            <div className="hidden sm:flex items-center gap-1.5">
              <button
                onClick={() => {
                    if (noKey && mode === "off") {
                      // No search key configured — navigate to Config page Web section
                      onOpenConfig();
                      return;
                    }
                  const cycle: Record<string, "off" | "auto" | "always"> = { off: "auto", auto: "always", always: "off" };
                  onWebSearchChange(cycle[mode] || "auto");
                }}
                title={noKey ? t("chat.web_search_no_key", { defaultValue: "No search API key configured. Click to open settings." }) : undefined}
                className={`flex items-center gap-1 px-2 py-1 rounded-lg text-[10px] font-mono transition-colors ${
                  noKey && !isActive
                    ? "text-warning/50 hover:text-warning hover:bg-warning/10"
                    : mode === "always"
                      ? "text-brand bg-brand/10 hover:bg-brand/20"
                      : mode === "auto"
                        ? "text-text-dim/50 hover:text-text hover:bg-surface-hover"
                        : "text-text-dim/30 hover:text-text-dim/60 hover:bg-surface-hover"
                }`}
              >
                <Globe className="h-3 w-3" />
                <span>{noKey && !isActive
                  ? t("chat.web_search_setup", { defaultValue: "Search" })
                  : mode === "always" ? t("common.always", { defaultValue: "Always" }) : mode === "auto" ? t("common.auto", { defaultValue: "Auto" }) : t("common.off", { defaultValue: "Off" })
                }</span>
                {noKey && !isActive && <AlertCircle className="h-2.5 w-2.5 text-warning" />}
              </button>
              {isActive && noKey && (
                <button
                  onClick={onOpenConfig}
                  className="text-[9px] text-warning hover:text-warning/80 underline hidden xl:inline"
                >
                  {t("chat.web_search_configure", { defaultValue: "Configure API key" })}
                </button>
              )}
            </div>
          );
        })()}
        {/* Session dropdown */}
        {sessions && sessions.length > 0 && (
          <div className="relative" ref={dropdownRef}>
            <button
              onClick={() => setSessionOpen(v => !v)}
              className="flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-xs font-medium text-text-dim/70 hover:text-text hover:bg-surface-hover transition-colors"
            >
              <Clock className="h-3 w-3" />
              <span className="hidden sm:inline truncate max-w-[100px]">
                {(() => {
                  // Issue #5199-C: `activeSessionId` is undefined when the
                  // URL is unpinned (`?agentId=` only). In that case the
                  // connection rides the canonical pointer; we cannot
                  // know which session row matches it before the first
                  // response, so showing one as "active" would mislead.
                  // Show an explicit "unpinned" hint instead of the
                  // generic "Session" placeholder so users see the
                  // ambiguity rather than mistake it for selection state.
                  //
                  // The label-picking branch (active session resolved) is
                  // factored out into `pickSessionDropdownLabel` so the
                  // contract (active row label > short id prefix > null)
                  // is unit-testable next to deriveDropdownActiveSessionId.
                  if (!activeSessionId) {
                    return t("chat.session_unpinned", { defaultValue: "Unpinned" });
                  }
                  return pickSessionDropdownLabel(activeSessionId, sessions) ?? t("chat.session");
                })()}
              </span>
              <ChevronDown className={`h-3 w-3 transition-transform ${sessionOpen ? "rotate-180" : ""}`} />
            </button>
            {sessionOpen && (
              <div className="absolute right-0 top-full mt-1 w-72 bg-surface border border-border-subtle rounded-xl shadow-xl z-50 overflow-hidden">
                <div className="p-2 border-b border-border-subtle/50">
                  <span className="text-[10px] font-semibold text-text-dim/50 uppercase tracking-wider px-2">{t("chat.sessions_title", { defaultValue: "Sessions" })}</span>
                </div>
                <div className="max-h-64 overflow-y-auto scrollbar-thin p-1.5 space-y-0.5">
                  {sessions.map(session => {
                    const isActive = session.session_id === activeSessionId;
                    return (
                      <div
                        key={session.session_id}
                        className={`group flex items-center gap-2 px-2.5 py-2 rounded-lg cursor-pointer transition-colors ${isActive ? "bg-brand/10 text-brand" : "hover:bg-surface-hover text-text-dim"}`}
                        onClick={() => {
                          if (!isActive) {
                            onSwitchSession?.(session.session_id);
                            setSessionOpen(false);
                          }
                        }}
                      >
                        <div className="flex-1 min-w-0">
                          <div className="flex items-center gap-1.5">
                            {isActive && <span className="w-1.5 h-1.5 rounded-full bg-success shrink-0" />}
                            <span className="text-xs font-medium truncate">
                              {session.label || session.session_id?.slice(0, 12)}
                            </span>
                          </div>
                          <div className="flex items-center gap-2 mt-0.5">
                            <span className="text-[10px] text-text-dim/50">{session.message_count ?? 0} msgs</span>
                            {session.created_at && (
                              <span className="text-[10px] text-text-dim/40">{new Date(session.created_at).toLocaleDateString()}</span>
                            )}
                          </div>
                        </div>
                        {!isActive && onDeleteSession && (
                          <button
                            onClick={(e) => { e.stopPropagation(); onDeleteSession(session.session_id); }}
                            className="opacity-0 group-hover:opacity-100 p-1 rounded hover:bg-error/10 hover:text-error transition-all"
                            title={t("chat.delete_session", { defaultValue: "Delete session" })}
                          >
                            <Trash2 className="h-3 w-3" />
                          </button>
                        )}
                      </div>
                    );
                  })}
                </div>
                {onNewSession && (
                  <div className="p-1.5 border-t border-border-subtle/50">
                    <button
                      onClick={() => { onNewSession(); setSessionOpen(false); }}
                      className="w-full flex items-center gap-2 px-2.5 py-2 rounded-lg text-xs font-medium text-brand hover:bg-brand/5 transition-colors"
                    >
                      <Plus className="h-3.5 w-3.5" />
                      {t("chat.new_session", { defaultValue: "New session" })}
                    </button>
                  </div>
                )}
              </div>
            )}
          </div>
        )}
        {agentId && messageCount > 0 && (
          <ContextUsageIndicator agentId={agentId} sessionId={activeSessionId} />
        )}
        {messageCount > 0 && (
          <>
            <button
              onClick={onExport}
              title={t("chat.export_markdown", { defaultValue: "Export as Markdown" })}
              className="flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium text-text-dim/60 hover:text-brand hover:bg-brand/5 transition-colors"
            >
              <Download className="h-3 w-3" />
              <span className="hidden sm:inline">{t("chat.export", { defaultValue: "Export" })}</span>
            </button>
            {/*
              Separate from Export rather than a dropdown on it: the common case
              is taking the whole conversation, and putting that behind a menu
              would cost a click on every use to serve the rarer one.
            */}
            {onStartExportSelection && (
              <button
                onClick={onStartExportSelection}
                title={t("chat.export_pick", { defaultValue: "Pick messages to export or print" })}
                className="flex items-center gap-1.5 px-2 py-1.5 rounded-lg text-xs font-medium text-text-dim/60 hover:text-brand hover:bg-brand/5 transition-colors"
              >
                <CheckSquare className="h-3 w-3" />
              </button>
            )}
            <button onClick={onClear} className="flex items-center gap-1.5 px-3 py-1.5 rounded-lg text-xs font-medium text-text-dim/60 hover:text-error hover:bg-error/5 transition-colors">
              <X className="h-3 w-3" />
              {t("chat.clear_chat")}
            </button>
          </>
        )}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// Approval polling — uses React Query for caching, background pause, dedup
// ---------------------------------------------------------------------------
function useApprovalPoller(agentId: string | null) {
  const queryClient = useQueryClient();
  const approvalsQuery = usePendingApprovals(agentId ?? undefined, {
    enabled: Boolean(agentId), // Poll approvals only when chat has concrete agent selected.
  });

  const remove = useCallback((id: string) => {
    queryClient.setQueryData<ApprovalItem[]>(
      approvalKeys.pending(agentId),
      (prev) => prev?.filter((a: ApprovalItem) => a.id !== id) ?? [],
    );
  }, [agentId, queryClient]);

  return { pendingApprovals: approvalsQuery.data ?? [], removeApproval: remove };
}

// ---------------------------------------------------------------------------
// Risk level styling helpers
// ---------------------------------------------------------------------------
const RISK_COLORS: Record<string, { bg: string; text: string; border: string }> = {
  critical: { bg: "bg-error/10", text: "text-error", border: "border-error/30" },
  high: { bg: "bg-warning/10", text: "text-warning", border: "border-warning/30" },
  medium: { bg: "bg-brand/10", text: "text-brand", border: "border-brand/30" },
  low: { bg: "bg-success/10", text: "text-success", border: "border-success/30" },
};

function riskStyle(level?: string) {
  return RISK_COLORS[(level || "low").toLowerCase()] ?? RISK_COLORS.low;
}

// ---------------------------------------------------------------------------
// Approval card displayed inline in the chat area
// ---------------------------------------------------------------------------
function ApprovalCard({ approval, onResolved }: { approval: ApprovalItem; onResolved: (id: string) => void }) {
  const { t } = useTranslation();
  const [resolving, setResolving] = useState<"approve" | "deny" | null>(null);
  const resolveApprovalMutation = useResolveApproval();

  const handleResolve = async (approved: boolean) => {
    setResolving(approved ? "approve" : "deny");
    try {
      await resolveApprovalMutation.mutateAsync({ id: approval.id, approved });
      onResolved(approval.id);
    } catch {
      // Approval may have already been resolved or timed out
      onResolved(approval.id);
    } finally {
      setResolving(null);
    }
  };

  const rs = riskStyle(approval.risk_level);

  const riskLabel = approval.risk_level
    ? t(`chat.approval_risk_${approval.risk_level}`, { defaultValue: approval.risk_level })
    : null;

  return (
    <motion.div className={`mx-auto w-full max-w-lg rounded-2xl border ${rs.border} ${rs.bg} p-4 shadow-lg`} variants={fadeInUp} initial="initial" animate="animate">
      {/* Header */}
      <div className="flex items-center gap-2 mb-3">
        <ShieldAlert className={`h-5 w-5 ${rs.text}`} />
        <span className={`text-xs font-black uppercase tracking-widest ${rs.text}`}>
          {t("chat.approval_required")}
        </span>
        {riskLabel && (
          <span className={`ml-auto text-[10px] font-bold uppercase px-2 py-0.5 rounded-full ${rs.bg} ${rs.text} border ${rs.border}`}>
            {riskLabel}
          </span>
        )}
      </div>

      {/* Tool info */}
      <div className="space-y-2 mb-4">
        <div className="flex items-center gap-2">
          <span className="text-[10px] font-bold uppercase text-text-dim tracking-wider">{t("chat.approval_tool")}</span>
          <code className="text-xs font-mono font-bold px-1.5 py-0.5 rounded bg-main">{approval.tool_name || "unknown"}</code>
        </div>
        {(approval.description || approval.action_summary || approval.action) && (
          <p className="text-xs text-text-dim leading-relaxed bg-main/50 rounded-lg px-3 py-2 font-mono whitespace-pre-wrap break-all">
            {approval.description || approval.action_summary || approval.action}
          </p>
        )}
      </div>

      {/* Action buttons */}
      <div className="flex gap-3">
        <button
          onClick={() => handleResolve(true)}
          disabled={resolving !== null}
          className="flex-1 flex items-center justify-center gap-1.5 px-4 py-2.5 rounded-xl bg-success text-white font-bold text-sm shadow-lg shadow-success/20 hover:shadow-success/40 hover:-translate-y-0.5 transition-all duration-200 disabled:opacity-50 disabled:cursor-not-allowed"
        >
          {resolving === "approve" ? (
            <RefreshCw className="h-4 w-4 animate-spin" />
          ) : (
            <CheckCircle className="h-4 w-4" />
          )}
          {t("approvals.approve")}
        </button>
        <button
          onClick={() => handleResolve(false)}
          disabled={resolving !== null}
          className="flex-1 flex items-center justify-center gap-1.5 px-4 py-2.5 rounded-xl bg-error text-white font-bold text-sm shadow-lg shadow-error/20 hover:shadow-error/40 hover:-translate-y-0.5 transition-all duration-200 disabled:opacity-50 disabled:cursor-not-allowed"
        >
          {resolving === "deny" ? (
            <RefreshCw className="h-4 w-4 animate-spin" />
          ) : (
            <XCircle className="h-4 w-4" />
          )}
          {t("approvals.reject")}
        </button>
      </div>
    </motion.div>
  );
}

export function ChatPage() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const search = useSearch({ from: "/chat" });
  const initialAgentId = search?.agentId || "";
  const [selectedAgentId, setSelectedAgentId] = useState(initialAgentId);
  const messagesEndRef = useRef<HTMLDivElement>(null);
  const [copiedMessageId, setCopiedMessageId] = useState<string | null>(null);
  const copiedTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => { if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current); }, []);
  // Message windowing: render only the last N messages to avoid DOM bloat in
  // long sessions. The user can load earlier messages with the button above.
  const [visibleCount, setVisibleCount] = useState(50);

  // Export selection. `null` is "not choosing"; a Set is "choosing, and these
  // are in". Kept as two states rather than an empty-Set sentinel so leaving
  // selection mode cannot silently narrow a later export to whatever happened
  // to be ticked minutes ago.
  const [exportSelection, setExportSelection] = useState<Set<string> | null>(null);
  const [exportThinking, setExportThinking] = useState(false);

  const toggleExportSelected = useCallback((messageId: string) => {
    setExportSelection((current) => {
      if (current === null) return current;
      const next = new Set(current);
      if (next.has(messageId)) next.delete(messageId);
      else next.add(messageId);
      return next;
    });
  }, []);
  // Mobile-only: agent picker / session list slide-in sheet visibility.
  const [mobileSheetOpen, setMobileSheetOpen] = useState(false);
  const addToast = useUIStore((s) => s.addToast);
  const chatScale = useUIStore((s) => s.chatScale);
  const createSessionMutation = useCreateAgentSession();
  // NOTE: switch_agent_session is no longer called from ChatPage — see issue
  // #2959. Sessions are URL-driven per tab; other callers (CLI, cron) still
  // use the endpoint for registry-canonical switching.
  const deleteSessionMutation = useDeleteAgentSession();
  const patchAgentRuntimeConfigMutation = usePatchAgentRuntimeConfig();

  // Sync agent selection to URL search params. Also reset the visible-message
  // window so new agent sessions start from the tail end of history.
  const selectAgent = useCallback((id: string) => {
    setSelectedAgentId(id);
    setVisibleCount(50);
    setMobileSheetOpen(false);
    // Preserve sessionId only when the URL already targets the same agent —
    // otherwise the session is invalid for the new agent and would 404. This
    // is the last line of defense against the bootstrap race in issue #4296
    // (Bug C): without it, auto-select clobbers a URL-pinned sessionId via
    // `replace: true`, and the back button can't recover it.
    const keepSession = search?.agentId === id ? search?.sessionId : undefined;
    navigate({
      to: "/chat",
      search: keepSession ? { agentId: id, sessionId: keepSession } : { agentId: id },
      replace: true,
    });
  }, [navigate, search]);

  // Check TTS provider availability
  const mediaProvidersQuery = useMediaProviders();
  const ttsAvailable = useMemo(
    () => (mediaProvidersQuery.data ?? []).some(p => p.configured && p.capabilities.includes("text_to_speech")),
    [mediaProvidersQuery.data],
  );

  const handleCopy = useCallback(async (messageId: string, content: string) => {
    if (await copyToClipboard(content)) {
      setCopiedMessageId(messageId);
      if (copiedTimerRef.current) clearTimeout(copiedTimerRef.current);
      copiedTimerRef.current = setTimeout(() => setCopiedMessageId(null), 1500);
    } else {
      addToast(t("common.copy_failed"), "error");
    }
  }, [addToast, t]);

  const configQuery = useFullConfig();
  const usageFooter = (configQuery.data as Record<string, unknown>)?.usage_footer as string | undefined ?? "full";
  const mediaConfigRaw = (configQuery.data as Record<string, unknown>)?.media as Record<string, unknown> | undefined;
  const sttAvailable = mediaConfigRaw?.stt_available === true;
  const ttsConfigRaw = (configQuery.data as Record<string, unknown>)?.tts as Record<string, unknown> | undefined;
  const ttsProvider = ttsConfigRaw?.provider as string | undefined;
  const ttsSpeechConfig = useMemo(() => {
    if (!ttsConfigRaw || !ttsProvider) return undefined;
    const subKey = ttsProvider === "google_tts" ? "google" : ttsProvider;
    const sub = ttsConfigRaw[subKey] as Record<string, unknown> | undefined;
    if (!sub) return { provider: ttsProvider };
    switch (ttsProvider) {
      case "google_tts":
        return {
          provider: ttsProvider,
          voice: sub.voice as string | undefined,
          language: sub.language_code as string | undefined,
          speed: sub.speaking_rate as number | undefined,
        };
      case "openai":
        return {
          provider: ttsProvider,
          voice: sub.voice as string | undefined,
          speed: sub.speed as number | undefined,
        };
      case "elevenlabs":
        return {
          provider: ttsProvider,
          voice: sub.voice_id as string | undefined,
        };
      default:
        return { provider: ttsProvider, voice: sub.voice as string | undefined };
    }
  }, [ttsConfigRaw, ttsProvider]);
  const tts = useTtsManager(ttsSpeechConfig);
  const stopTts = tts.stop;

  // Stop TTS when agent changes
  useEffect(() => {
    stopTts();
  }, [selectedAgentId, stopTts]);

  const [showHandAgents, setShowHandAgents] = useState<boolean>(() => {
    return safeStorageGet("librefang.chat.show_hand_agents") === "1";
  });
  useEffect(() => {
    safeStorageSet(
      "librefang.chat.show_hand_agents",
      showHandAgents ? "1" : "0",
    );
  }, [showHandAgents]);

  // The side panel beside the conversation: the agent's terminal, or a read-only
  // view of what its tools wrote in its workspace (#Hermes-parity block 3).
  // Persisted like the agent-list toggle — a user who opens it expects it back on
  // the next visit — along with the last panel they were looking at.
  const [sidePanelOpen, setSidePanelOpen] = useState<boolean>(() => {
    return safeStorageGet("librefang.chat.side_panel") === "1";
  });
  const [sidePanelTab, setSidePanelTab] = useState<"terminal" | "files">(() => {
    return safeStorageGet("librefang.chat.side_panel_tab") === "files" ? "files" : "terminal";
  });
  useEffect(() => {
    safeStorageSet("librefang.chat.side_panel", sidePanelOpen ? "1" : "0");
  }, [sidePanelOpen]);
  useEffect(() => {
    safeStorageSet("librefang.chat.side_panel_tab", sidePanelTab);
  }, [sidePanelTab]);
  const terminalEnabled = useUIStore((s) => s.terminalEnabled);
  const isChatDesktop = useIsChatDesktopWidth();
  // One control per panel: pressing the one already showing closes the rail,
  // pressing the other moves to it (opening the rail if it was closed).
  const showSidePanel = (tab: "terminal" | "files") => {
    setSidePanelTab(tab);
    setSidePanelOpen((open) => (sidePanelTab === tab ? !open : true));
  };

  const agentsQuery = useAgents({ includeHands: showHandAgents });
  // The signed-in user, for the other side of every message bubble. Resolved
  // here rather than inside `MessageBubble` because that component is memoised
  // and the name is the same for all of them.
  const whoami = useWhoami();
  // Check if web search is available (any search API key configured)
  const webSearchAvailable = ((configQuery.data as Record<string, unknown>)?.web as Record<string, unknown> | undefined)?.search_available === true;
  const handsQuery = useActiveHandsWhen(showHandAgents);

  const sortedAgents = useMemo(
    () =>
      [...(agentsQuery.data ?? [])].sort((a, b) => {
        // Auth missing → sort to bottom
        const aNoAuth = isAuthUnavailable(a.auth_status) ? 1 : 0;
        const bNoAuth = isAuthUnavailable(b.auth_status) ? 1 : 0;
        if (aNoAuth !== bNoAuth) return aNoAuth - bNoAuth;
        const aSusp = (a.state || "").toLowerCase() === "suspended" ? 1 : 0;
        const bSusp = (b.state || "").toLowerCase() === "suspended" ? 1 : 0;
        if (aSusp !== bSusp) return aSusp - bSusp;
        return a.name.localeCompare(b.name);
      }),
    [agentsQuery.data],
  );

  const picker = useMemo(
    () =>
      groupedPicker(sortedAgents, handsQuery.data, showHandAgents),
    [sortedAgents, handsQuery.data, showHandAgents],
  );

  // Flat view used by downstream consumers (default-selection logic,
  // selectedAgent lookup, export). Standalone first, then groups in order.
  const agents = useMemo(
    () => [
      ...picker.standalone,
      ...picker.handGroups.flatMap((g) => g.agents),
    ],
    [picker],
  );
  // Session state — bump version to force message reload after switch
  const [sessionVersion, setSessionVersion] = useState(0);
  // URL-driven session selection (issue #2959). When a `sessionId` query
  // param is present, it wins over the server's canonical active session so
  // two browser tabs on the same agent can hold independent sessions.
  const urlSessionId = search?.sessionId || null;
  const handleBackendNewSession = useCallback((newSessionId: string) => {
    if (!selectedAgentId) return;
    navigate({
      to: "/chat",
      search: { agentId: selectedAgentId, sessionId: newSessionId },
      replace: false,
    });
    setSessionVersion(v => v + 1);
    void queryClient.invalidateQueries({ queryKey: agentKeys.sessions(selectedAgentId) });
  }, [selectedAgentId, navigate, queryClient]);

  // Issue #5199-B: auto-pin URL after the first message of an unpinned
  // (`?agentId=` only) chat.  Distinct from `handleBackendNewSession`:
  //   - replaces history (no Back-button trail through bare-agent URLs)
  //   - does NOT bump sessionVersion — the messages we just rendered
  //     belong to this very session; bumping would wipe and refetch.
  //     The WS response handler seeds the cache under the new key
  //     before this fires, so the load effect takes a cache hit.
  //   - still invalidates the sessions list so a brand-new session
  //     surfaces in the dropdown immediately.
  const handleAutoPinSession = useCallback((newSessionId: string) => {
    if (!selectedAgentId) return;
    navigate({
      to: "/chat",
      search: { agentId: selectedAgentId, sessionId: newSessionId },
      replace: true,
    });
    void queryClient.invalidateQueries({ queryKey: agentKeys.sessions(selectedAgentId) });
  }, [selectedAgentId, navigate, queryClient]);

  const refetchAgents = agentsQuery.refetch;
  const handleModelSwitch = useCallback(() => {
    void refetchAgents();
  }, [refetchAgents]);
  const handleChatError = useCallback((message: string) => {
    addToast(message, "error");
  }, [addToast]);

  const { messages, isLoading, sendMessage, stopMessage, clearHistory, wsConnected, ariaAnnouncement, ariaNonce, compactedSummary, isCompacting, queueRevision } = useChatMessages(
    selectedAgentId || null,
    agents,
    sessionVersion,
    handleModelSwitch,
    handleChatError,
    urlSessionId,
    handleBackendNewSession,
    handleAutoPinSession,
  );
  // Track LLM text streaming (cleared on `typing:stop`) independently of
  // `isLoading`, which stays true through post-processing until the final
  // `response` event. Textarea unblocks as soon as streaming ends so the user
  // can compose the next message immediately.
  const isStreaming = messages.some(m => m.role === "assistant" && m.isStreaming);

  // Gate on the last message so the banner clears as soon as the user sends again.
  const limitReached = useMemo(() => {
    if (isStreaming) return false;
    const last = messages[messages.length - 1];
    return !!last && last.role === "assistant" && isContextLimitError(last.error, last.errorCode);
  }, [messages, isStreaming]);

  // Bug #3849: Track message count changes to announce new messages to screen
  // readers via the aria-live region.
  const [msgAriaAnnouncement, setMsgAriaAnnouncement] = useState("");
  const prevMsgCountForAria = useRef(0);
  useEffect(() => {
    const prev = prevMsgCountForAria.current;
    const curr = messages.length;
    if (curr > prev && prev > 0) {
      const newCount = curr - prev;
      const agentName = agents.find(a => a.id === selectedAgentId)?.name ?? "agent";
      setMsgAriaAnnouncement(
        newCount === 1
          ? `1 new message from ${agentName}`
          : `${newCount} new messages from ${agentName}`,
      );
    }
    prevMsgCountForAria.current = curr;
  }, [messages.length, agents, selectedAgentId]);

  const { pendingApprovals, removeApproval } = useApprovalPoller(selectedAgentId || null);
  const selectedAgent = agents.find(a => a.id === selectedAgentId);

  // The transcript's avatar, resolved once here rather than per message. Every
  // assistant bubble used to mount its own `AgentAvatar`, and each one minted
  // an object URL over the same cached Blob — a 300-message conversation held
  // 300 live handles for one image, and any avatar refetch re-minted and
  // re-revoked all of them at once, changing every `<img src>` in the thread.
  const selectedAgentAvatarSrc = useAgentAvatarUrl(
    selectedAgent?.id ?? "",
    !!selectedAgent?.identity?.avatar_url,
  );

  // The user's side, resolved once for the same reason as the agent's just above: one object URL for the whole transcript rather than one per user message. `whoamiPersonName` is what keeps the synthetic `root` of a no-auth or master-key session on the person icon.
  const me = whoami.data;
  const userName = whoamiPersonName(me);
  const userAvatarSrc = useUserAvatarUrl(userName ?? "", me?.has_avatar !== false);

  // Per-agent session list. `activeSessionId` is derived from the URL first
  // (multi-tab safety, issue #2959); if absent, fall back to the server's
  // canonical active session so initial navigation still highlights correctly.
  const sessionsQuery = useAgentSessions(selectedAgentId);
  // Fallback session pick when the URL has no `?sessionId=`. The server's
  // `active` field is broken for trigger-driven agents using
  // `session_mode = "new"` — the registry pointer often lands on a session
  // not yet in the SQL listing, so zero rows report `active: true` and the
  // chat lands with no session selected (issue #4295 Bug C, root cause #4293).
  // Pick the most-recently-created session instead — that's what users
  // actually want when they click an agent with many stored sessions, and it
  // matches what the Agent detail Conversation tab does.
  const fallbackSessionId = useMemo(() => {
    const sessions = sessionsQuery.data;
    if (!sessions || sessions.length === 0) return undefined;
    let newest: SessionListItem | undefined;
    let newestTs = -Infinity;
    for (const s of sessions) {
      const ts = s.created_at ? Date.parse(s.created_at) : NaN;
      if (Number.isFinite(ts) && ts > newestTs) {
        newestTs = ts;
        newest = s;
      }
    }
    // If no row had a parseable created_at, fall back to the first entry so
    // the dropdown still highlights something rather than going blank.
    return (newest ?? sessions[0]).session_id;
  }, [sessionsQuery.data]);
  // `activeSessionId` is the session that the connection is *known* to be
  // bound to — set only when the URL carries an explicit ?sessionId=.  When
  // the connection rides the canonical pointer (unpinned), we do not know
  // which session the next message will land in until the server confirms it,
  // so showing any session as "active" in the dropdown would be misleading.
  // After the first message in an unpinned chat, the server emits session_id
  // in the response and handleBackendNewSession pins the URL, at which point
  // this becomes non-null and the highlight is correct.
  const activeSessionId = deriveDropdownActiveSessionId(urlSessionId);

  // ── Reasoning effort ─────────────────────────────────────────────────────
  // The pin control only exists for an explicit session on a thinking-capable
  // model; that is exactly when the level list and the session record are
  // worth reading.
  const canPinReasoning = !!selectedAgentId && !!activeSessionId;
  // The active model's levels. Same cache entry as the header's model popover
  // (`available: true`), so opening either warms both.
  const reasoningModelsQuery = useModels(
    { available: true },
    { enabled: !!selectedAgentId && !!selectedAgent?.supports_thinking },
  );
  // The session's pinned level — server state, read back from the session
  // record (the same `GET /api/sessions/{id}` the Sessions page uses). Absent
  // on a daemon that predates the field, which the merge below reads as "the
  // echo is silent", not as "nothing is pinned". Requested only while the
  // composer's control can be shown: the control is hidden otherwise, and this
  // read duplicates the initial history fetch until #8616 can expose the
  // scalar on the agent-session payload.
  const sessionReasoningQuery = useSessionDetails(activeSessionId ?? "", {
    enabled: canPinReasoning && !!selectedAgent?.supports_thinking,
  });
  // A session pinned to another model reasons on THAT model's terms, not the
  // agent's: `model_override` is stored as `provider/model` (splitn(2, '/') —
  // a qualified id may itself contain a slash), or as a bare model name when
  // only the model was pinned.
  const reasoningModel = useMemo(() => {
    const override = sessionReasoningQuery.data?.model_override?.trim() ?? "";
    if (override) {
      const slash = override.indexOf("/");
      if (slash > 0 && slash < override.length - 1) {
        return {
          provider: override.slice(0, slash),
          model: override.slice(slash + 1),
        };
      }
      // A bare model name says nothing about the provider, and the catalog
      // can hold the same id under two of them. Stay on the provider the
      // agent runs on rather than matching the first catalog entry by id.
      return { provider: selectedAgent?.model_provider ?? "", model: override };
    }
    return {
      provider: selectedAgent?.model_provider ?? "",
      model: selectedAgent?.model_name ?? "",
    };
  }, [
    sessionReasoningQuery.data?.model_override,
    selectedAgent?.model_provider,
    selectedAgent?.model_name,
  ]);
  const reasoningEfforts = useMemo(
    () =>
      modelReasoningEfforts(
        reasoningModelsQuery.data?.models ?? [],
        reasoningModel.model,
        reasoningModel.provider,
      ),
    [reasoningModelsQuery.data?.models, reasoningModel],
  );
  const {
    pinned: sessionReasoningEffort,
    setOptimistic: setOptimisticReasoning,
    clearOptimistic: clearOptimisticReasoning,
  } = useOptimisticPinnedReasoning(
    activeSessionId ?? null,
    sessionReasoningQuery.data?.reasoning_effort,
  );
  const setSessionReasoning = useSetSessionReasoning();
  const { mutate: mutateSessionReasoning, reset: resetSessionReasoning } = setSessionReasoning;
  // A failed PATCH belongs to the session it was sent for. Reset on every
  // session change so the error is gone for good — hiding it while another
  // session is open would only make it reappear on the way back.
  useEffect(() => {
    resetSessionReasoning();
  }, [activeSessionId, resetSessionReasoning]);
  const handlePinReasoning = useCallback((level: string) => {
    if (!activeSessionId) return;
    // Optimistic: the pill and the menu mark the new level immediately, and the
    // server echo either confirms it (and the override drops) or never speaks
    // (older daemon — the override stays as the window's record).
    setOptimisticReasoning(level);
    mutateSessionReasoning(
      {
        sessionId: activeSessionId,
        reasoningEffort: level,
        agentId: selectedAgentId ?? null,
      },
      { onError: clearOptimisticReasoning },
    );
  }, [activeSessionId, selectedAgentId, mutateSessionReasoning, setOptimisticReasoning, clearOptimisticReasoning]);
  const handleUnpinReasoning = useCallback(() => {
    if (!activeSessionId) return;
    setOptimisticReasoning(null);
    mutateSessionReasoning(
      {
        sessionId: activeSessionId,
        reasoningEffort: null,
        agentId: selectedAgentId ?? null,
      },
      { onError: clearOptimisticReasoning },
    );
  }, [activeSessionId, selectedAgentId, mutateSessionReasoning, setOptimisticReasoning, clearOptimisticReasoning]);

  // The pin mutation outlives the session it failed for. Scope the error to
  // the session that saw the failure: switching away must not leave a red
  // footer on an unrelated conversation.
  const reasoningPinError =
    setSessionReasoning.isError &&
    setSessionReasoning.variables?.sessionId === activeSessionId
      ? t("chat.reasoning_pin_failed")
      : null;

  // Switching away abandons the export: the ids belong to the previous
  // agent/session, and keeping them would leave the bar saying "N selected"
  // with no boxes ticked while `runExport` filters against messages that are
  // no longer on screen.
  useEffect(() => {
    setExportSelection(null);
  }, [selectedAgentId, activeSessionId]);

  const runExport = useCallback(
    (mode: "download" | "print") => {
      const chosen =
        exportSelection === null
          ? messages
          : messages.filter((m) => exportSelection.has(m.id));
      // Nothing ticked means nothing to take, and silently exporting the whole
      // conversation instead would be the opposite of what was asked for.
      if (chosen.length === 0) {
        addToast(
          t("chat.export_nothing_selected", {
            defaultValue: "Select at least one message to export.",
          }),
          "info",
        );
        return;
      }
      const exportedAt = new Date();
      const markdown = conversationToMarkdown(chosen, {
        agentName: selectedAgent?.name ?? t("chat.bot"),
        sessionId: activeSessionId,
        includeThinking: exportThinking,
        exportedAt,
      });

      if (mode === "print") {
        // Printing the live page would carry the sidebar, the composer and
        // whatever is scrolled out of view. A plain document of exactly the
        // chosen messages is what someone means by "print the conversation".
        // No `"noopener,noreferrer"` in the features string: by spec that
        // makes `window.open` return null (the link is severed before the
        // call returns), so the window could never be filled or printed even
        // with pop-ups allowed. Open it same-origin and cut the opener before
        // writing to it instead.
        const w = window.open("", "_blank");
        if (!w) {
          addToast(
            t("chat.export_popup_blocked", {
              defaultValue: "Allow pop-ups to print the conversation.",
            }),
            "error",
          );
          return;
        }
        w.opener = null;
        w.document.title = exportFilename(selectedAgent?.name ?? "conversation", exportedAt);
        // `textContent`, not innerHTML: the transcript is model output, and
        // this window is being built by hand rather than by React.
        const pre = w.document.createElement("pre");
        pre.style.whiteSpace = "pre-wrap";
        pre.style.wordBreak = "break-word";
        pre.style.fontFamily = "ui-monospace, monospace";
        pre.style.fontSize = "12px";
        pre.textContent = markdown;
        w.document.body.appendChild(pre);
        w.print();
        return;
      }

      const blob = new Blob([markdown], { type: "text/markdown;charset=utf-8" });
      downloadBlob(blob, exportFilename(selectedAgent?.name ?? "conversation", exportedAt));
    },
    [messages, exportSelection, exportThinking, selectedAgent, activeSessionId, addToast, t],
  );

  // Kept as a one-click "export everything" so the button behaves as it always
  // has; `runExport` is the same path with a selection applied.
  const handleExport = useCallback(() => {
    if (messages.length === 0) return;
    runExport("download");
  }, [messages.length, runExport]);
  // Best-effort resolved session id, used only for features that need *some*
  // session reference (SSE attach viewer) but do not imply a UI "active"
  // guarantee.  Falls back to the most-recently-created session when the URL
  // is not yet pinned.
  const resolvedSessionId = urlSessionId ?? fallbackSessionId;

  // Multi-attach SSE viewer (issue #3078). Opt-in behind ?attach=1 — the
  // server-side route ships in a separate PR; until that lands the hook
  // silently no-ops on the 404 it returns. We watch a session that another
  // client (CLI, desktop, second browser tab) may already be driving over
  // its own /message/stream connection.
  const attachEnabled = search?.attach === "1" && !!selectedAgentId && !!resolvedSessionId;
  const sessionStream = useSessionStream(
    attachEnabled ? selectedAgentId : null,
    attachEnabled ? resolvedSessionId ?? null : null,
  );

  // Sidebar clicks update the URL — no switch_agent_session POST. Each tab's
  // URL carries its own sessionId, and the send path forwards it per-request.
  // ── Session tabs ────────────────────────────────────────────────────
  //
  // The strip is a UI list, not server state: a session exists whether or not
  // it has a tab, and closing one must never delete it. Visiting a session
  // opens its tab, which is what makes "several conversations at once" work
  // without a second way to create them.
  const openChatTabs = useUIStore((s) => s.openChatTabs);
  const openChatTab = useUIStore((s) => s.openChatTab);
  const closeChatTab = useUIStore((s) => s.closeChatTab);
  const pruneChatTabs = useUIStore((s) => s.pruneChatTabs);
  const pruneChatTabAgents = useUIStore((s) => s.pruneChatTabAgents);
  const agentTabs = useMemo(
    () => (selectedAgentId ? (openChatTabs[selectedAgentId] ?? []) : []),
    [openChatTabs, selectedAgentId],
  );
  // The strip only exists once a second conversation is open; a single tab is
  // a label pretending to be a control (see the render below). The panel
  // semantics follow the same condition so the message area is only announced
  // as a tabpanel while there are tabs to explain it.
  const showSessionTabs = agentTabs.length > 1;
  // Exactly one tab owns the tab stop. Normally that is the selected one; if
  // the active session has no tab yet (a prune window), anchor on the first
  // tab so the strip is never keyboard-unreachable.
  const activeTabId =
    activeSessionId && agentTabs.includes(activeSessionId)
      ? activeSessionId
      : (agentTabs[0] ?? "");
  // The panel belongs to the selected tab. When the active session has no tab
  // (a prune window), nothing in the strip is selected, so fall back to the
  // roving tab: the label must always point at an element that exists.
  const panelLabelledBySessionId =
    activeTabId;

  // Session ids whose tab was opened while the loaded session list could not
  // have contained them (#8596): the list on screen was fetched before the
  // session existed — created in another window, by the CLI, or reached from
  // the Sessions page — so its silence must not be read as "the server no
  // longer has this session". Per agent and session id, the time the tab was
  // opened; the session prune below only trusts a list for visits that
  // predate that list's own fetch, i.e. that the list had a chance to answer.
  const unconfirmedTabOpenedAt = useRef<Map<string, Map<string, number>>>(new Map());

  // The session whose tab the user just closed, while its close is still
  // navigating to the neighbour (#8326 review). Until that navigation lands,
  // the URL still names the closed session, and the open effect below trusts
  // the URL. Without this gate it reads the stale param as a visit, appends
  // the closed tab back at the end of the strip, and the close silently
  // becomes a move.
  const closingTabRef = useRef<{ agentId: string; sessionId: string } | null>(null);

  useEffect(() => {
    const closing = closingTabRef.current;
    if (
      closing &&
      closing.agentId === selectedAgentId &&
      closing.sessionId === activeSessionId
    ) {
      return;
    }
    // Any other active session (or none) means the close's navigation has
    // landed, or the user moved on; the gate has served its purpose.
    closingTabRef.current = null;
    if (!selectedAgentId || !activeSessionId) return;
    // `agentTabs` is in the dependencies on purpose, not only navigation: a
    // prune against a list that is stale (10 s `staleTime`), or another
    // window's `rehydrate()` through the storage listener, can drop the tab
    // of the session on screen, and nothing else would add it back. When the
    // id is already open and newest, `openChatTab` returns the same state, so
    // the extra runs cost nothing and cannot loop.
    openChatTab(selectedAgentId, activeSessionId);

    // A visit the loaded list cannot confirm is stamped so the prune below
    // does not drop it on sight (#8596): the list predates this tab, so its
    // silence is not evidence. Once a fetch that already knew about the visit
    // answers, the stamp is older than that fetch and stops protecting the
    // tab. Stamped once per session: re-stamping on every effect run would
    // keep pushing the list's chance to answer past the horizon.
    const loadedSessions = sessionsQuery.data;
    if (loadedSessions && !loadedSessions.some((s) => s.session_id === activeSessionId)) {
      const bySession =
        unconfirmedTabOpenedAt.current.get(selectedAgentId) ?? new Map<string, number>();
      if (!bySession.has(activeSessionId)) {
        bySession.set(activeSessionId, Date.now());
        unconfirmedTabOpenedAt.current.set(selectedAgentId, bySession);
      }
    }
  }, [selectedAgentId, activeSessionId, agentTabs, openChatTab, sessionsQuery.data]);

  useEffect(() => {
    // A session deleted from the dropdown, another browser tab, or the CLI
    // leaves a tab pointing at nothing. Only prune once the list has actually
    // loaded — `sessionsQuery.data` is `undefined` while the query is in
    // flight, and an empty list there would close every tab the operator has
    // open. Once it has loaded, an empty list is a real "no sessions left",
    // so it prunes the stale tabs instead of being skipped (#8326 review).
    const loaded = sessionsQuery.data;
    if (!selectedAgentId || !loaded) return;
    const valid = new Set(
      loaded.map((session) => session.session_id).filter((id): id is string => !!id),
    );
    // The session on screen is always valid, however stale the list: a tab
    // removed here would be appended back at the end by the open effect
    // above, moving the active tab under the cursor.
    if (activeSessionId) valid.add(activeSessionId);
    // A tab opened after this snapshot was fetched is missing from it because
    // the snapshot never had a chance to include it, not because the server
    // is done with the session (#8596). Keep it until a fetch that already
    // knew about the visit answers — that fetch is what makes the list
    // authoritative again.
    const openedAt = unconfirmedTabOpenedAt.current.get(selectedAgentId);
    if (openedAt) {
      for (const [sessionId, time] of openedAt) {
        if (time > sessionsQuery.dataUpdatedAt) valid.add(sessionId);
      }
    }
    pruneChatTabs(selectedAgentId, valid);
  }, [
    selectedAgentId,
    sessionsQuery.data,
    sessionsQuery.dataUpdatedAt,
    activeSessionId,
    pruneChatTabs,
  ]);

  useEffect(() => {
    // Tabs are keyed by agent, so a deleted agent would otherwise leave its
    // entry in the persisted store forever. The list is authoritative only
    // when it could have seen every agent the tabs may hold (#8596):
    //   - it includes hand agents (`includeHands`): with them hidden the
    //     query returns a subset, and a hidden agent must not lose its tabs;
    //   - the server did not owner-scope it (`canListAllAgents`): for roles
    //     below Admin it serves only the caller's own agents, so an absent id
    //     is not an absent agent;
    //   - it is not a truncated page (`truncated`): past the page limit the
    //     tail is missing from the response, not from the registry.
    // The role is `undefined` until `whoami` answers, and that resolves to no
    // prune: a late prune is a stale tab, a wrong one is silent tab loss.
    if (agentsQuery.data === undefined || !showHandAgents) return;
    if (!canListAllAgents(whoami.data?.role)) return;
    if (agentsQuery.truncated) return;
    pruneChatTabAgents(new Set(agentsQuery.data.map((agent) => agent.id)));
  }, [
    agentsQuery.data,
    agentsQuery.truncated,
    showHandAgents,
    whoami.data?.role,
    pruneChatTabAgents,
  ]);

  const handleCloseTab = useCallback(
    (sessionId: string) => {
      if (!selectedAgentId) return;
      // Resolve the landing spot before the store drops the tab: the neighbour
      // at the closed tab's index, not the most recently visited tab.
      const nextSessionId = sessionAfterClose(agentTabs, sessionId);
      const closingActiveTab = sessionId === activeSessionId;
      // Park the id across the close's own render: the store drops it now,
      // but the URL still names it until the navigation below lands. The open
      // effect would otherwise re-add it at the end (#8326 review).
      if (closingActiveTab && nextSessionId) {
        closingTabRef.current = { agentId: selectedAgentId, sessionId };
      }
      closeChatTab(selectedAgentId, sessionId);
      // Closing the one you are looking at has to land somewhere. The
      // neighbour, not "no session" — dropping the param would re-derive the
      // server-active session and could reopen the tab just closed.
      if (closingActiveTab && nextSessionId) {
        navigate({
          to: "/chat",
          search: { agentId: selectedAgentId, sessionId: nextSessionId },
          replace: true,
        });
      }
    },
    [selectedAgentId, agentTabs, activeSessionId, closeChatTab, navigate],
  );

  const handleSwitchSession = useCallback(async (sessionId: string) => {
    if (!selectedAgentId) return;
    navigate({
      to: "/chat",
      search: { agentId: selectedAgentId, sessionId },
      replace: false,
    });
    setSessionVersion(v => v + 1);
  }, [selectedAgentId, navigate]);

  const handleNewSession = useCallback(async () => {
    if (!selectedAgentId) return;
    const result = await createSessionMutation.mutateAsync({ agentId: selectedAgentId });
    navigate({
      to: "/chat",
      search: { agentId: selectedAgentId, sessionId: result.session_id },
      replace: false,
    });
    setSessionVersion(v => v + 1);
  }, [selectedAgentId, createSessionMutation, navigate]);

  const handleDeleteSession = useCallback(async (sessionId: string) => {
    await deleteSessionMutation.mutateAsync({ sessionId, agentId: selectedAgentId });
    // If the deleted session is the one pinned in the URL, drop the param
    // so the next render falls back to server-active (if any).
    if (urlSessionId && urlSessionId === sessionId) {
      navigate({
        to: "/chat",
        search: { agentId: selectedAgentId },
        replace: true,
      });
    }
  }, [deleteSessionMutation, selectedAgentId, urlSessionId, navigate]);

  // Keyboard model of the strip (#8597): the shared `useRovingTabs` hook owns
  // the roving tab stop and the arrow/Home/End keys with automatic activation,
  // the same model the other dashboard strips use, so the two cannot drift.
  const tabNav = useRovingTabs({
    ids: agentTabs,
    activeId: activeTabId,
    onSelect: (sessionId: string) => {
      if (sessionId !== activeSessionId) void handleSwitchSession(sessionId);
      // Focus the target directly: focus must not wait on navigate() resolving.
      document.getElementById(chatSessionTabId(sessionId))?.focus();
    },
  });

  // Delete/Backspace close the focused tab and Enter/Space select it — a div
  // with role="tab" gets no native activation, and the hook's doc leaves those
  // three keys to the caller. The close button is out of the tab order
  // (tabindex -1) so it cannot interleave with the roving tab stop.
  const handleTabKeyDown = useCallback(
    (event: React.KeyboardEvent<HTMLDivElement>, sessionId: string) => {
      if (event.key === "Delete" || event.key === "Backspace") {
        event.preventDefault();
        const nextSessionId = sessionAfterClose(agentTabs, sessionId);
        // With two tabs the strip unmounts after the close, so the neighbour
        // focused now would be removed under the cursor. Move focus to the
        // composer, which stays mounted, instead of dropping it to <body>
        // (#8606 review).
        const stripSurvives = agentTabs.length > 2;
        handleCloseTab(sessionId);
        const target = stripSurvives && nextSessionId
          ? document.getElementById(chatSessionTabId(nextSessionId))
          : document.getElementById(CHAT_COMPOSER_ID);
        target?.focus();
        return;
      }
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        if (sessionId !== activeSessionId) void handleSwitchSession(sessionId);
        document.getElementById(chatSessionTabId(sessionId))?.focus();
        return;
      }
      tabNav.onKeyDown(event, sessionId);
    },
    [agentTabs, activeSessionId, handleCloseTab, handleSwitchSession, tabNav],
  );

  // If the current selection is no longer visible (e.g. hand agents toggled
  // off while a hand-spawned agent was selected), clear it so the auto-select
  // effect below picks a new one instead of leaving the chat pane in a broken
  // state with selectedAgent === undefined.
  useEffect(() => {
    if (!selectedAgentId) return;
    if (agentsQuery.data === undefined) return;
    // Wait for the hands query too when hand agents are visible — otherwise
    // `agents` is missing every is_hand entry mid-bootstrap and we'd clear a
    // URL-pinned hand-agent selection on a stale list (issue #4296 Bug B).
    if (showHandAgents && handsQuery.data === undefined) return;
    if (agents.some(a => a.id === selectedAgentId)) return;
    // Not in the current list — before clearing, try expanding the query
    // to include hand-spawned agents. The URL may point at a hand agent
    // while `showHandAgents` (a localStorage toggle) is off, which would
    // otherwise dump the user back to the default agent on every refresh.
    if (!showHandAgents) {
      setShowHandAgents(true);
      return;
    }
    setSelectedAgentId("");
  }, [agents, selectedAgentId, agentsQuery.data, handsQuery.data, showHandAgents]);

  useEffect(() => {
    // Auto-select first running agent
    if (!selectedAgentId && agents.length > 0) {
      const firstRunning = agents.find(a => (a.state || "").toLowerCase() === "running");
      selectAgent((firstRunning || agents[0]).id);
    }
  }, [agents, selectedAgentId, selectAgent]);

  // Scroll to latest message — instant on agent switch, smooth on new messages
  const prevMsgCountRef = useRef(0);
  useEffect(() => {
    if (messages.length > 0) {
      const behavior = prevMsgCountRef.current === 0 ? "instant" as const : "smooth" as const;
      setTimeout(() => {
        messagesEndRef.current?.scrollIntoView({ behavior, block: "end" });
      }, 30);
    }
    prevMsgCountRef.current = messages.length;
  }, [messages]);

  const renderAgentButton = (
    agent: AgentItem,
    role?: string,
    isCoordinator?: boolean,
    membershipKey?: string,
  ) => {
    const displayName =
      role ?? t(`agents.builtin.${agent.name}.name`, { defaultValue: agent.name });
    return (
    <button
      key={membershipKey ?? agent.id}
      onClick={() => selectAgent(agent.id)}
      className={`w-full flex items-center gap-3 p-3 rounded-xl transition-colors text-left group ${
        selectedAgentId === agent.id
          ? "bg-brand text-white shadow-lg shadow-brand/20"
          : "hover:bg-surface-hover"
      }`}
    >
      {/* The slot the first letter used to sit in. `size="md"` is the same
          `h-10 w-10` the chip used, but two things do shift: the silhouette
          becomes `rounded-full` — identity is a circle everywhere else in the
          SPA — and the fallback initial drops from `text-lg` to `text-sm`.
          The three background states are restated because the avatar's own
          `bg-brand/10 text-brand` is invisible on the `bg-brand` selected row. */}
      <div className="relative shrink-0">
        <AgentAvatar
          agentId={agent.id}
          avatarUrl={agent.identity?.avatar_url}
          emoji={agent.identity?.emoji}
          fallback={displayName}
          size="md"
          className={
            selectedAgentId === agent.id
              ? "bg-white/20 text-white"
              : (agent.state || "").toLowerCase() === "running"
                ? "bg-transparent bg-linear-to-br from-brand/20 to-accent/20 text-brand"
                : "bg-main text-text-dim/40"
          }
        />
        {(agent.state || "").toLowerCase() === "running" ? (
          <span className="absolute -bottom-0.5 -right-0.5 w-2.5 h-2.5 rounded-full bg-success border-2 border-white dark:border-surface animate-pulse" />
        ) : (
          <span className="absolute -bottom-0.5 -right-0.5 w-2.5 h-2.5 rounded-full bg-text-dim/30 border-2 border-white dark:border-surface" />
        )}
      </div>
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-1.5">
          <p
            title={displayName}
            className={`text-sm font-bold truncate ${(agent.state || "").toLowerCase() !== "running" ? "opacity-50" : ""}`}
          >
            {displayName}
          </p>
          {(agent.auth_status === "configured" || agent.auth_status === "validated_key") && <span className={`shrink-0 px-1 py-0.5 rounded text-[8px] font-bold uppercase leading-none ${selectedAgentId === agent.id ? "bg-white/20" : "bg-brand/10 text-brand"}`}>KEY</span>}
          {agent.auth_status === "configured_cli" && <span className={`shrink-0 px-1 py-0.5 rounded text-[8px] font-bold uppercase leading-none ${selectedAgentId === agent.id ? "bg-white/20" : "bg-accent/10 text-accent"}`}>CLI</span>}
          {agent.auth_status === "auto_detected" && <span className={`shrink-0 px-1 py-0.5 rounded text-[8px] font-bold uppercase leading-none ${selectedAgentId === agent.id ? "bg-white/20" : "bg-warning/10 text-warning"}`}>AUTO</span>}
          {isAuthUnavailable(agent.auth_status) && <AlertCircle className="h-3 w-3 text-warning shrink-0" />}
        </div>
        {isCoordinator ? (
          <p
            title={t("chat.hand_coordinator", { defaultValue: "coordinator" })}
            className={`text-[10px] truncate ${selectedAgentId === agent.id ? "text-white/70" : "text-text-dim"}`}
          >
            {t("chat.hand_coordinator", { defaultValue: "coordinator" })}
          </p>
        ) : (
          <p
            title={agent.model_provider || t("common.unknown")}
            className={`text-[10px] truncate ${selectedAgentId === agent.id ? "text-white/70" : "text-text-dim"}`}
          >
            {agent.model_provider || t("common.unknown")}
          </p>
        )}
      </div>
      <ArrowRight className={`h-4 w-4 shrink-0 transition-transform ${selectedAgentId === agent.id ? "rotate-90" : "opacity-0 group-hover:opacity-100"}`} />
    </button>
    );
  };

  return (
    <div className="flex h-[calc(100dvh-180px)] lg:h-[calc(100vh-140px)] flex-col min-h-0">
      {/* Bug #3849: two separate aria-live regions so WS state changes and
          new-message announcements are each surfaced independently — a single
          region with `||` would silence msgAriaAnnouncement whenever the WS
          connection string is non-empty. */}
      <div key={ariaNonce} aria-live="polite" aria-atomic="true" className="sr-only">{ariaAnnouncement}</div>
      <div aria-live="polite" aria-atomic="true" className="sr-only">{msgAriaAnnouncement}</div>
      {/* Header — hidden on mobile to maximize chat real estate above the BottomTabs */}
      <header className="hidden lg:block pb-4">
        <div className="flex items-center justify-between">
          <div className="flex items-center gap-3">
            <div className="relative">
              <Sparkles className="h-5 w-5 text-brand" />
              <span className="absolute inset-0 bg-brand/30 animate-pulse" />
            </div>
            <span className="text-brand font-bold uppercase tracking-widest text-[10px]">{t("chat.neural_terminal")}</span>
            <h1 className="text-3xl font-extrabold tracking-tight">{t("chat.title")}</h1>
          </div>
          <div className="flex items-center gap-1">
            {terminalEnabled === true && (
              <button
                onClick={() => showSidePanel("terminal")}
                aria-pressed={sidePanelOpen && sidePanelTab === "terminal"}
                className="p-2.5 rounded-xl hover:bg-surface-hover text-text-dim hover:text-brand transition-colors"
                aria-label={t("chat.terminal_rail_toggle")}
                title={t("chat.terminal_rail_toggle")}
              >
                <TerminalIcon className="h-4 w-4" />
              </button>
            )}
            <button
              onClick={() => showSidePanel("files")}
              aria-pressed={sidePanelOpen && sidePanelTab === "files"}
              className="p-2.5 rounded-xl hover:bg-surface-hover text-text-dim hover:text-brand transition-colors"
              aria-label={t("chat.rail_files_toggle")}
              title={t("chat.rail_files_toggle")}
            >
              <FolderOpen className="h-4 w-4" />
            </button>
            <button
              onClick={() => void agentsQuery.refetch()}
              className="p-2.5 rounded-xl hover:bg-surface-hover text-text-dim hover:text-brand transition-colors"
              aria-label={t("common.refresh", { defaultValue: "Refresh" })}
            >
              <RefreshCw className={`h-4 w-4 ${agentsQuery.isFetching ? "animate-spin" : ""}`} />
            </button>
          </div>
        </div>
      </header>

      {/* Main content area */}
      <div className="flex flex-1 min-h-0 overflow-hidden rounded-none lg:rounded-2xl border-y lg:border border-border-subtle bg-surface lg:shadow-xl lg:ring-1 lg:ring-black/5 dark:lg:ring-white/5">
        {/* Left sidebar - Agent list (desktop only; mobile uses a sheet) */}
        <aside className="hidden lg:flex w-64 shrink-0 border-r border-border-subtle bg-main flex-col">
          <div className="p-4 border-b border-border-subtle space-y-2">
            <h3 className="text-[10px] font-black uppercase tracking-[0.2em] text-text-dim/60">{t("nav.agents")}</h3>
            <button
              onClick={() => setShowHandAgents((value) => !value)}
              aria-pressed={showHandAgents}
              className={`inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[11px] font-bold transition-colors ${
                showHandAgents
                  ? "border-brand/30 bg-brand/10 text-brand"
                  : "border-border-subtle bg-surface text-text-dim hover:border-brand/20 hover:text-brand"
              }`}
            >
              <span>{t("agents.show_hand_agents", { defaultValue: "Show hand agents" })}</span>
            </button>
          </div>
          <div className="flex-1 overflow-y-auto p-3 space-y-2 scrollbar-thin">
            {picker.standalone.length === 0 && picker.handGroups.length === 0 ? (
              <div className="p-4 text-center text-text-dim text-sm">{t("common.no_data")}</div>
            ) : (
              <>
                {picker.standalone.length > 0 && (
                  <div className="space-y-2">
                    {picker.handGroups.length > 0 && (
                      <h4 className="px-1 pt-1 text-[10px] font-black uppercase tracking-[0.2em] text-text-dim/60">
                        {t("chat.group_standalone", { defaultValue: "Standalone" })}
                      </h4>
                    )}
                    {picker.standalone.map((agent) => renderAgentButton(agent))}
                  </div>
                )}
                {picker.handGroups.map((group) => (
                  <div key={group.hand_id} className="space-y-2 pt-3">
                    <h4 className="px-1 text-[10px] font-black uppercase tracking-[0.2em] text-text-dim/60 flex items-center gap-1.5">
                      {group.hand_icon && <span aria-hidden="true">{group.hand_icon}</span>}
                      <span>{group.hand_name}</span>
                    </h4>
                    {group.agents.map((agent) =>
                      renderAgentButton(agent, agent.role, agent.isCoordinator, agent.membershipKey),
                    )}
                  </div>
                ))}
              </>
            )}
          </div>
        </aside>

        {/* Right side - Chat area */}
        <main className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden bg-main/10 relative">
          {/* Background decoration */}
          <div className="absolute inset-0 pointer-events-none opacity-30">
            <div className="absolute top-0 left-0 w-64 h-64 bg-brand/5 rounded-full blur-3xl" />
            <div className="absolute bottom-0 right-0 w-48 h-48 bg-accent/5 rounded-full blur-3xl" />
          </div>

          {/* Mobile agent picker — slide-in sheet from the left. The backing
              <aside> is desktop-only (`hidden lg:flex`), so on mobile we mount
              an absolutely-positioned drawer over the chat area instead of
              consuming a fixed width. */}
          {mobileSheetOpen && (
            <div className="lg:hidden absolute inset-0 z-40">
              <div
                className="absolute inset-0 bg-black/60 backdrop-blur-sm"
                onClick={() => setMobileSheetOpen(false)}
                aria-hidden="true"
              />
              <div
                role="dialog"
                aria-modal="true"
                aria-label={t("nav.agents")}
                className="absolute inset-y-0 left-0 w-[80%] max-w-xs bg-main border-r border-border-subtle flex flex-col shadow-xl"
              >
                <div className="p-3 border-b border-border-subtle flex items-center justify-between">
                  <h3 className="text-[10px] font-black uppercase tracking-[0.2em] text-text-dim">{t("nav.agents")}</h3>
                  <button
                    type="button"
                    onClick={() => setMobileSheetOpen(false)}
                    className="h-8 w-8 rounded-lg flex items-center justify-center text-text-dim hover:text-brand hover:bg-surface-hover"
                    aria-label={t("common.close", { defaultValue: "Close" })}
                  >
                    <X className="h-4 w-4" />
                  </button>
                </div>
                <div className="px-3 pt-3">
                  <button
                    onClick={() => setShowHandAgents((value) => !value)}
                    aria-pressed={showHandAgents}
                    className={`inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[11px] font-bold transition-colors ${
                      showHandAgents
                        ? "border-brand/30 bg-brand/10 text-brand"
                        : "border-border-subtle bg-surface text-text-dim hover:border-brand/20 hover:text-brand"
                    }`}
                  >
                    <span>{t("agents.show_hand_agents", { defaultValue: "Show hand agents" })}</span>
                  </button>
                </div>
                <div className="flex-1 overflow-y-auto p-3 space-y-2 scrollbar-thin">
                  {picker.standalone.length === 0 && picker.handGroups.length === 0 ? (
                    <div className="p-4 text-center text-text-dim text-sm">{t("common.no_data")}</div>
                  ) : (
                    <>
                      {picker.standalone.length > 0 && (
                        <div className="space-y-2">
                          {picker.handGroups.length > 0 && (
                            <h4 className="px-1 pt-1 text-[10px] font-black uppercase tracking-[0.2em] text-text-dim">
                              {t("chat.group_standalone", { defaultValue: "Standalone" })}
                            </h4>
                          )}
                          {picker.standalone.map((agent) => renderAgentButton(agent))}
                        </div>
                      )}
                      {picker.handGroups.map((group) => (
                        <div key={group.hand_id} className="space-y-2 pt-3">
                          <h4 className="px-1 text-[10px] font-black uppercase tracking-[0.2em] text-text-dim flex items-center gap-1.5">
                            {group.hand_icon && <span aria-hidden="true">{group.hand_icon}</span>}
                            <span>{group.hand_name}</span>
                          </h4>
                          {group.agents.map((agent) =>
                            renderAgentButton(agent, agent.role, agent.isCoordinator, agent.membershipKey),
                          )}
                        </div>
                      ))}
                    </>
                  )}
                </div>
                <div className="p-3 border-t border-border-subtle">
                  <button
                    onClick={() => { void agentsQuery.refetch(); }}
                    className="w-full inline-flex items-center justify-center gap-2 px-3 py-2 rounded-lg text-xs font-medium text-text-dim hover:text-brand hover:bg-surface-hover transition-colors"
                  >
                    <RefreshCw className={`h-3.5 w-3.5 ${agentsQuery.isFetching ? "animate-spin" : ""}`} />
                    <span>{t("common.refresh", { defaultValue: "Refresh" })}</span>
                  </button>
                </div>
              </div>
            </div>
          )}

          {selectedAgentId && (
            <ConnectionBar
              onOpenMobileSheet={() => setMobileSheetOpen(true)}
              agentName={selectedAgent?.name || ""}
              isLoading={isLoading}
              messageCount={messages.length}
              onClear={() => { void clearHistory(); }}
              onExport={handleExport}
              onStartExportSelection={() => setExportSelection(new Set(messages.map((m) => m.id)))}
              wsConnected={wsConnected}
              modelName={selectedAgent?.model_name}
              modelProvider={selectedAgent?.model_provider}
              sessions={sessionsQuery.data}
              activeSessionId={activeSessionId}
              onSwitchSession={handleSwitchSession}
              onNewSession={handleNewSession}
              onDeleteSession={handleDeleteSession}
              agentId={selectedAgentId}
              isHand={selectedAgent?.is_hand}
              onModelChange={() => void agentsQuery.refetch()}
              onOpenConfig={() => navigate({ to: "/config/tools" })}
              webSearchAugmentation={selectedAgent?.web_search_augmentation}
              webSearchAvailable={webSearchAvailable}
              attached={attachEnabled && sessionStream.isAttached}
              attachedEventCount={sessionStream.events.length}
              onWebSearchChange={async (mode) => {
                try {
                  // Branch in the caller — only the caller knows from the
                  // cached agent detail whether this is a hand role.
                  await patchAgentRuntimeConfigMutation.mutateAsync({
                    agentId: selectedAgentId,
                    isHand: selectedAgent?.is_hand === true,
                    config: { web_search_augmentation: mode },
                  });
                  await agentsQuery.refetch();
                } catch { /* Config update failure — non-critical */ }
              }}
            />
          )}

          {/*
            Session tabs, only once there are two: a single tab is a label pretending to be a control, and the header already names the conversation you are in.
          */}
          {showSessionTabs && (
            <div className="flex items-center border-b border-border-subtle/50 pr-1">
              <div
                role="tablist"
                aria-label={t("chat.session_tabs", { defaultValue: "Open conversations" })}
                className="flex min-w-0 flex-1 items-center gap-1 overflow-x-auto px-2 py-1 scrollbar-thin"
              >
                {agentTabs.map((sessionId) => {
                  const isActive = sessionId === activeSessionId;
                  const isRoving = tabNav.tabIndexFor(sessionId) === 0;
                  return (
                    <div
                      key={sessionId}
                      id={chatSessionTabId(sessionId)}
                      role="tab"
                      aria-selected={isActive}
                      aria-controls={CHAT_SESSION_PANEL_ID}
                      // The close button inside the tab is presentational to
                      // AT, so Delete on the tab is the announced close path.
                      aria-keyshortcuts="Delete"
                      tabIndex={isRoving ? 0 : -1}
                      onClick={() => { if (!isActive) void handleSwitchSession(sessionId); }}
                      onKeyDown={(event) => handleTabKeyDown(event, sessionId)}
                      className={`group flex shrink-0 cursor-pointer items-center gap-1 rounded-t-lg border-b-2 px-2 py-1 text-[11px] transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand focus-visible:ring-inset ${
                        isActive
                          ? "border-brand bg-brand/5 text-brand font-bold"
                          : "border-transparent text-text-dim hover:text-text-main hover:bg-surface-hover"
                      }`}
                    >
                      <span className="max-w-[16ch] truncate">
                        {pickSessionDropdownLabel(sessionId, sessionsQuery.data) ?? sessionId.slice(0, 8)}
                      </span>
                      <button
                        type="button"
                        // Out of the tab order on purpose (#8597): the tab is
                        // the tab stop and the close button must not interleave
                        // with the roving tabindex. Delete/Backspace on the tab
                        // is the keyboard path.
                        tabIndex={-1}
                        onClick={(event) => { event.stopPropagation(); handleCloseTab(sessionId); }}
                        aria-label={t("chat.session_tab_close", { defaultValue: "Close this tab" })}
                        title={t("chat.session_tab_close_hint", {
                          defaultValue: "Closes the tab. The conversation is kept.",
                        })}
                        // Hidden on hover-capable devices to keep the strip
                        // quiet, always visible on touch screens where there is
                        // no hover to reveal it. h-6/w-6 keep the hit target at
                        // the 24 px WCAG 2.5.8 minimum while the icon stays 10 px.
                        className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded opacity-0 transition-opacity hover:text-error group-hover:opacity-100 pointer-coarse:opacity-100"
                      >
                        <X className="h-2.5 w-2.5" />
                      </button>
                    </div>
                  );
                })}
              </div>
              {/* New tab lives beside the tablist, not inside it: a tablist's children are tabs, and a plain button there reads as one (#8597). */}
              <button
                type="button"
                onClick={() => { void handleNewSession(); }}
                aria-label={t("chat.new_session", { defaultValue: "New session" })}
                className="ml-1 shrink-0 rounded-lg p-1 text-text-dim hover:text-brand hover:bg-surface-hover"
              >
                <Plus className="h-3 w-3" />
              </button>
            </div>
          )}

          {/*
            Message area.

            The scale is `zoom` rather than a `font-size` the children inherit:
            Tailwind's size utilities are `rem`-based, so a container font-size
            scales none of them, and the transcript's subtree reaches
            `MarkdownContent`, which other pages share and so cannot be moved
            to `em` units for this. `zoom` reaches the whole subtree — type,
            padding, avatars, code blocks — with one declaration and no shared
            component touched.
            It applies to this scroller only, so the composer, the header and
            anything portalled to the body keep their own size.
          */}
          <div
            // The message area is the panel the session tabs control. It is
            // only a tabpanel while the strip is rendered — a lone
            // conversation has no tabs to explain it (#8597).
            id={showSessionTabs ? CHAT_SESSION_PANEL_ID : undefined}
            role={showSessionTabs ? "tabpanel" : undefined}
            aria-labelledby={
              showSessionTabs && panelLabelledBySessionId
                ? chatSessionTabId(panelLabelledBySessionId)
                : undefined
            }
            className="flex-1 min-h-0 overflow-y-auto p-2 sm:p-4 scrollbar-thin"
            style={{ zoom: chatScale }}
            data-testid="chat-message-area"
          >
            <div className="w-full space-y-4 sm:space-y-6">
            {!selectedAgentId ? (
              <div className="h-full flex flex-col items-center justify-center text-center relative">
                <div className="absolute inset-0 bg-linear-to-b from-transparent via-transparent to-main/50" />
                <div className="relative">
                  <div className="w-24 h-24 rounded-3xl bg-linear-to-br from-brand/20 to-accent/20 flex items-center justify-center mb-6 ring-4 ring-brand/10">
                    <MessageCircle className="h-12 w-12 text-brand" />
                  </div>
                  <div className="absolute inset-0 rounded-3xl bg-brand/10 animate-pulse" />
                </div>
                <h3 className="text-2xl font-black mb-2">{t("chat.select_agent")}</h3>
                <p className="text-sm text-text-dim max-w-xs">{t("chat.select_agent_desc")}</p>
              </div>
            ) : messages.length === 0 ? (
              <div className="h-full flex flex-col items-center justify-center text-center">
                <div className="w-20 h-20 rounded-2xl bg-linear-to-br from-brand/10 to-accent/10 flex items-center justify-center mb-4 ring-2 ring-brand/10">
                  <Bot className="h-10 w-10 text-brand" />
                </div>
                <h3 className="text-base font-black">{selectedAgent?.name}</h3>
                <p className="text-sm text-text-dim mt-2">{t("chat.welcome_system")}</p>
              </div>
            ) : (
              <div className="space-y-6">
                {/* Load-earlier button — shown when history exceeds the render window */}
                {messages.length > visibleCount && (
                  <button
                    onClick={() => setVisibleCount(prev => prev + 50)}
                    className="w-full py-2 px-4 rounded-xl text-xs font-semibold text-text-dim bg-main hover:bg-surface-hover border border-border-subtle transition-colors"
                  >
                    {t("chat.load_earlier_messages", { count: messages.length - visibleCount, defaultValue: `Load ${messages.length - visibleCount} earlier messages` })}
                  </button>
                )}
                {exportSelection !== null && (
                  <div className="sticky top-0 z-10 flex flex-wrap items-center gap-2 rounded-xl border border-brand/30 bg-surface/95 px-3 py-2 backdrop-blur print:hidden">
                    <span className="text-[11px] font-bold text-brand">
                      {t("chat.export_selected_count", {
                        count: exportSelection.size,
                        defaultValue: `${exportSelection.size} selected`,
                      })}
                    </span>
                    <button
                      type="button"
                      onClick={() => setExportSelection(new Set(messages.map((m) => m.id)))}
                      className="rounded-lg px-2 py-1 text-[11px] text-text-dim hover:text-brand hover:bg-surface-hover"
                    >
                      {t("chat.export_select_all", { defaultValue: "Select all" })}
                    </button>
                    <button
                      type="button"
                      onClick={() => setExportSelection(new Set())}
                      className="rounded-lg px-2 py-1 text-[11px] text-text-dim hover:text-brand hover:bg-surface-hover"
                    >
                      {t("chat.export_select_none", { defaultValue: "Clear" })}
                    </button>
                    <label className="flex items-center gap-1.5 text-[11px] text-text-dim">
                      <input
                        type="checkbox"
                        checked={exportThinking}
                        onChange={(e) => setExportThinking(e.target.checked)}
                        className="h-3 w-3 accent-brand"
                      />
                      {/* Off by default: reasoning traces are long, and they are
                          the part most likely to carry something the operator
                          would not paste elsewhere. */}
                      {t("chat.export_include_reasoning", { defaultValue: "Include reasoning" })}
                    </label>
                    <div className="ml-auto flex items-center gap-1.5">
                      <button
                        type="button"
                        onClick={() => runExport("download")}
                        className="inline-flex items-center gap-1 rounded-lg border border-brand/30 bg-brand/10 px-2 py-1 text-[11px] font-bold text-brand hover:bg-brand/20"
                      >
                        <Download className="h-3 w-3" />
                        {t("chat.export_as_markdown_short", { defaultValue: "Markdown" })}
                      </button>
                      <button
                        type="button"
                        onClick={() => runExport("print")}
                        className="rounded-lg border border-border-subtle px-2 py-1 text-[11px] font-bold text-text-dim hover:text-brand"
                      >
                        {t("chat.export_print", { defaultValue: "Print" })}
                      </button>
                      <button
                        type="button"
                        onClick={() => setExportSelection(null)}
                        aria-label={t("chat.export_cancel", { defaultValue: "Cancel export" })}
                        className="rounded-lg p-1 text-text-dim hover:text-brand"
                      >
                        <X className="h-3 w-3" />
                      </button>
                    </div>
                  </div>
                )}
                <CompactionSummaryBanner summary={compactedSummary} isCompacting={isCompacting} />
                {messages.slice(-visibleCount).map(msg => (
                  <MessageBubble
                    key={msg.id}
                    message={msg}
                    usageFooter={usageFooter}
                    agentId={selectedAgent?.id}
                    agentName={selectedAgent?.name}
                    agentAvatarSrc={selectedAgentAvatarSrc}
                    agentEmoji={selectedAgent?.identity?.emoji}
                    userName={userName}
                    userEmoji={me?.emoji}
                    userAvatarSrc={userAvatarSrc}
                    onCopy={handleCopy}
                    copied={copiedMessageId === msg.id}
                    onSpeak={ttsAvailable ? tts.toggle : undefined}
                    isSpeaking={tts.speakingMessageId === msg.id}
                    ttsStatus={tts.speakingMessageId === msg.id ? tts.status : "idle"}
                    ttsAvailable={ttsAvailable}
                    selected={exportSelection?.has(msg.id)}
                    onToggleSelected={exportSelection === null ? undefined : toggleExportSelected}
                  />
                ))}
                {/* Inline approval cards for pending requests */}
                {pendingApprovals.map(approval => (
                  <ApprovalCard key={approval.id} approval={approval} onResolved={removeApproval} />
                ))}
                {limitReached && (
                  <LimitReachedBanner
                    onNewSession={handleNewSession}
                    creating={createSessionMutation.isPending}
                  />
                )}
                <div ref={messagesEndRef} />
              </div>
            )}
            </div>
          </div>

          {/* Input area — sticks to the bottom of the chat column. The
              app-shell's <main> already keeps this row above the
              MobileBottomTabs (lg:hidden, ~56px + safe-area), so we don't
              need a separate fixed bar here. */}
          <div className={`shrink-0 pt-2 px-2 pb-2 sm:pt-4 sm:px-4 sm:pb-4 border-t border-border-subtle bg-surface transition-opacity ${!selectedAgentId ? "opacity-30 pointer-events-none" : ""}`}>
            <TurnQueueStrip
              agentId={selectedAgentId ?? ""}
              // The chat runs on the URL session when one is pinned, else on
              // the agent's canonical session — the same lane the kernel gates.
              sessionId={urlSessionId ?? selectedAgent?.session_id ?? ""}
              refreshKey={queueRevision}
            />
            <ChatInput
              agentId={selectedAgentId ?? ""}
              onSend={sendMessage}
              onStop={stopMessage}
              isStreaming={isStreaming}
              disabled={isStreaming}
              inputDisabled={isStreaming}
              placeholder={isStreaming ? t("chat.generating") : selectedAgentId ? t("chat.input_placeholder_with_agent", { name: selectedAgent?.name }) : t("chat.transmit_command")}
              authMissing={isAuthUnavailable(selectedAgent?.auth_status)}
              authStatus={selectedAgent?.auth_status}
              providerName={selectedAgent?.model_provider}
              supportsThinking={selectedAgent?.supports_thinking}
              sttAvailable={sttAvailable}
              reasoningEfforts={reasoningEfforts}
              modelName={selectedAgent?.model_name}
              sessionReasoningEffort={sessionReasoningEffort}
              onPinReasoning={handlePinReasoning}
              onUnpinReasoning={handleUnpinReasoning}
              reasoningPinPending={setSessionReasoning.isPending}
              reasoningPinError={reasoningPinError}
              canPinReasoning={canPinReasoning}
            />
          </div>
        </main>

        {/* The panel beside the conversation — the same terminal as /terminal, or
            a read-only look at what the agent's tools wrote in its workspace.
            One rail with tabs rather than two rails: side by side they would
            leave less chat than a desktop screen has. Desktop only, like the
            agent sidebar. */}
        {sidePanelOpen && isChatDesktop && (
          <SidePanelRail
            ariaLabel={t("chat.side_panel")}
            tabs={[
              ...(terminalEnabled === true
                ? [{ id: "terminal" as const, label: t("chat.terminal_rail"), icon: TerminalIcon }]
                : []),
              { id: "files" as const, label: t("chat.rail_files_tab"), icon: FolderOpen },
            ]}
            activeId={sidePanelTab === "terminal" && terminalEnabled !== true ? "files" : sidePanelTab}
            onSelectTab={(id) => setSidePanelTab(id === "files" ? "files" : "terminal")}
            onClose={() => setSidePanelOpen(false)}
            closeLabel={t("chat.side_panel_close")}
          >
            {sidePanelTab === "terminal" && terminalEnabled === true ? (
              <TerminalPanel embedded />
            ) : (
              <WorkspacePreviewPanel agentId={selectedAgentId ?? ""} />
            )}
          </SidePanelRail>
        )}
      </div>
    </div>
  );
}
