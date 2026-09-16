import type { generated } from "../../../app/ipc/pillars";

export type ChannelConfig = generated.alerts.ChannelConfig;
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
      return { Ntfy: { server_url: "", server_url_set: false, topic: "", topic_set: false } };
    case "Gotify":
      return { Gotify: { server_url: "", server_url_set: false } };
    case "Smtp":
      return {
        Smtp: {
          host: "",
          port: 587,
          tls: "StartTls",
          username: null,
          username_set: false,
          from: "",
          to: [],
        },
      };
  }
}

/** What may be shown of each value the agent withheld, or `null` when none is stored. */
export interface StoredChannelFields {
  serverUrl: string | null;
  topic: string | null;
  username: string | null;
}

/**
 * Reads the `*_set` flags of a channel's Read-tier form (item 4-11). A server
 * URL shows its origin; a topic or username shows nothing but "set".
 */
export function storedChannelFields(kind: ChannelKind | undefined): StoredChannelFields {
  const none: StoredChannelFields = { serverUrl: null, topic: null, username: null };
  if (kind === undefined || typeof kind === "string") return none;
  if ("Ntfy" in kind) {
    const { server_url, server_url_set, topic_set } = kind.Ntfy;
    return { ...none, serverUrl: server_url_set ? server_url : null, topic: topic_set ? "" : null };
  }
  if ("Gotify" in kind) {
    const { server_url, server_url_set } = kind.Gotify;
    return { ...none, serverUrl: server_url_set ? server_url : null };
  }
  return { ...none, username: kind.Smtp.username_set ? "" : null };
}

/**
 * The form's starting state for a channel: every value kept by its `*_set`
 * flag is blanked, so the redacted display text is never sent back on save.
 */
export function channelForEdit(config: ChannelConfig): ChannelConfig {
  const { kind } = config;
  if (typeof kind === "string") return config;
  if ("Ntfy" in kind) {
    const ntfy = kind.Ntfy;
    return {
      ...config,
      kind: {
        Ntfy: {
          ...ntfy,
          server_url: ntfy.server_url_set ? "" : ntfy.server_url,
          topic: ntfy.topic_set ? "" : ntfy.topic,
        },
      },
    };
  }
  if ("Gotify" in kind) {
    const gotify = kind.Gotify;
    return {
      ...config,
      kind: { Gotify: { ...gotify, server_url: gotify.server_url_set ? "" : gotify.server_url } },
    };
  }
  const smtp = kind.Smtp;
  return {
    ...config,
    kind: { Smtp: { ...smtp, username: smtp.username_set ? null : smtp.username } },
  };
}
