// Typed helpers for the notification webhook routes (`/api/v1/notifications*`).
// They are new in the OpenAPI document; typed locally until the schema is regenerated.

export type NotificationEventKind =
  | "health.failed"
  | "health.repaired"
  | "par2.repair.succeeded"
  | "par2.repair.failed"
  | "watchtower.found"
  | "watchtower.grab.failed"
  | "queue.import.failed"
  | "provider.unreachable"
  | "takedown";

export const NOTIFICATION_EVENTS: { value: NotificationEventKind; label: string }[] = [
  { value: "health.failed", label: "Health check failed" },
  { value: "health.repaired", label: "File repaired" },
  { value: "par2.repair.succeeded", label: "PAR2 repair succeeded" },
  { value: "par2.repair.failed", label: "PAR2 repair failed" },
  { value: "watchtower.found", label: "Watchtower found a release" },
  { value: "watchtower.grab.failed", label: "Watchtower grab failed" },
  { value: "queue.import.failed", label: "Import failed" },
  { value: "provider.unreachable", label: "Provider unreachable" },
  { value: "takedown", label: "Takedown detected" },
];

export type WebhookFormat = "generic" | "gotify" | "ntfy";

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
  const response = await fetch(path, {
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
