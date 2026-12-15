// Pending turns for the open conversation.
//
// A message sent while the agent is working waits in the daemon's durable queue instead of blocking the request; this strip is where that wait is visible and editable.
// It sits directly above the composer so the operator sees the same list every attached window sees, can drop an entry, or hold the whole lane.
// The lane is read and changed through the `turnQueue` query and mutation hooks, which own the polling and the invalidation.

import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import { ListOrdered, Pause, Play, Trash2 } from "lucide-react";
import type { TurnQueueEntry } from "../lib/http/client";
import { useTurnQueueLane } from "../lib/queries/turnQueue";
import { useDiscardQueuedTurn, useSetTurnQueuePaused } from "../lib/mutations/turnQueue";

interface Props {
  agentId: string;
  sessionId: string;
  /** Bump to force an immediate refresh (e.g. after this window enqueued). */
  refreshKey?: number;
}

function preview(body: string): string {
  const flat = body.replace(/\s+/g, " ").trim();
  return flat.length > 90 ? `${flat.slice(0, 90)}…` : flat;
}

export function TurnQueueStrip({ agentId, sessionId, refreshKey = 0 }: Props) {
  const { t } = useTranslation();
  const laneQuery = useTurnQueueLane(agentId, sessionId);
  const discardMutation = useDiscardQueuedTurn();
  const pauseMutation = useSetTurnQueuePaused();
  const busy = discardMutation.isPending || pauseMutation.isPending;

  // A `queued` frame from this window bumps the key; refetch at once instead of waiting for the poll.
  // The first render already fetches, so only a change after mount triggers this.
  const { refetch } = laneQuery;
  const lastRefreshKey = useRef(refreshKey);
  useEffect(() => {
    if (lastRefreshKey.current === refreshKey) return;
    lastRefreshKey.current = refreshKey;
    void refetch();
  }, [refreshKey, refetch]);

  // A failed read must not nag: the strip simply does not render.
  const lane = laneQuery.isError ? undefined : laneQuery.data;

  const togglePaused = () => {
    if (!lane) return;
    pauseMutation.mutate({ agentId, sessionId, paused: !lane.paused });
  };

  const discard = (entry: TurnQueueEntry) => {
    discardMutation.mutate({ agentId, sessionId, admissionId: entry.admission_id });
  };

  if (!lane) return null;
  const empty = lane.pending.length === 0 && lane.lost.length === 0;
  if (empty && !lane.paused) return null;

  return (
    <div
      className="rounded-xl border border-border-subtle bg-surface-2 px-3 py-2 text-xs"
      role="status"
      aria-live="polite"
    >
      <div className="flex items-center gap-2">
        <ListOrdered className="h-3.5 w-3.5 text-text-dim" aria-hidden="true" />
        <span className="font-semibold text-text">
          {lane.paused
            ? t("chat.queue_paused")
            : t("chat.queue_waiting", { count: lane.pending.length })}
        </span>
        {lane.lost.length > 0 && (
          <span className="text-warning">
            · {t("chat.queue_interrupted", { count: lane.lost.length })}
          </span>
        )}
        <div className="ml-auto flex items-center gap-1">
          <button
            type="button"
            onClick={togglePaused}
            disabled={busy}
            className="inline-flex items-center gap-1 px-2 py-1 rounded-md hover:bg-surface text-text-dim hover:text-text transition-colors disabled:opacity-50"
          >
            {lane.paused ? (
              <Play className="h-3 w-3" aria-hidden="true" />
            ) : (
              <Pause className="h-3 w-3" aria-hidden="true" />
            )}
            <span>{lane.paused ? t("chat.queue_resume") : t("chat.queue_pause")}</span>
          </button>
        </div>
      </div>
      {lane.pending.length > 0 && (
        <ol className="mt-1.5 space-y-1">
          {lane.pending.map((entry, index) => (
            <li key={entry.admission_id} className="flex items-center gap-2 min-w-0">
              <span className="text-text-dim tabular-nums w-4 shrink-0">{index + 1}</span>
              <span className="truncate text-text-muted" title={entry.body}>
                {preview(entry.body)}
              </span>
              <button
                type="button"
                onClick={() => discard(entry)}
                disabled={busy}
                aria-label={t("chat.queue_discard_entry", { position: index + 1 })}
                className="ml-auto p-1 rounded hover:bg-danger/10 text-text-dim hover:text-danger transition-colors disabled:opacity-50"
              >
                <Trash2 className="h-3 w-3" aria-hidden="true" />
              </button>
            </li>
          ))}
        </ol>
      )}
      {lane.lost.length > 0 && (
        <div className="mt-2 rounded-lg border border-warning/30 bg-warning/10 px-2 py-1.5">
          <p className="text-warning font-medium">{t("chat.queue_interrupted_hint")}</p>
          <ul className="mt-1 space-y-1">
            {lane.lost.map((entry) => (
              <li key={entry.admission_id} className="flex items-center gap-2 min-w-0">
                <span className="truncate text-text-muted" title={entry.body}>
                  {preview(entry.body)}
                </span>
                <button
                  type="button"
                  onClick={() => discard(entry)}
                  disabled={busy}
                  className="ml-auto text-warning underline-offset-2 hover:underline disabled:opacity-50"
                >
                  {t("chat.queue_discard")}
                </button>
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}
