import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Download, Plus, RefreshCw, Trash2, Upload } from "lucide-react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import {
  getWarden,
  wardenExport,
  wardenImport,
  wardenSourceAdd,
  wardenSourceRemove,
  wardenSourceUpdate,
  wardenSourcesExport,
  wardenSourcesImport,
  type WardenData,
  type WardenSource,
} from "../api/fork";
import { ago, num } from "../format";
import type { MessageKey } from "../i18n";
import { useSaveSettings, useSettings } from "../settings";
import { Failure, Loading, SettingsSection } from "../ui";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

const POLL_MS = 10_000;

const trustLabels: Record<string, MessageKey> = {
  full: "warden.trust.full",
  corroborate: "warden.trust.corroborate",
  observe: "warden.trust.observe",
};

/** A trust level is a value the server sets; an unknown one shows its identifier. */
function TrustLabel({ value }: { value: string }) {
  const { t } = useTranslation();
  const key = trustLabels[value];
  return key === undefined ? <span lang="en">{value}</span> : t(key);
}

export function WardenPanel({ title, description }: { title: string; description: string }) {
  const { t } = useTranslation();
  const settings = useSettings();
  const save = useSaveSettings();
  const client = useQueryClient();
  const warden = useQuery({
    queryKey: ["warden"],
    queryFn: () => getWarden(),
    refetchInterval: POLL_MS,
  });
  const [adding, setAdding] = useState(false);
  const importRef = useRef<HTMLInputElement>(null);
  const sourcesImportRef = useRef<HTMLInputElement>(null);

  const mutateSource = useMutation({
    mutationFn: (fn: () => Promise<unknown>) => fn(),
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: ["warden"] });
      toast.success(t("common.saved"));
    },
    onError: (e) => toast.error((e as Error).message),
  });

  if (settings.isPending || warden.isPending) {
    return (
      <SettingsSection title={title} description={description}>
        <Loading />
      </SettingsSection>
    );
  }
  if (settings.isError) return <SettingsSection title={title} description={description}><Failure error={settings.error as Error} /></SettingsSection>;
  if (warden.isError) return <SettingsSection title={title} description={description}><Failure error={warden.error as Error} /></SettingsSection>;

  const view = settings.data;
  const w = view.settings.warden;
  const data: WardenData = warden.data;
  const patchWarden = (next: Partial<typeof w>) => {
    save.mutate({ ...view.settings, warden: { ...w, ...next } }, {
      onError: (e) => toast.error((e as Error).message),
    });
  };

  const stats: { label: MessageKey; n: number }[] = [
    { label: "warden.stat.dead_entries", n: data.count },
    { label: "warden.stat.local_list", n: data.localCount },
    { label: "warden.stat.effective", n: data.effectiveCount },
    { label: "warden.stat.sources", n: data.sources.length },
  ];

  const download = async (what: () => Promise<unknown>, file: string) => {
    try {
      const doc = await what();
      const blob = new Blob([JSON.stringify(doc, null, 2)], { type: "application/json" });
      const a = document.createElement("a");
      a.href = URL.createObjectURL(blob);
      a.download = file;
      a.click();
      URL.revokeObjectURL(a.href);
    } catch (e) {
      toast.error((e as Error).message);
    }
  };

  const importFile = async (ref: React.RefObject<HTMLInputElement | null>, apply: (doc: unknown) => Promise<unknown>) => {
    const file = ref.current?.files?.[0];
    if (!file) return;
    try {
      apply(JSON.parse(await file.text()));
      toast.success(t("warden.toast.imported"));
      void client.invalidateQueries({ queryKey: ["warden"] });
    } catch (e) {
      toast.error(t("warden.toast.import_failed", { error: (e as Error).message }));
    } finally {
      if (ref.current) ref.current.value = "";
    }
  };

  return (
    <SettingsSection title={title} description={description}>
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
        {stats.map((stat) => (
          <div key={stat.label} className="bg-card rounded-lg border p-3">
            <div className="text-muted-foreground text-xs">{t(stat.label)}</div>
            <div className="mt-0.5 text-xl font-semibold tabular-nums">{num(stat.n)}</div>
          </div>
        ))}
      </div>

      <div className="flex flex-col gap-3">
        <h3 className="font-medium">{t("warden.behaviour")}</h3>
        <label className="flex items-center gap-2 text-sm">
          <Switch checked={w.hideDead} onCheckedChange={(on) => patchWarden({ hideDead: on })} />
          {t("warden.hide_dead")}
        </label>
        <label className="flex items-center gap-2 text-sm">
          <Switch checked={w.backboneScope} onCheckedChange={(on) => patchWarden({ backboneScope: on })} />
          {t("warden.backbone_scope")}
        </label>
        <div className="flex flex-wrap items-end gap-3">
          <div className="flex flex-col gap-1">
            <Label htmlFor="warden-quorum">{t("warden.field.quorum")}</Label>
            <Input
              id="warden-quorum"
              className="w-24"
              inputMode="numeric"
              value={String(w.quorum)}
              onChange={(e) => patchWarden({ quorum: Number(e.target.value) || 1 })}
            />
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="warden-max-entries">{t("warden.field.max_entries")}</Label>
            <Input
              id="warden-max-entries"
              className="w-28"
              inputMode="numeric"
              value={String(w.maxSourceEntries)}
              onChange={(e) => patchWarden({ maxSourceEntries: Number(e.target.value) || 1 })}
            />
          </div>
        </div>
      </div>

      <div className="flex flex-col gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <h3 className="font-medium">{t("warden.sources.title")}</h3>
          <div className="ml-auto flex flex-wrap gap-2">
            <Button variant="outline" size="sm" onClick={() => setAdding(true)}>
              <Plus /> {t("warden.sources.add")}
            </Button>
            <Button variant="outline" size="sm" onClick={() => void download(wardenSourcesExport, "warden-sources.json")}>
              <Download /> {t("warden.sources.export")}
            </Button>
            <Button variant="outline" size="sm" onClick={() => sourcesImportRef.current?.click()}>
              <Upload /> {t("warden.sources.import")}
            </Button>
            <input ref={sourcesImportRef} type="file" accept="application/json" className="hidden" onChange={() => void importFile(sourcesImportRef, (d) => wardenSourcesImport(d) as Promise<unknown>)} />
            <Button variant="outline" size="sm" onClick={() => void download(wardenExport, "warden-backup.json")}>
              <Download /> {t("warden.sources.export_all")}
            </Button>
            <Button variant="outline" size="sm" onClick={() => importRef.current?.click()}>
              <Upload /> {t("warden.sources.import_all")}
            </Button>
            <input ref={importRef} type="file" accept="application/json" className="hidden" onChange={() => void importFile(importRef, (d) => wardenImport(d) as Promise<unknown>)} />
          </div>
        </div>
        <div className="rounded-lg border">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead className="w-10">{t("warden.column.on")}</TableHead>
                <TableHead>{t("warden.column.name")}</TableHead>
                <TableHead className="hidden md:table-cell">{t("warden.column.url")}</TableHead>
                <TableHead>{t("warden.column.trust")}</TableHead>
                <TableHead className="hidden sm:table-cell tabular-nums">{t("warden.column.entries")}</TableHead>
                <TableHead className="hidden lg:table-cell">{t("warden.column.checked")}</TableHead>
                <TableHead className="w-16"></TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {data.sources.map((s) => (
                <SourceRow key={s.id} source={s} disabled={mutateSource.isPending} onMutate={mutateSource} />
              ))}
              {data.sources.length === 0 && (
                <TableRow>
                  <TableCell colSpan={7} className="text-muted-foreground py-6 text-center">
                    {t("warden.sources.empty")}
                  </TableCell>
                </TableRow>
              )}
            </TableBody>
          </Table>
        </div>
      </div>

      <AddSourceDialog
        open={adding}
        onOpenChange={setAdding}
        disabled={mutateSource.isPending}
        onAdd={(body) => mutateSource.mutate(() => wardenSourceAdd(body))}
      />
    </SettingsSection>
  );
}

