import { PillarRequestError, pillarClient } from "../../../app/ipc/pillars";
import type { generated } from "../../../app/ipc/pillars";

type ConfigureCommand = generated.alerts.ConfigureCommand;

/**
 * Runs one `alerts` `Configure`-tier command and resolves/rejects in the
 * exact tagged shape `useConfigureCommand` (`ui/src/app/ipc/useConfigureCommand.ts`)
 * already knows how to translate into elevation guidance -
 * `{kind: "notConnected"}` / `{kind: "rejected", code, message}` /
 * `{kind: "failed", message}`. `PillarError` and `IpcCommandError` share
 * that exact shape for these three variants (the two extra `PillarError`
 * variants, `unknownPillar`/`badRequest`/`tierNotAllowed`, never occur here
 * since every command built by `alertsCommands` is well-formed and this
 * feature never issues an `Act`-tier call), so rethrowing the unwrapped
 * `PillarRequestError.error` lets every ack/snooze/rule/channel action reuse
 * the same elevation flow every other Configure-tier control in the app
 * uses, rather than a second bespoke error path.
 */
export async function runAlertsConfigure(command: ConfigureCommand): Promise<void> {
  let reply;
  try {
    reply = await pillarClient.request("alerts", { Configure: command });
  } catch (error) {
    if (error instanceof PillarRequestError) throw error.error;
    throw error;
  }
  if (reply.status === "degraded") {
    throw { kind: "failed", message: reply.reason };
  }
}
