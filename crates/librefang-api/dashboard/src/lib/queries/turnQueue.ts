// Per-conversation turn queue (#8849).
//
// The lane polls because the queue is written by the kernel from any surface and has no event of its own; three seconds is cheap for a lane read and keeps every attached window honest when another one enqueues.

import { queryOptions, useQuery } from "@tanstack/react-query";
import { getTurnQueue } from "../http/client";
import { turnQueueKeys } from "./keys";
import { withOverrides, type QueryOverrides } from "./options";

export const TURN_QUEUE_POLL_MS = 3_000;

export const turnQueueQueries = {
  lane: (agentId: string, sessionId: string) =>
    queryOptions({
      queryKey: turnQueueKeys.lane(agentId, sessionId),
      queryFn: () => getTurnQueue(agentId, sessionId),
      enabled: !!agentId && !!sessionId,
      refetchInterval: TURN_QUEUE_POLL_MS,
    }),
};

export function useTurnQueueLane(
  agentId: string,
  sessionId: string,
  options: QueryOverrides = {},
) {
  return useQuery(withOverrides(turnQueueQueries.lane(agentId, sessionId), options));
}
