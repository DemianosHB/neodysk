import { useMutation } from "@tanstack/react-query";
import { Plus, Send, Trash2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { testMediaServer } from "../api/notifications";
import type { components } from "../api/schema";
import type { MessageKey } from "../i18n";
import { formatPathMap, parsePathMap } from "../path-map";
import { MASK, notAPassword, useSaveSettings, useSettings, uuid } from "../settings";
import { Empty } from "../ui";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

type MediaServer = components["schemas"]["MediaServer"];
type Kind = MediaServer["type"];
type ScanMode = MediaServer["scan_mode"];

const SCAN_MODES: { value: ScanMode; option: MessageKey }[] = [
  { value: "full", option: "media_servers.scan_mode.full_option" },
  { value: "paths", option: "media_servers.scan_mode.paths_option" },
];

/** Product names, not translated. */
const KINDS: { value: Kind; label: string }[] = [
  { value: "plex", label: "Plex" },
  { value: "jellyfin", label: "Jellyfin" },
  { value: "emby", label: "Emby" },
];

function emptyServer(): MediaServer {
  return { id: uuid(), name: "", type: "plex", url: "", token: "", scan_mode: "full", path_map: [] };
}

/** Servers told to rescan their libraries after an import completes (#568). */
export function MediaServers() {
  const { t } = useTranslation();
  const settings = useSettings();
  const save = useSaveSettings();
  const [dialog, setDialog] = useState<{ server: MediaServer; isNew: boolean } | null>(null);
  const [deleting, setDeleting] = useState<string | null>(null);

  const test = useMutation({
    mutationFn: (id: string) => testMediaServer(id),
    onSuccess: (result) => {
      if (result.ok) toast.success(t("media_servers.toast.test_ok"));
      else toast.error(t("media_servers.toast.test_failed", { error: result.error ?? "" }));
    },
    onError: (e) => toast.error((e as Error).message),
  });

  if (!settings.data) return null;
  const view = settings.data;
  const servers = view.settings.notifications.media_servers;

  const patch = (next: MediaServer[], onSuccess: () => void) =>
    save.mutate(
      { settings: { ...view.settings, notifications: { ...view.settings.notifications, media_servers: next } }, revision: view.revision },
      { onSuccess, onError: (e) => toast.error((e as Error).message) },
    );

  const saveServer = (server: MediaServer, isNew: boolean) => {
    if (server.url.trim() === "" || server.token === "") {
      toast.error(t("media_servers.error.required"));
      return;
    }
    // A new server can be listed already, when an earlier save was stored but its answer was lost.
    const listed = servers.some((s) => s.id === server.id);
    if (!isNew && !listed) return void toast.error(t("settings.save.gone"));
    // The answer may come after this dialog was cancelled and another opened.
    const saved = dialog;
    patch(!listed ? [...servers, server] : servers.map((s) => (s.id === server.id ? server : s)), () => {
      setDialog((current) => (current === saved ? null : current));
      toast.success(t("media_servers.toast.saved"));
    });
  };

  return (
    <div className="flex flex-col gap-3 pt-4">
      <div className="flex items-center justify-between gap-2">
        <div>
          <h3 className="font-medium">{t("media_servers.title")}</h3>
          <p className="text-muted-foreground text-sm">{t("media_servers.description")}</p>
        </div>
        <Button size="sm" onClick={() => setDialog({ server: emptyServer(), isNew: true })} className="shrink-0">
          <Plus className="size-4" /> {t("media_servers.add")}
        </Button>
      </div>

      {servers.length === 0 ? (
        <Empty title={t("media_servers.empty.title")}>{t("media_servers.empty.body")}</Empty>
      ) : (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>{t("media_servers.column.server")}</TableHead>
              <TableHead>{t("media_servers.column.type")}</TableHead>
              <TableHead>{t("media_servers.column.scan")}</TableHead>
              <TableHead className="w-0" />
            </TableRow>
          </TableHeader>
          <TableBody>
            {servers.map((s) => (
              <TableRow key={s.id}>
                <TableCell>
                  <div className="font-medium">{s.name || t("media_servers.unnamed")}</div>
                  <div className="text-muted-foreground max-w-72 truncate text-xs">{s.url}</div>
                </TableCell>
                <TableCell>{KINDS.find((k) => k.value === s.type)?.label ?? s.type}</TableCell>
                <TableCell>{s.scan_mode === "paths" ? t("media_servers.scan_mode.paths") : t("media_servers.scan_mode.full")}</TableCell>
                <TableCell className="w-0">
                  <div className="flex items-center gap-1">
                    <Button size="sm" variant="ghost" onClick={() => test.mutate(s.id)} disabled={test.isPending} title={t("media_servers.test")}>
                      <Send className="size-4" />
                    </Button>
                    <Button size="sm" variant="ghost" onClick={() => setDialog({ server: s, isNew: false })}>
                      <span className="text-xs underline">{t("media_servers.edit")}</span>
                    </Button>
                    <Button size="sm" variant="ghost" onClick={() => setDeleting(s.id)} title={t("media_servers.delete.title")}>
                      <Trash2 className="size-4" />
                    </Button>
                  </div>
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}

      {dialog && (
        <ServerDialog
          key={dialog.server.id}
          server={dialog.server}
          isNew={dialog.isNew}
          onClose={() => setDialog(null)}
          onSave={saveServer}
          saving={save.isPending}
        />
      )}

      <Dialog open={deleting !== null} onOpenChange={(open) => !open && setDeleting(null)}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{t("media_servers.delete.title")}</DialogTitle>
            <DialogDescription>{t("media_servers.delete.message")}</DialogDescription>
          </DialogHeader>
          <DialogFooter>
            <Button variant="outline" onClick={() => setDeleting(null)}>{t("common.cancel")}</Button>
            <Button
              variant="destructive"
              disabled={save.isPending}
              onClick={() => {
                if (deleting === null) return;
                patch(servers.filter((s) => s.id !== deleting), () => {
                  setDeleting((current) => (current === deleting ? null : current));
                  toast.success(t("media_servers.toast.removed"));
                });
              }}
            >
              {t("media_servers.delete.confirm")}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

function ServerDialog({
  server,
  isNew,
  onClose,
  onSave,
  saving,
}: {
  saving: boolean;
  server: MediaServer;
  isNew: boolean;
  onClose: () => void;
  onSave: (server: MediaServer, isNew: boolean) => void;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState(server);
  const [mapText, setMapText] = useState(formatPathMap(server.path_map));
  const set = (next: Partial<MediaServer>) => setDraft({ ...draft, ...next });
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{isNew ? t("media_servers.add") : t("media_servers.dialog.edit", { name: server.name })}</DialogTitle>
          <DialogDescription>{t("media_servers.dialog.description")}</DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3">
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="media-server-type">{t("media_servers.field.type")}</Label>
            <Select value={draft.type} onValueChange={(v) => set({ type: v as Kind })}>
              <SelectTrigger id="media-server-type" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {KINDS.map((k) => (
                  <SelectItem key={k.value} value={k.value}>{k.label}</SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="media-server-name">{t("media_servers.field.name")}</Label>
            <Input id="media-server-name" value={draft.name} onChange={(e) => set({ name: e.target.value })} {...notAPassword} />
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="media-server-url">{t("media_servers.field.url")}</Label>
            <Input id="media-server-url" value={draft.url} onChange={(e) => set({ url: e.target.value })} placeholder="http://…" {...notAPassword} />
          </div>
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="media-server-scan-mode">{t("media_servers.field.scan_mode")}</Label>
            <Select value={draft.scan_mode} onValueChange={(v) => set({ scan_mode: v as ScanMode })}>
              <SelectTrigger id="media-server-scan-mode" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {SCAN_MODES.map((m) => (
                  <SelectItem key={m.value} value={m.value}>{t(m.option)}</SelectItem>
                ))}
              </SelectContent>
            </Select>
            <p className="text-muted-foreground text-xs">{t("media_servers.field.scan_mode_hint")}</p>
          </div>
          {draft.scan_mode === "paths" && (
            <div className="flex flex-col gap-1.5">
              <Label htmlFor="media-server-path-map">{t("media_servers.field.path_map")}</Label>
              <Textarea
                id="media-server-path-map"
                value={mapText}
                onChange={(e) => setMapText(e.target.value)}
                placeholder="/data/media => /media"
                spellCheck={false}
                className="font-mono"
              />
              <p className="text-muted-foreground text-xs">{t("media_servers.field.path_map_hint")}</p>
            </div>
          )}
          <div className="flex flex-col gap-1.5">
            <Label htmlFor="media-server-token">{t("media_servers.field.token")}</Label>
            <Input
              id="media-server-token"
              type="password"
              value={draft.token}
              placeholder={draft.token === MASK ? MASK : ""}
              onChange={(e) => set({ token: e.target.value })}
              {...notAPassword}
            />
            <p className="text-muted-foreground text-xs">{t("media_servers.field.token_hint")}</p>
          </div>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>{t("common.cancel")}</Button>
          <Button disabled={saving} onClick={() => onSave({ ...draft, path_map: parsePathMap(mapText) }, isNew)}>{t("common.save")}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
