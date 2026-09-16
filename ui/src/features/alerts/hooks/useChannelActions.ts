import { useCallback } from "react";
import { useQueryClient } from "@tanstack/react-query";

import { useConfigureCommand } from "../../../app/ipc/useConfigureCommand";
import type { generated } from "../../../app/ipc/pillars";
import { alertsCommands } from "../api/alertsClient";
import { runAlertsConfigure } from "../lib/configureAction";

type ChannelConfig = generated.alerts.ChannelConfig;
type Secret = generated.alerts.Secret;

function useInvalidateChannels() {
  const queryClient = useQueryClient();
  return useCallback(() => {
    void queryClient.invalidateQueries({ queryKey: ["pillar", "alerts", { Read: "Channels" }] });
  }, [queryClient]);
}

export function useUpsertChannel() {
  const invalidate = useInvalidateChannels();
  return useConfigureCommand(async (channel: ChannelConfig) => {
    await runAlertsConfigure(alertsCommands.upsertChannel(channel));
    invalidate();
  });
}

export function useDeleteChannel() {
  const invalidate = useInvalidateChannels();
  return useConfigureCommand(async (channelId: string) => {
    await runAlertsConfigure(alertsCommands.deleteChannel(channelId));
    invalidate();
  });
}

/**
 * Write-only secret save: never reads a value back, only ever reports
 * success/failure. Callers must clear their own input state on success (see
 * `ChannelForm`) - this hook has no secret value to echo back even if it
 * wanted to.
 */
export function useSetChannelSecret() {
  const invalidate = useInvalidateChannels();
  return useConfigureCommand(async (channelId: string, secret: Secret) => {
    await runAlertsConfigure(alertsCommands.setChannelSecret(channelId, secret));
    invalidate();
  });
}

/** Send-test action (plan step 7): surfaces success/failure inline via
 * `useConfigureCommand`'s state, never echoing any secret. */
export function useTestChannel() {
  return useConfigureCommand(async (channelId: string) => {
    await runAlertsConfigure(alertsCommands.testChannel(channelId));
  });
}
