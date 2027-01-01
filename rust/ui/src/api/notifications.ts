// Typed helpers for the notification webhook routes (`/api/v1/notifications*`).
// They are new in the OpenAPI document; typed locally until the schema is regenerated.

import { withBase } from "../base";
export type NotificationEventKind =
  | "health.failed"
  | "health.repaired"
  | "par2.repair.succeeded"
  | "par2.repair.failed"
  | "watchtower.found"
  | "watchtower.grab.failed"
  | "queue.import.failed"
  | "queue.forwarded"
  | "queue.import.completed"
  | "media.scan.failed"
  | "provider.unreachable"
  | "provider.recovered"
  | "takedown"
  | "write.rejected"
  | "recommendation.warning"
  | "backup.remote.failed"
  | "ip.blocked"
  | "ip.unblocked"
  | "login.new_device"
  | "indexer.failing"
  | "indexer.recovered"
  | "subscription.expiring";

export const NOTIFICATION_EVENTS: NotificationEventKind[] = [
  "health.failed",
  "health.repaired",
  "par2.repair.succeeded",
  "par2.repair.failed",
  "watchtower.found",
  "watchtower.grab.failed",
  "queue.import.failed",
  "queue.forwarded",
  "queue.import.completed",
  "media.scan.failed",
  "provider.unreachable",
  "provider.recovered",
  "takedown",
  "write.rejected",
  "recommendation.warning",
  "backup.remote.failed",
  "ip.blocked",
  "ip.unblocked",
  "login.new_device",
  "indexer.failing",
  "indexer.recovered",
  "subscription.expiring",
];

export type WebhookFormat =
  | "generic"
  | "gotify"
  | "ntfy"
  | "discord"
  | "slack"
  | "telegram"
  | "pushover";

export type NotificationWebhook = {
  id: string;
  name: string;
  url: string;
  format: WebhookFormat;
  enabled: boolean;
  /** Subscribed events; empty means all events. */
  events: NotificationEventKind[];
  /** Masked by the server; send the mask back to keep the stored secret. */
  secret: string | null;
  /** Telegram chat id or Pushover user key; empty for the other formats. */
  recipient: string;
};

export type DeliveryStatus = {
  ok: boolean;
  /** Unix milliseconds. */
  at_ms: number;
  error: string | null;
};

export type WebhookStatus = {
  webhook: NotificationWebhook;
  last: DeliveryStatus | null;
};

export type NotificationsView = {
  webhooks: WebhookStatus[];
};

async function call<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(withBase(path), {
    credentials: "same-origin",
    ...init,
    headers: { "content-type": "application/json", ...init?.headers },
  });
  const text = await response.text();
  let json: unknown = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = null;
  }
  if (!response.ok) {
    const fail = json as { error?: string } | null;
    throw new Error(fail?.error ?? response.statusText);
  }
  return json as T;
}

export function getNotifications(): Promise<NotificationsView> {
  return call("/api/v1/notifications");
}

export function testNotification(id: string): Promise<{ ok: boolean; error: string | null }> {
  return call("/api/v1/notifications/test", { method: "POST", body: JSON.stringify({ id }) });
}

/** Checks a saved media server's URL and token without starting a scan. */
export function testMediaServer(id: string): Promise<{ ok: boolean; error: string | null }> {
  return call("/api/v1/notifications/media-servers/test", { method: "POST", body: JSON.stringify({ id }) });
}
