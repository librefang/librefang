// Per-conversation turn queue mutations (#8849).
//
// Both writes invalidate the lane they changed so the composer strip re-reads it at once instead of waiting for its poll.
// Error presentation is caller-owned: the strip keeps the lane on screen and lets the next poll show the truth.

import { useMutation, useQueryClient } from "@tanstack/react-query";
import { discardQueuedTurn, setTurnQueuePaused } from "../http/client";
import { turnQueueKeys } from "../queries/keys";

export function useDiscardQueuedTurn() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (vars: { agentId: string; sessionId: string; admissionId: string }) =>
      discardQueuedTurn(vars.agentId, vars.admissionId),
    onSettled: (_data, _error, vars) => {
      qc.invalidateQueries({ queryKey: turnQueueKeys.lane(vars.agentId, vars.sessionId) });
    },
  });
}

export function useSetTurnQueuePaused() {
  const qc = useQueryClient();
  return useMutation({
    mutationFn: (vars: { agentId: string; sessionId: string; paused: boolean }) =>
      setTurnQueuePaused(vars.agentId, vars.sessionId, vars.paused),
    onSettled: (_data, _error, vars) => {
      qc.invalidateQueries({ queryKey: turnQueueKeys.lane(vars.agentId, vars.sessionId) });
    },
  });
}
