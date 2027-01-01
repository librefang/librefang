import { queryOptions, useQuery } from "@tanstack/react-query";

import { getAgentWorkspaceFile, listAgentWorkspace } from "../http/client";
import { agentWorkspaceKeys } from "./keys";
import { withOverrides, type QueryOverrides } from "./options";

/**
 * The workspace belongs to the agent, not to this browser: its tools and any
 * shell it opens write into it while a turn runs. Nothing here is safe to hold
 * for long, so both reads are fresh on mount and the panel refetches the list
 * when the operator asks for it.
 */
const STALE_MS = 5_000;

export const agentWorkspaceQueries = {
  list: (agentId: string) =>
    queryOptions({
      queryKey: agentWorkspaceKeys.list(agentId),
      queryFn: () => listAgentWorkspace(agentId),
      enabled: !!agentId,
      staleTime: STALE_MS,
    }),

  file: (agentId: string, path: string) =>
    queryOptions({
      queryKey: agentWorkspaceKeys.file(agentId, path),
      queryFn: () => getAgentWorkspaceFile(agentId, path),
      enabled: !!agentId && !!path,
      staleTime: STALE_MS,
    }),
};

export function useAgentWorkspace(agentId: string, options: QueryOverrides = {}) {
  return useQuery(withOverrides(agentWorkspaceQueries.list(agentId), options));
}

export function useAgentWorkspaceFile(
  agentId: string,
  path: string,
  options: QueryOverrides = {},
) {
  return useQuery(withOverrides(agentWorkspaceQueries.file(agentId, path), options));
}