function SourceRow({
  source: s,
  disabled,
  onMutate,
}: {
  source: WardenSource;
  disabled: boolean;
  onMutate: ReturnType<typeof useMutation<unknown, Error, () => Promise<unknown>>>;
}) {
  const { t } = useTranslation();
  const isLocal = s.id === "local";
  return (
    <TableRow>
      <TableCell>
        <Switch
          checked={s.enabled}
          disabled={disabled || isLocal}
          aria-label={t("warden.sources.enable", { name: s.name })}
          onCheckedChange={(on) => onMutate.mutate(() => wardenSourceUpdate({ id: s.id, enabled: on }))}
        />
      </TableCell>
      <TableCell className="max-w-48 truncate font-medium" title={s.name}>
        {s.name}
        {isLocal && (
          <Badge variant="outline" className="ml-1.5">
            {t("warden.sources.local")}
          </Badge>
        )}
      </TableCell>
      <TableCell className="hidden max-w-64 truncate md:table-cell" title={s.url ?? ""}>
        {s.url ?? "—"}
      </TableCell>
      <TableCell>
        <Select
          value={s.trust}
          disabled={disabled || isLocal}
          onValueChange={(v) => onMutate.mutate(() => wardenSourceUpdate({ id: s.id, trust: v }))}
        >
          <SelectTrigger className="h-8 w-32" aria-label={t("warden.sources.trust_of", { name: s.name })}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="full"><TrustLabel value="full" /></SelectItem>
            <SelectItem value="corroborate"><TrustLabel value="corroborate" /></SelectItem>
            <SelectItem value="observe"><TrustLabel value="observe" /></SelectItem>
          </SelectContent>
        </Select>
      </TableCell>
      <TableCell className="hidden tabular-nums sm:table-cell">{num(s.count)}</TableCell>
      <TableCell className="hidden text-xs whitespace-nowrap lg:table-cell" title={s.status ?? undefined}>
        {s.lastChecked ? ago(s.lastChecked * 1000) : t("warden.sources.never")}
        {s.status && (
          <span className="text-muted-foreground block max-w-40 truncate" lang="en">
            {s.status}
          </span>
        )}
      </TableCell>
      <TableCell>
        {!isLocal && (
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={t("warden.sources.remove", { name: s.name })}
            title={t("warden.sources.remove", { name: s.name })}
            disabled={disabled}
            onClick={() => onMutate.mutate(() => wardenSourceRemove(s.id))}
          >
            <Trash2 />
          </Button>
        )}
      </TableCell>
    </TableRow>
  );
}

