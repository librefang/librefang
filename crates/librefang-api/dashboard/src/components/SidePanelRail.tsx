import { useId, type ComponentType } from "react";

import { X } from "../lib/lucide";

export interface RailTab {
  id: string;
  label: string;
  icon: ComponentType<{ className?: string }>;
}

/**
 * The panel beside the conversation. One shell, several panels behind tabs: two
 * rails side by side would take more width than a desktop screen has left over
 * for the chat. The caller owns which panel is mounted as `children`, so a
 * panel keeps its own state and unmounts when it is switched away — the same
 * contract as closing the rail.
 */
export function SidePanelRail({
  ariaLabel,
  tabs,
  activeId,
  onSelectTab,
  onClose,
  closeLabel,
  children,
}: {
  ariaLabel: string;
  tabs: RailTab[];
  activeId: string;
  onSelectTab: (id: string) => void;
  onClose: () => void;
  closeLabel: string;
  children: React.ReactNode;
}) {
  // The tab↔panel association has to be addressable, and the shell can be
  // mounted more than once in a test render, so the ids come from useId.
  const uid = useId();
  const panelId = `${uid}-panel`;
  const tabId = (id: string) => `${uid}-tab-${id}`;

  const moveTab = (step: number) => {
    const current = tabs.findIndex((tab) => tab.id === activeId);
    if (current < 0) return;
    const next = (current + step + tabs.length) % tabs.length;
    onSelectTab(tabs[next].id);
    // Roving tab stop: the tab that becomes selected has to be focusable, and
    // the click handler never runs on a keyboard move.
    document.getElementById(tabId(tabs[next].id))?.focus();
  };

  return (
    <aside
      className="hidden lg:flex w-[420px] xl:w-[560px] shrink-0 flex-col border-l border-border-subtle bg-main"
      aria-label={ariaLabel}
    >
      <div className="shrink-0 flex items-center gap-1 px-2 py-1.5 border-b border-border-subtle">
        <div role="tablist" className="flex items-center gap-1">
          {tabs.map((tab) => {
            const selected = tab.id === activeId;
            return (
              <button
                key={tab.id}
                role="tab"
                type="button"
                id={tabId(tab.id)}
                aria-controls={panelId}
                aria-selected={selected}
                tabIndex={selected ? 0 : -1}
                onClick={() => onSelectTab(tab.id)}
                onKeyDown={(event) => {
                  if (event.key === "ArrowRight") moveTab(1);
                  if (event.key === "ArrowLeft") moveTab(-1);
                }}
                className={`flex items-center gap-1.5 px-2 py-1.5 rounded-lg text-[10px] font-black uppercase tracking-[0.2em] transition-colors ${
                  selected
                    ? "bg-surface-hover text-text-primary"
                    : "text-text-dim/60 hover:text-text-primary hover:bg-surface-hover"
                }`}
              >
                <tab.icon className="h-3.5 w-3.5" />
                {tab.label}
              </button>
            );
          })}
        </div>
        <button
          onClick={onClose}
          className="ml-auto p-2 rounded-lg hover:bg-surface-hover text-text-dim hover:text-text-primary transition-colors"
          aria-label={closeLabel}
        >
          <X className="h-4 w-4" />
        </button>
      </div>
      <div role="tabpanel" id={panelId} aria-labelledby={tabId(activeId)} className="flex-1 min-h-0 flex flex-col">
        {children}
      </div>
    </aside>
  );
}
