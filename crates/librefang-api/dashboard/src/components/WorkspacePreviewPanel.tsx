import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { FileText, RefreshCw } from "../lib/lucide";
import { formatBytes } from "../lib/format";
import { useAgentWorkspace, useAgentWorkspaceFile } from "../lib/queries/agentWorkspace";

/**
 * What the agent's tools have written in its workspace, beside the conversation
 * that produced it. Read-only by design: the write path for these files is the
 * agent's own tools or its shell (the terminal panel beside this one), and a
 * second editor here would race them.
 */
export function WorkspacePreviewPanel({ agentId }: { agentId: string }) {
  const { t } = useTranslation();
  const [selected, setSelected] = useState<string | null>(null);
  const list = useAgentWorkspace(agentId);
  const file = useAgentWorkspaceFile(agentId, selected ?? "");

  // A path belongs to the agent that produced it: switching agents must
  // not keep showing the previous agent's file.
  useEffect(() => {
    setSelected(null);
  }, [agentId]);

  return (
    <div className="flex-1 min-h-0 flex flex-col">
      <div className="shrink-0 flex items-center gap-2 px-3 py-2 border-b border-border-subtle">
        <span className="text-[10px] font-black uppercase tracking-[0.2em] text-text-dim/60">
          {t("chat.rail_files_title")}
        </span>
        {list.data ? (
          <span className="text-[10px] text-text-dim/50" data-testid="workspace-count">
            {list.data.files.length}
            {list.data.truncated ? "+" : ""}
          </span>
        ) : null}
        <button
          type="button"
          onClick={() => {
            // `refetch()` ignores `enabled: false`, so a query without an
            // agent or a file would go out with an empty id or path and fail.
            if (agentId) void list.refetch();
            if (agentId && selected) void file.refetch();
          }}
          className="ml-auto p-1.5 rounded-lg hover:bg-surface-hover text-text-dim hover:text-text-primary transition-colors"
          aria-label={t("chat.rail_files_refresh")}
          title={t("chat.rail_files_refresh")}
        >
          <RefreshCw className={`h-3.5 w-3.5 ${list.isFetching ? "animate-spin" : ""}`} />
        </button>
      </div>

      <div className="flex-1 min-h-0 overflow-y-auto">
        {!agentId ? (
          // The panel is reachable from the header before any agent is chosen,
          // and the query is disabled then, so `isPending` would never resolve.
          <p className="px-3 py-3 text-xs text-text-dim">{t("agents.select_an_agent")}</p>
        ) : null}
        {agentId && list.isPending ? <p className="px-3 py-3 text-xs text-text-dim">{t("chat.rail_files_loading")}</p> : null}
        {agentId && list.isError ? <p className="px-3 py-3 text-xs text-danger">{t("chat.rail_files_error")}</p> : null}
        {list.data?.files.length === 0 ? (
          <p className="px-3 py-3 text-xs text-text-dim">{t("chat.rail_files_empty")}</p>
        ) : null}
        {list.data?.truncated ? (
          <p className="px-3 pt-2 text-[10px] text-text-dim/70">{t("chat.rail_files_list_truncated")}</p>
        ) : null}
        {list.data && list.data.files.length > 0 ? (
          <ul className="py-1">
            {list.data.files.map((entry) => (
              <li key={entry.path}>
                <button
                  type="button"
                  onClick={() => setSelected(entry.path)}
                  aria-current={selected === entry.path ? "true" : undefined}
                  className="w-full flex items-center gap-2 px-3 py-1.5 text-left hover:bg-surface-hover transition-colors"
                >
                  <FileText className="h-3.5 w-3.5 shrink-0 text-text-dim/60" />
                  <span className="flex-1 truncate font-mono text-[11px] text-text-primary">
                    {entry.path}
                  </span>
                  <span className="shrink-0 text-[10px] text-text-dim/50">
                    {formatBytes(entry.size_bytes)}
                  </span>
                </button>
              </li>
            ))}
          </ul>
        ) : null}
      </div>

      {selected ? (
        <div className="shrink-0 max-h-[55%] min-h-0 border-t border-border-subtle flex flex-col">
          <div className="shrink-0 flex items-center gap-2 px-3 py-1.5">
            <span className="flex-1 truncate font-mono text-[10px] text-text-dim">{selected}</span>
            <button
              type="button"
              onClick={() => setSelected(null)}
              className="text-[10px] uppercase tracking-[0.2em] text-text-dim hover:text-text-primary"
            >
              {t("chat.rail_files_close_preview")}
            </button>
          </div>
          <div className="flex-1 min-h-0 overflow-auto px-3 pb-3">
            {file.isPending ? <p className="text-xs text-text-dim">{t("chat.rail_files_loading")}</p> : null}
            {file.isError ? <p className="text-xs text-danger">{t("chat.rail_files_error")}</p> : null}
            {file.data?.binary ? (
              <p className="text-xs text-text-dim">{t("chat.rail_files_binary")}</p>
            ) : null}
            {file.data && !file.data.binary ? (
              <>
                {file.data.truncated ? (
                  <p className="text-[10px] text-text-dim/70 mb-1">
                    {t("chat.rail_files_truncated", { size: formatBytes(file.data.size_bytes) })}
                  </p>
                ) : null}
                {/* An empty file is an answer, not a missing preview. */}
                <pre className="font-mono text-[11px] whitespace-pre text-text-primary">
                  {file.data.content ?? ""}
                </pre>
              </>
            ) : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}
