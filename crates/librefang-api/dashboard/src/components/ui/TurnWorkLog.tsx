// Inline work log for one assistant turn.
//
// The turn's tool activity is a log, not a set of separate cards: while the
// agent works it reads as a live list (latest step at the bottom), and once the
// turn ends the whole log folds into one line — `Worked for 1m 3s · 7 steps` —
// that expands in place. This mirrors how a person reads a long agent turn:
// the steps are only interesting while they happen, and afterwards the answer
// is what matters.
//
// It replaces the modal panel that used to hide the same list behind a button:
// a modal makes the steps unreadable exactly while they are useful.

import React, { useCallback, useEffect, useId, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { ChevronRight, Loader2, AlertCircle, Wrench } from "lucide-react";
import type { AgentTool } from "../../api";
import { ToolCallCard } from "./ToolCallCard";

export type WorkLogTool = AgentTool & { _call_id?: string };

interface TurnWorkLogProps {
  tools: ReadonlyArray<WorkLogTool>;
  /** When the turn started, for the "Worked for" line. */
  startedAt?: Date;
  /** When the turn ended; absent while it is still running. */
  completedAt?: Date;
  /** True while the turn streams. Defaults to false (finished). */
  running?: boolean;
}

/** `1m 3s`, `42s`, `1h 2m`; never a bare number of milliseconds. */
export function formatWorkedFor(ms: number): string {
  const totalSeconds = Math.max(0, Math.round(ms / 1000));
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) return `${hours}h ${minutes}m`;
  if (minutes > 0) return seconds > 0 ? `${minutes}m ${seconds}s` : `${minutes}m`;
  return `${seconds}s`;
}

export const TurnWorkLog = React.memo(function TurnWorkLog({
  tools,
  startedAt,
  completedAt,
  running = false,
}: TurnWorkLogProps) {
  const { t } = useTranslation();
  const contentId = useId();
  // Running turns read open (the steps are the progress); finished ones fold.
  const [expanded, setExpanded] = useState(running);
  const [inflatedByRun, setInflatedByRun] = useState(running);

  useEffect(() => {
    if (running && !inflatedByRun) {
      setExpanded(true);
      setInflatedByRun(true);
    } else if (!running && inflatedByRun) {
      // The turn finished: fold back to the one-line summary. The flag makes
      // this fire once per run, so a later manual expand is not undone by an
      // unrelated re-render.
      setExpanded(false);
      setInflatedByRun(false);
    }
  }, [running, inflatedByRun]);

  const toggle = useCallback(() => setExpanded((prev) => !prev), []);

  const stats = useMemo(() => {
    let errors = 0;
    let active = 0;
    for (const tool of tools) {
      if (tool.is_error) errors += 1;
      if (tool.running) active += 1;
    }
    return { total: tools.length, errors, active };
  }, [tools]);

  if (tools.length === 0) return null;

  const elapsed = startedAt && completedAt ? completedAt.getTime() - startedAt.getTime() : null;
  const stepsLabel = t("chat.work_log_steps", {
    count: stats.total,
    defaultValue: "{{count}} steps",
  });
  const label = running
    ? t("chat.work_log_running", { defaultValue: "Working…" })
    : elapsed !== null
      ? t("chat.work_log_finished", {
          duration: formatWorkedFor(elapsed),
          defaultValue: "Worked for {{duration}}",
        })
      : t("chat.work_log_done", { defaultValue: "Worked" });

  return (
    <div className="w-full mb-1.5 text-xs">
      <button
        type="button"
        onClick={toggle}
        aria-expanded={expanded}
        aria-controls={contentId}
        className="inline-flex items-center gap-1.5 max-w-full px-2 py-1 rounded-md border border-border-subtle bg-surface text-text-dim hover:text-text hover:border-border transition-colors"
      >
        <ChevronRight
          className={`w-3 h-3 shrink-0 transition-transform ${expanded ? "rotate-90" : ""}`}
          aria-hidden="true"
        />
        {running ? (
          <Loader2 className="w-3 h-3 animate-spin text-brand shrink-0" aria-hidden="true" />
        ) : (
          <Wrench className="w-3 h-3 shrink-0" aria-hidden="true" />
        )}
        <span className="shrink-0 font-medium">{label}</span>
        <span className="shrink-0 text-text-dim/70">· {stepsLabel}</span>
        {stats.errors > 0 && (
          <span
            className="inline-flex items-center gap-0.5 shrink-0 text-danger"
            aria-label={t("chat.work_log_errors", {
              count: stats.errors,
              defaultValue: "{{count}} failed",
            })}
            title={t("chat.work_log_errors", {
              count: stats.errors,
              defaultValue: "{{count}} failed",
            })}
          >
            <AlertCircle className="w-3 h-3" aria-hidden="true" />
            {stats.errors}
          </span>
        )}
      </button>
      {expanded && (
        <div id={contentId} className="mt-1.5 flex flex-col gap-1.5">
          {tools.map((tool, index) => (
            <ToolCallCard key={tool._call_id ?? `${tool.name ?? "tool"}-${index}`} tool={tool} />
          ))}
        </div>
      )}
    </div>
  );
});
