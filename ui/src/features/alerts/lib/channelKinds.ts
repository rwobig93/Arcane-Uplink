import type { generated } from "../../../app/ipc/pillars";

export type ChannelKind = generated.alerts.ChannelKind;
export type SmtpTls = generated.alerts.SmtpTls;

export type ChannelKindTag =
  "DesktopToast" | "Webhook" | "Discord" | "Slack" | "Ntfy" | "Gotify" | "Smtp";

export const CHANNEL_KIND_TAGS: ChannelKindTag[] = [
  "DesktopToast",
  "Webhook",
  "Discord",
  "Slack",
  "Ntfy",
  "Gotify",
  "Smtp",
];

export const CHANNEL_KIND_LABELS: Record<ChannelKindTag, string> = {
  DesktopToast: "Desktop toast",
  Webhook: "Webhook",
  Discord: "Discord",
  Slack: "Slack",
  Ntfy: "ntfy",
  Gotify: "Gotify",
  Smtp: "Email (SMTP)",
};

export const SMTP_TLS_OPTIONS: SmtpTls[] = ["None", "StartTls", "Implicit"];

export function channelKindTag(kind: ChannelKind): ChannelKindTag {
  return typeof kind === "string" ? kind : (Object.keys(kind)[0] as ChannelKindTag);
}

/**
 * Only these kinds carry a write-only secret via
 * `ConfigureCommand::SetChannelSecret` per the plan's Corrections
 * (Webhook/Discord/Slack URLs, and ntfy/Gotify/SMTP tokens/passwords) -
 * `DesktopToast` has none.
 */
export function channelKindHasSecret(tag: ChannelKindTag): boolean {
  return tag !== "DesktopToast";
}

export function secretFieldLabel(tag: ChannelKindTag): string {
  switch (tag) {
    case "Webhook":
      return "Webhook URL";
    case "Discord":
      return "Discord webhook URL";
    case "Slack":
      return "Slack webhook URL";
    case "Ntfy":
      return "Access token (optional)";
    case "Gotify":
      return "Application token";
    case "Smtp":
      return "Password";
    default:
      return "Secret";
  }
}

/** A fresh default payload for a `ChannelKind` tag - used when the channel
 * form's kind selector switches variants (new channels only). */
export function defaultChannelKind(tag: ChannelKindTag): ChannelKind {
  switch (tag) {
    case "DesktopToast":
      return "DesktopToast";
    case "Webhook":
      return "Webhook";
    case "Discord":
      return "Discord";
    case "Slack":
      return "Slack";
    case "Ntfy":
      return { Ntfy: { server_url: "", topic: "" } };
    case "Gotify":
      return { Gotify: { server_url: "" } };
    case "Smtp":
      return {
        Smtp: { host: "", port: 587, tls: "StartTls", username: null, from: "", to: [] },
      };
  }
}
