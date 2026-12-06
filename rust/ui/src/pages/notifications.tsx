import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Plus, Send, Trash2 } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import {
  getNotifications,
  NOTIFICATION_EVENTS,
  testNotification,
  type NotificationEventKind,
  type NotificationWebhook,
  type WebhookFormat,
} from "../api/notifications";
import { ago, num, stamp } from "../format";
import { MASK, notAPassword, useSaveSettings, useSettings, uuid } from "../settings";
import { Empty, Failure, Loading, SettingsSection, Status } from "../ui";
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

const FORMATS: { value: WebhookFormat; label: string; hint: string }[] = [
  { value: "generic", label: "Generic JSON", hint: "Any webhook receiver: {event, title, message, timestamp, item?}" },
  { value: "gotify", label: "Gotify", hint: "The message URL of a Gotify server, including its app token" },
  { value: "ntfy", label: "ntfy", hint: "The topic URL of an ntfy server; the secret becomes an access token" },
];

function emptyWebhook(): NotificationWebhook {
  return {
    id: uuid(),
    name: "",
    url: "",
    format: "generic",
    enabled: true,
    events: [],
    secret: null,
  };
}

export function NotificationsPanel({ title, description }: { title: string; description: string }) {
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
      if (result.ok) toast.success("Test notification delivered");
      else toast.error(`Test failed: ${result.error ?? "unknown error"}`);
      void client.invalidateQueries({ queryKey: ["notifications"] });
    },
    onError: (e) => toast.error((e as Error).message),
  });

  if (settings.isPending || status.isPending) {
    return (
      <SettingsSection title={title} description={description}>
        <Loading />
      </SettingsSection>
    );
  }
  if (settings.isError) return <SettingsSection title={title} description={description}><Failure error={settings.error as Error} /></SettingsSection>;
  if (status.isError) return <SettingsSection title={title} description={description}><Failure error={status.error as Error} /></SettingsSection>;

  const view = settings.data;
  const webhooks = view.settings.notifications.webhooks;
  const lastById = new Map(status.data.webhooks.map((w) => [w.webhook.id, w.last]));

  const patch = (next: NotificationWebhook[]) => {
    save.mutate(
      { ...view.settings, notifications: { ...view.settings.notifications, webhooks: next } },
      { onError: (e) => toast.error((e as Error).message) },
    );
  };

  const saveWebhook = (webhook: NotificationWebhook) => {
    if (webhook.url.trim() === "") {
      toast.error("Enter the endpoint URL");
      return;
    }
    const next = webhooks.some((w) => w.id === webhook.id)
      ? webhooks.map((w) => (w.id === webhook.id ? webhook : w))
      : [...webhooks, webhook];
    patch(next);
    setAdding(null);
    setEditing(null);
    toast.success("Saved");
  };

  const remove = (id: string) => {
    patch(webhooks.filter((w) => w.id !== id));
    setDeleting(null);
    toast.success("Removed");
  };

  return (
    <SettingsSection title={title} description={description}>
      <div className="flex items-center justify-between gap-2">
        <p className="text-muted-foreground text-sm">
          Webhooks are notified about health, repair, watchtower and import events. Delivery is best-effort and
          never blocks imports or playback. URLs pointing at local or private addresses need
          <span className="font-medium"> Network → Allow private fetch targets</span> first; link-local and
          cloud-metadata addresses are always refused.
        </p>
        <Button size="sm" onClick={() => setAdding(emptyWebhook())} className="shrink-0">
          <Plus className="size-4" /> Add webhook
        </Button>
      </div>

      {webhooks.length === 0 ? (
        <Empty title="No webhooks yet">
          Add a webhook to get notified when a repair fails, a health check finds damage, watchtower finds something,
          or an import fails.
        </Empty>
      ) : (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Webhook</TableHead>
              <TableHead>Format</TableHead>
              <TableHead>Events</TableHead>
              <TableHead>Last delivery</TableHead>
              <TableHead className="w-0" />
            </TableRow>
          </TableHeader>
          <TableBody>
            {webhooks.map((w) => {
              const last = lastById.get(w.id) ?? null;
              return (
                <TableRow key={w.id}>
                  <TableCell>
                    <div className="flex items-center gap-2">
                      <Switch
                        checked={w.enabled}
                        onCheckedChange={(on) => patch(webhooks.map((x) => (x.id === w.id ? { ...x, enabled: on } : x)))}
                        aria-label={`Enable ${w.name || "webhook"}`}
                      />
                      <div>
                        <div className="font-medium">{w.name || "Unnamed webhook"}</div>
                        <div className="text-muted-foreground max-w-72 truncate text-xs">{w.url}</div>
                      </div>
                    </div>
                  </TableCell>
                  <TableCell>
                    <Badge variant="outline">{FORMATS.find((f) => f.value === w.format)?.label ?? w.format}</Badge>
                  </TableCell>
                  <TableCell className="text-muted-foreground text-xs">
                    {w.events.length === 0 ? "All events" : `${num(w.events.length)} selected`}
                  </TableCell>
                  <TableCell>
                    {last === null ? (
                      <span className="text-muted-foreground text-xs">never sent</span>
                    ) : (
                      <div className="flex flex-col gap-0.5">
                        <Status tone={last.ok ? "success" : "destructive"} compact>
                          {last.ok ? "delivered" : "failed"}
                        </Status>
                        <span className="text-muted-foreground text-xs" title={stamp(last.at_ms)}>
                          {ago(last.at_ms)}
                          {last.error ? ` — ${last.error}` : ""}
                        </span>
                      </div>
                    )}
                  </TableCell>
                  <TableCell className="w-0">
                    <div className="flex items-center gap-1">
                      <Button size="sm" variant="ghost" onClick={() => test.mutate(w.id)} disabled={test.isPending} title="Send test notification">
                        <Send className="size-4" />
                      </Button>
                      <Button size="sm" variant="ghost" onClick={() => setEditing(w)} title="Edit">
                        <span className="text-xs underline">Edit</span>
                      </Button>
                      <Button size="sm" variant="ghost" onClick={() => setDeleting(w.id)} title="Delete">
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
        }}
        onSave={saveWebhook}
      />

      <Dialog open={deleting !== null} onOpenChange={(open) => !open && setDeleting(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Remove this webhook?</DialogTitle>
            <DialogDescription>It stops receiving events immediately. Its delivery history is kept.</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setDeleting(null)}>Cancel</Button>
            <Button variant="destructive" onClick={() => deleting !== null && remove(deleting)}>Remove</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </SettingsSection>
  );
}

function WebhookDialog({
  open,
  webhook,
  onClose,
  onSave,
}: {
  open: boolean;
  webhook: NotificationWebhook | null;
  onClose: () => void;
  onSave: (webhook: NotificationWebhook) => void;
}) {
  const [draft, setDraft] = useState<NotificationWebhook | null>(null);
  const current = draft ?? webhook;
  if (!open || !current) return null;
  const set = (next: Partial<NotificationWebhook>) => setDraft({ ...current, ...next });
  const toggleEvent = (event: NotificationEventKind, on: boolean) => {
    const events = new Set(current.events);
    if (on) events.add(event);
    else events.delete(event);
    set({ events: [...events] });
  };
  const format = FORMATS.find((f) => f.value === current.format) ?? {
    value: "generic" as WebhookFormat,
    label: "Generic JSON",
    hint: "Any webhook receiver",
  };

  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="max-h-[90vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{webhook && webhook.name !== "" ? `Edit ${webhook.name}` : "Add webhook"}</DialogTitle>
          <DialogDescription>Where and when this endpoint is called.</DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3">
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="webhook-name">Name</Label>
            <Input id="webhook-name" value={current.name} onChange={(e) => set({ name: e.target.value })} placeholder="Gotify on the NAS" {...notAPassword} />
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="webhook-url">URL</Label>
            <Input id="webhook-url" value={current.url} onChange={(e) => set({ url: e.target.value })} placeholder="https://…" {...notAPassword} />
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="webhook-format">Format</Label>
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
            <p className="text-muted-foreground text-xs">{format.hint}</p>
          </div>
          <div className="flex flex-col gap-1.5">
            <Label>Events (none selected = all)</Label>
            <div className="grid gap-2 sm:grid-cols-2">
              {NOTIFICATION_EVENTS.map((e) => (
                <label key={e.value} className="flex items-center gap-2 text-sm">
                  <Checkbox
                    checked={current.events.includes(e.value)}
                    onCheckedChange={(on) => toggleEvent(e.value, on === true)}
                  />
                  {e.label}
                </label>
              ))}
            </div>
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="webhook-secret">Secret (optional)</Label>
            <Input
              id="webhook-secret"
              type="password"
              value={current.secret ?? ""}
              placeholder={current.secret === MASK ? MASK : "Signing secret / access token"}
              onChange={(e) => set({ secret: e.target.value === "" ? null : e.target.value })}
              {...notAPassword}
            />
            <p className="text-muted-foreground text-xs">
              Generic webhooks sign the body as <code>X-Signature: sha256=HMAC</code>; ntfy sends it as a bearer token.
              It is never included in payloads or logs.
            </p>
          </div>
          <label className="flex items-center gap-2 text-sm">
            <Switch checked={current.enabled} onCheckedChange={(on) => set({ enabled: on })} />
            Enabled
          </label>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>Cancel</Button>
          <Button onClick={() => onSave(current)}>Save</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
