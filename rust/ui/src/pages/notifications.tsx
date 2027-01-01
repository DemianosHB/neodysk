import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Plus, Send, Trash2 } from "lucide-react";
import { useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import type { MessageKey } from "../i18n";
import { toast } from "sonner";
import {
  getNotifications,
  NOTIFICATION_EVENTS,
  testNotification,
  type NotificationEventKind,
  type NotificationWebhook,
  type WebhookFormat,
} from "../api/notifications";
import { ago, stamp } from "../format";
import { MASK, notAPassword, useSaveSettings, useSettings, uuid } from "../settings";
import { HttpError } from "../api/client";
import { MediaServers } from "./media-servers";
import { Empty, Loading, NotRefreshed, ReadFailure, SettingsSection, Status } from "../ui";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

const POLL_MS = 10_000;

/** Format names are what the receiver calls itself; the hints are messages. */
const FORMATS: { value: WebhookFormat; label: string }[] = [
  { value: "generic", label: "Generic JSON" },
  { value: "gotify", label: "Gotify" },
  { value: "ntfy", label: "ntfy" },
  { value: "discord", label: "Discord" },
  { value: "slack", label: "Slack" },
  { value: "telegram", label: "Telegram" },
  { value: "pushover", label: "Pushover" },
];

const formatHints: Record<WebhookFormat, MessageKey> = {
  generic: "notifications.format.generic_hint",
  gotify: "notifications.format.gotify_hint",
  ntfy: "notifications.format.ntfy_hint",
  discord: "notifications.format.discord_hint",
  slack: "notifications.format.slack_hint",
  telegram: "notifications.format.telegram_hint",
  pushover: "notifications.format.pushover_hint",
};

/** One whole message per event, so a translator sees the name without the server's identifier. */
const eventLabels: Record<NotificationEventKind, MessageKey> = {
  "health.failed": "notifications.event.health_failed",
  "health.repaired": "notifications.event.health_repaired",
  "par2.repair.succeeded": "notifications.event.par2_succeeded",
  "par2.repair.failed": "notifications.event.par2_failed",
  "watchtower.found": "notifications.event.watchtower_found",
  "watchtower.grab.failed": "notifications.event.watchtower_grab_failed",
  "queue.import.failed": "notifications.event.import_failed",
  "queue.forwarded": "notifications.event.queue_forwarded",
  "queue.import.completed": "notifications.event.import_completed_grouped",
  "media.scan.failed": "notifications.event.media_scan_failed",
  "provider.unreachable": "notifications.event.provider_unreachable",
  "provider.recovered": "notifications.event.provider_recovered",
  takedown: "notifications.event.takedown",
  "write.rejected": "notifications.event.write_rejected",
  "recommendation.warning": "notifications.event.recommendation_warning",
  "backup.remote.failed": "notifications.event.backup_remote_failed",
  "ip.blocked": "notifications.event.ip_blocked",
  "ip.unblocked": "notifications.event.ip_unblocked",
  "login.new_device": "notifications.event.login_new_device",
  "indexer.failing": "notifications.event.indexer_failing",
  "indexer.recovered": "notifications.event.indexer_recovered",
  "subscription.expiring": "notifications.event.subscription_expiring",
};

function emptyWebhook(): NotificationWebhook {
  return {
    id: uuid(),
    name: "",
    url: "",
    format: "generic",
    enabled: true,
    events: [],
    secret: null,
    recipient: "",
  };
}

export function NotificationsPanel({ title, description }: { title: string; description: string }) {
  const { t } = useTranslation();
  const settings = useSettings();
  const save = useSaveSettings();
  const client = useQueryClient();
  const status = useQuery({
    queryKey: ["notifications"],
    queryFn: getNotifications,
    refetchInterval: POLL_MS,
  });
  const [editing, setEditing] = useState<NotificationWebhook | null>(null);
  const [adding, setAdding] = useState<NotificationWebhook | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);

  const test = useMutation({
    mutationFn: (id: string) => testNotification(id),
    onSuccess: (result) => {
      if (result.ok) toast.success(t("notifications.toast.delivered"));
      else if (result.error === null) toast.error(t("notifications.toast.test_failed_unknown"));
      else toast.error(t("notifications.toast.test_failed", { error: result.error }));
      void client.invalidateQueries({ queryKey: ["notifications"] });
    },
    onError: (e) => toast.error((e as Error).message),
  });

  if (!settings.data || !status.data) {
    return (
      <SettingsSection title={title} description={description}>
        <ReadFailure query={[settings, status]} />
        {!settings.error && !status.error && <Loading />}
      </SettingsSection>
    );
  }

  const view = settings.data;
  const webhooks = view.settings.notifications.webhooks;
  const lastById = new Map(status.data.webhooks.map((w) => [w.webhook.id, w.last]));

  // In a dialog a failure is shown inside it (`save.error`); without one, as a toast.
  const patch = (next: NotificationWebhook[], onSuccess?: () => void) => {
    save.mutate(
      { settings: { ...view.settings, notifications: { ...view.settings.notifications, webhooks: next } }, revision: view.revision },
      { onSuccess, onError: onSuccess ? undefined : (e) => toast.error((e as Error).message) },
    );
  };

  const saveWebhook = (webhook: NotificationWebhook) => {
    if (webhook.url.trim() === "") {
      toast.error(t("notifications.error.url_required"));
      return;
    }
    const next = webhooks.some((w) => w.id === webhook.id)
      ? webhooks.map((w) => (w.id === webhook.id ? webhook : w))
      : [...webhooks, webhook];
    patch(next, () => {
      setAdding(null);
      setEditing(null);
      toast.success(t("notifications.toast.saved"));
    });
  };

  const remove = (id: string) => {
    patch(
      webhooks.filter((w) => w.id !== id),
      () => {
        setDeleting(null);
        toast.success(t("notifications.toast.removed"));
      },
    );
  };

  return (
    <SettingsSection title={title} description={description}>
      <NotRefreshed query={[settings, status]} />
      <div className="flex items-center justify-between gap-2">
        <p className="text-muted-foreground text-sm">
          <Trans
            i18nKey="notifications.intro"
            components={{ setting: <span className="font-medium" /> }}
          />
        </p>
        <Button size="sm" onClick={() => setAdding(emptyWebhook())} className="shrink-0">
          <Plus className="size-4" /> {t("notifications.add")}
        </Button>
      </div>

      {webhooks.length === 0 ? (
        <Empty title={t("notifications.empty.title")}>{t("notifications.empty.body")}</Empty>
      ) : (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>{t("notifications.column.webhook")}</TableHead>
              <TableHead>{t("notifications.column.format")}</TableHead>
              <TableHead>{t("notifications.column.events")}</TableHead>
              <TableHead>{t("notifications.column.last_delivery")}</TableHead>
              <TableHead className="w-0" />
            </TableRow>
          </TableHeader>
          <TableBody>
            {webhooks.map((w) => {
              const last = lastById.get(w.id) ?? null;
              // The icon buttons name the webhook they act on, so a row's buttons differ for a screen reader.
              const named = (action: string) =>
                t("notifications.action_for", { action, name: w.name || t("notifications.unnamed") });
              return (
                <TableRow key={w.id}>
                  <TableCell>
                    <div className="flex items-center gap-2">
                      <Switch
                        checked={w.enabled}
                        disabled={save.isPending}
                        onCheckedChange={(on) => patch(webhooks.map((x) => (x.id === w.id ? { ...x, enabled: on } : x)))}
                        aria-label={
                          w.name === ""
                            ? t("notifications.enable_unnamed")
                            : t("notifications.enable", { name: w.name })
                        }
                      />
                      <div>
                        <div className="font-medium break-words">{w.name || t("notifications.unnamed")}</div>
                        <div className="text-muted-foreground max-w-72 truncate text-xs" title={w.url}>
                          {w.url}
                        </div>
                      </div>
                    </div>
                  </TableCell>
                  <TableCell>
                    <Badge variant="outline">{FORMATS.find((f) => f.value === w.format)?.label ?? w.format}</Badge>
                  </TableCell>
                  <TableCell className="text-muted-foreground text-xs">
                    {w.events.length === 0 ? t("notifications.all_events") : t("common.selection.selected", { count: w.events.length })}
                  </TableCell>
                  <TableCell>
                    {last === null ? (
                      <span className="text-muted-foreground text-xs">{t("notifications.never_sent")}</span>
                    ) : (
                      <div className="flex flex-col gap-0.5">
                        <Status tone={last.ok ? "success" : "destructive"} compact>
                          {last.ok ? t("notifications.delivered") : t("notifications.failed")}
                        </Status>
                        <span className="text-muted-foreground text-xs" title={stamp(last.at_ms)}>
                          {ago(last.at_ms)}
                          {last.error ? <span lang="en"> — {last.error}</span> : null}
                        </span>
                      </div>
                    )}
                  </TableCell>
                  <TableCell className="w-0">
                    <div className="flex items-center gap-2">
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => test.mutate(w.id)}
                        disabled={test.isPending}
                        title={t("notifications.send_test")}
                        aria-label={named(t("notifications.send_test"))}
                      >
                        <Send className="size-4" />
                      </Button>
                      <Button size="sm" variant="ghost" onClick={() => setEditing(w)} title={t("notifications.edit")} aria-label={named(t("notifications.edit"))}>
                        <span className="text-xs underline">{t("notifications.edit")}</span>
                      </Button>
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() => setDeleting(w.id)}
                        title={t("notifications.delete_webhook")}
                        aria-label={named(t("notifications.delete_webhook"))}
                      >
                        <Trash2 className="size-4" />
                      </Button>
                    </div>
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      )}

      <WebhookDialog
        key={(adding ?? editing)?.id ?? "closed"}
        open={adding !== null || editing !== null}
        webhook={adding ?? editing}
        onClose={() => {
          setAdding(null);
          setEditing(null);
          save.reset();
        }}
        onSave={saveWebhook}
        saving={save.isPending}
        error={save.error}
      />

      <Dialog
        open={deleting !== null}
        onOpenChange={(open) => {
          if (open) return;
          setDeleting(null);
          save.reset();
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t("notifications.delete.title")}</DialogTitle>
            <DialogDescription>{t("notifications.delete.message")}</DialogDescription>
          </DialogHeader>
          {save.error && <SaveError error={save.error} />}
          <DialogFooter>
            <Button
              variant="outline"
              onClick={() => {
                setDeleting(null);
                save.reset();
              }}
            >{t("common.cancel")}</Button>
            <Button variant="destructive" disabled={save.isPending} onClick={() => deleting !== null && remove(deleting)}>
              {t("notifications.delete.confirm")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <MediaServers />
    </SettingsSection>
  );
}

function SaveError({ error }: { error: Error }) {
  return (
    <p role="alert" lang={error instanceof HttpError && error.server ? "en" : undefined} className="text-destructive text-sm break-words">
      {error.message}
    </p>
  );
}

function WebhookDialog({
  open,
  webhook,
  onClose,
  onSave,
  saving,
  error,
}: {
  open: boolean;
  webhook: NotificationWebhook | null;
  onClose: () => void;
  onSave: (webhook: NotificationWebhook) => void;
  saving: boolean;
  error: Error | null;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState<NotificationWebhook | null>(null);
  // A missing address is said under its field and focus goes there: the buttons may be out of sight in a long dialog.
  const [urlMissing, setUrlMissing] = useState(false);
  const urlInput = useRef<HTMLInputElement>(null);
  const current = draft ?? webhook;
  if (!open || !current) return null;
  const set = (next: Partial<NotificationWebhook>) => setDraft({ ...current, ...next });
  const toggleEvent = (event: NotificationEventKind, on: boolean) => {
    const events = new Set(current.events);
    if (on) events.add(event);
    else events.delete(event);
    set({ events: [...events] });
  };

  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-h-[90vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>
            {webhook && webhook.name !== "" ? t("notifications.dialog.edit", { name: webhook.name }) : t("notifications.add")}
          </DialogTitle>
          <DialogDescription>{t("notifications.dialog.description")}</DialogDescription>
        </DialogHeader>
        {/* A save closes the dialog, so nothing typed after it could be kept. */}
        <fieldset disabled={saving} className="flex min-w-0 flex-col gap-3">
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="webhook-name">{t("notifications.field.name")}</Label>
            <Input id="webhook-name" value={current.name} onChange={(e) => set({ name: e.target.value })} placeholder={t("notifications.placeholder.name")} {...notAPassword} />
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="webhook-url">{t("notifications.field.url")}</Label>
            <Input
              id="webhook-url"
              ref={urlInput}
              value={current.url}
              aria-invalid={urlMissing || undefined}
              aria-describedby={urlMissing ? "webhook-url-error" : undefined}
              onChange={(e) => {
                set({ url: e.target.value });
                setUrlMissing(false);
              }}
              placeholder="https://…"
              {...notAPassword}
            />
            {urlMissing && (
              <p id="webhook-url-error" role="alert" className="text-destructive text-xs">
                {t("notifications.error.url_required")}
              </p>
            )}
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="webhook-format">{t("notifications.field.format")}</Label>
            <Select value={current.format} onValueChange={(v) => set({ format: v as WebhookFormat })}>
              <SelectTrigger id="webhook-format" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {FORMATS.map((f) => (
                  <SelectItem key={f.value} value={f.value}>{f.label}</SelectItem>
                ))}
              </SelectContent>
            </Select>
            <p className="text-muted-foreground text-xs">{t(formatHints[current.format])}</p>
          </div>
          {(current.format === "telegram" || current.format === "pushover") && (
            <div className="flex flex-col gap-1.5">
              <Label htmlFor="webhook-recipient">{current.format === "telegram" ? t("notifications.field.recipient_telegram") : t("notifications.field.recipient_pushover")}</Label>
              <Input id="webhook-recipient" value={current.recipient} onChange={(e) => set({ recipient: e.target.value })} {...notAPassword} />
            </div>
          )}
          <div className="flex flex-col gap-1.5">
            <Label>{t("notifications.field.events")}</Label>
            <div className="grid gap-2 sm:grid-cols-2">
              {NOTIFICATION_EVENTS.map((event) => (
                <label key={event} className="flex items-center gap-2 text-sm">
                  <Checkbox
                    checked={current.events.includes(event)}
                    onCheckedChange={(on) => toggleEvent(event, on === true)}
                  />
                  {t(eventLabels[event])}
                </label>
              ))}
            </div>
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="webhook-secret">{t("notifications.field.secret")}</Label>
            <Input
              id="webhook-secret"
              type="password"
              value={current.secret ?? ""}
              placeholder={current.secret === MASK ? MASK : t("notifications.placeholder.secret")}
              onChange={(e) => set({ secret: e.target.value === "" ? null : e.target.value })}
              {...notAPassword}
            />
            <p className="text-muted-foreground text-xs">
              <Trans i18nKey="notifications.secret_hint" components={{ code: <code /> }} />
            </p>
          </div>
          <label className="flex items-center gap-2 text-sm">
            <Switch checked={current.enabled} onCheckedChange={(on) => set({ enabled: on })} />
            {t("notifications.enabled")}
          </label>
        </fieldset>
        {error && <SaveError error={error} />}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>{t("common.cancel")}</Button>
          <Button
            disabled={saving}
            onClick={() => {
              if (current.url.trim() === "") {
                setUrlMissing(true);
                urlInput.current?.focus();
                return;
              }
              onSave(current);
            }}
          >
            {t("common.save")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
