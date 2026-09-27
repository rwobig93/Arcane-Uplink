import { useCallback, useEffect, useState } from "react";

import { currentPlatform } from "./client";
import { elevatedPillarRequest, supportsInlineElevation, type ElevationOutcome } from "./elevation";

export interface InlineElevation {
  /**
   * Whether this platform has an in-the-moment consent flow at all. `false`
   * until the platform is known, and `false` forever on Linux and macOS -
   * the affordance must never be rendered there (see
   * [`supportsInlineElevation`]).
   */
  supported: boolean;
  /**
   * Performs one `Configure` command behind a fresh consent prompt. Resolves
   * with the outcome rather than throwing, because "the user cancelled" is a
   * normal result the caller has to treat differently from a failure.
   */
  request: (pillar: string, command: unknown) => Promise<ElevationOutcome>;
}

/**
 * In-the-moment elevation consent (item 19-8), as a hook.
 *
 * Kept here rather than in a feature so the mechanism stays generic over the
 * `Egress`-classified `Configure` set (`ConsentPolicy::TABLE` in
 * `crates/uplink-agent/src/authz.rs`): alert channels hit the identical
 * `ConsentGate` and can adopt this by calling it. Only reachability target
 * creation is wired today, and only that pair is on the elevated helper's
 * allow-list, so any other command is refused - without a prompt - by the
 * host.
 *
 * The caller decides *when* to offer it. This hook never pre-empts: the app
 * asks for elevation only after an action has actually been refused for
 * needing it, which is the behaviour the user asked for.
 */
export function useInlineElevation(): InlineElevation {
  const [supported, setSupported] = useState(false);

  useEffect(() => {
    let active = true;
    void currentPlatform()
      .then((platform) => {
        if (active) setSupported(supportsInlineElevation(platform));
      })
      .catch(() => {
        // An unknown platform gets no affordance, which is the safe default:
        // the button would only lead to a refusal from the host.
        if (active) setSupported(false);
      });
    return () => {
      active = false;
    };
  }, []);

  const request = useCallback(
    (pillar: string, command: unknown) => elevatedPillarRequest(pillar, command),
    [],
  );

  return { supported, request };
}