function AddSourceDialog({
  open,
  onOpenChange,
  disabled,
  onAdd,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  disabled: boolean;
  onAdd: (body: { kind?: string; name?: string; url?: string; trust?: string; refreshHours?: number }) => void;
}) {
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [trust, setTrust] = useState("full");
  const [refreshHours, setRefreshHours] = useState("24");
  const { t } = useTranslation();
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t("warden.dialog.title")}</DialogTitle>
          <DialogDescription>{t("warden.dialog.description")}</DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3">
          <div className="flex flex-col gap-1">
            <Label htmlFor="w-name">{t("warden.field.name")}</Label>
            <Input
              id="w-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t("warden.dialog.name_placeholder")}
            />
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="w-url">{t("warden.field.url")}</Label>
            <Input id="w-url" value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://…" />
          </div>
          <div className="flex gap-3">
            <div className="flex flex-col gap-1">
              <Label htmlFor="w-trust">{t("warden.field.trust")}</Label>
              <Select value={trust} onValueChange={setTrust}>
                <SelectTrigger id="w-trust" className="w-36">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="full"><TrustLabel value="full" /></SelectItem>
                  <SelectItem value="corroborate"><TrustLabel value="corroborate" /></SelectItem>
                  <SelectItem value="observe"><TrustLabel value="observe" /></SelectItem>
                </SelectContent>
              </Select>
            </div>
            <div className="flex flex-col gap-1">
              <Label htmlFor="w-refresh">{t("warden.field.refresh")}</Label>
              <Input id="w-refresh" className="w-20" inputMode="numeric" value={refreshHours} onChange={(e) => setRefreshHours(e.target.value)} />
            </div>
          </div>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            {t("common.cancel")}
          </Button>
          <Button
            disabled={disabled || !url.trim()}
            onClick={() => {
              onAdd({ kind: "remote", name: name.trim() || undefined, url: url.trim(), trust, refreshHours: Number(refreshHours) || 24 });
              onOpenChange(false);
              setName("");
              setUrl("");
            }}
          >
            <Plus /> {t("warden.dialog.add")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

export { RefreshCw as _WardenRefreshIcon };
