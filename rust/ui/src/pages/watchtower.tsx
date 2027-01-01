import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowLeft, ListPlus, Plus, RefreshCw, Search, Telescope, TriangleAlert, Trash2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link, useSearchParams } from "react-router";
import { toast } from "sonner";
import {
  discoverCatalogs,
  getWatchtower,
  watchtowerMutate,
  type DiscoveredCatalog,
  type WatchtowerData,
  type WtItem,
  type WtSource,
} from "../api/fork";
import { useAuth } from "../auth";
import { ago, bytes, num } from "../format";
import type { MessageKey } from "../i18n";
import { usePatchSettings, useSettings } from "../settings";
import { ConfirmButton, InfoTip, Loading, NotRefreshed, PAGE, PageHeader, Pager, Panel, ReadFailure, Status, type Tone } from "../ui";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

const POLL_MS = 5000;

// A select shows nothing for an empty value, so "no parameter" has its own value on screen.
const DEFAULT_SCOPE = "default";
const ALL_STATES = "all";
const BY_UPDATE = "updated";
/** The API's scope for a select's value, and back. */
const scopeOf = (choice: string) => (choice === DEFAULT_SCOPE ? "" : choice);
const scopeChoice = (scope: string | null | undefined) => scope || DEFAULT_SCOPE;

const SCOPE_OPTIONS: { value: string; label: MessageKey }[] = [
  { value: DEFAULT_SCOPE, label: "watchtower.scope.default" },
  { value: "latest-season", label: "watchtower.scope.latest_season" },
  { value: "first-season", label: "watchtower.scope.first_season" },
  { value: "all-aired", label: "watchtower.scope.all_aired" },
  { value: "recent", label: "watchtower.scope.recent" },
  { value: "off", label: "watchtower.scope.off" },
];

const STATE_FILTERS: { value: string; label: MessageKey }[] = [
  { value: ALL_STATES, label: "watchtower.filter.all_states" },
  { value: "ready", label: "watchtower.state.ready" },
  { value: "scouting", label: "watchtower.state.not_ready" },
  { value: "unavailable", label: "watchtower.state.unavailable" },
  { value: "parked", label: "watchtower.state.episodes" },
  { value: "expander", label: "watchtower.state.expander" },
];

const SORTS: { value: string; label: MessageKey }[] = [
  { value: BY_UPDATE, label: "watchtower.sort.last_updated" },
  { value: "title", label: "watchtower.sort.title" },
  { value: "recheck", label: "watchtower.sort.recheck" },
  { value: "status", label: "watchtower.sort.status" },
];

/** The server names a source by its kind and an item by its state and type; each has one message. */
const kindLabels: Record<string, MessageKey> = {
  "stremio-catalog": "watchtower.kind.stremio_catalog",
  "url-list": "watchtower.kind.url_list",
  manual: "watchtower.kind.manual",
};

const stateLabels: Record<string, MessageKey> = {
  ready: "watchtower.state.ready",
  scouting: "watchtower.state.not_ready",
  unavailable: "watchtower.state.unavailable",
  parked: "watchtower.state.episodes",
  expander: "watchtower.state.expander",
};

const typeLabels: Record<string, MessageKey> = {
  series: "watchtower.type.series",
  movie: "watchtower.type.movie",
};

/** A value the server names by an identifier shows its message, or the identifier as server text. */
function ValueLabel({ labels, value }: { labels: Record<string, MessageKey>; value: string }) {
  const { t } = useTranslation();
  const key = labels[value];
  return key === undefined ? <span lang="en">{value}</span> : t(key);
}

const stateTone: Record<string, Tone> = {
  ready: "success",
  scouting: "primary",
  unavailable: "destructive",
  parked: "warning",
  expander: "muted",
};

function useParams() {
  const [sp, setSp] = useSearchParams();
  const set = (patch: Record<string, string | undefined>) => {
    const next = new URLSearchParams(sp);
    for (const [k, v] of Object.entries(patch)) {
      if (v === undefined || v === "") next.delete(k);
      else next.set(k, v);
    }
    setSp(next, { replace: false });
  };
  // A value the page does not offer, such as a mistyped link, falls back to the default.
  const known = (name: string, options: { value: string }[], none: string) => {
    const value = sp.get(name);
    return value && value !== none && options.some((o) => o.value === value) ? value : "";
  };
  return {
    state: known("state", STATE_FILTERS, ALL_STATES),
    q: sp.get("q") ?? "",
    sort: known("sort", SORTS, BY_UPDATE),
    expander: sp.get("expander") ?? "",
    offset: Number(sp.get("offset")) || 0,
    set,
  };
}

export function Watchtower() {
  const { t } = useTranslation();
  const p = useParams();
  const client = useQueryClient();
  const query = useQuery({
    queryKey: ["watchtower", p.state, p.q, p.sort, p.expander, p.offset],
    queryFn: () =>
      getWatchtower({
        state: p.state || undefined,
        q: p.q || undefined,
        sort: p.sort || undefined,
        expander: p.expander || undefined,
        offset: p.offset,
        limit: PAGE,
      }),
    placeholderData: keepPreviousData,
    refetchInterval: POLL_MS,
  });

  const mutate = useMutation({
    mutationFn: (fields: Record<string, string>) => watchtowerMutate(fields),
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: ["watchtower"] });
    },
    onError: (e) => toast.error((e as Error).message),
  });

  if (!query.data)
    return (
      <>
        <PageHeader title={t("watchtower.title")} description={t("watchtower.intro")} />
        <ReadFailure query={query} />
        {!query.error && <Loading />}
      </>
    );
  const data = query.data;

  return (
    <div className="flex flex-col gap-6">
      <PageHeader title={t("watchtower.title")} description={t("watchtower.intro")} />
      <NotRefreshed query={query} />
      {!data.enabled && <DisabledNotice />}
      <StatsRow stats={data.stats} total={data.total} />
      <SourcesPanel
        sources={data.sources}
        disabled={mutate.isPending}
        onMutate={(f, ok) => {
          mutate.mutate(f, { onSuccess: () => ok && toast.success(t("common.saved")) });
        }}
      />
      <ItemsPanel
        data={data}
        params={p}
        disabled={mutate.isPending}
        onMutate={(f, ok, done) => {
          mutate.mutate(f, {
            onSuccess: () => {
              if (ok) toast.success(t("common.saved"));
              done?.();
            },
          });
        }}
      />
    </div>
  );
}

/** Says why nothing happens and, for an admin, leads to a working state: profile and indexer first. */
function DisabledNotice() {
  const role = useAuth().data?.role;
  const { t } = useTranslation();
  return (
    <Alert>
      <TriangleAlert className="text-warning-text" />
      <AlertDescription>
        <p>{t("watchtower.off.body")}</p>
        <div className="mt-2 flex flex-wrap items-center gap-2">
          {role === "admin" && <EnableWatchtower />}
          {/* The settings routes send a user back, so only the other roles get the link. */}
          {(role === "admin" || role === "read_only") && (
            <Button size="sm" variant="outline" asChild>
              <Link to="/settings/watchtower">{t("watchtower.off.settings")}</Link>
            </Button>
          )}
        </div>
      </AlertDescription>
    </Alert>
  );
}

function EnableWatchtower() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const settings = useSettings();
  const patch = usePatchSettings();
  if (!settings.data) return null;
  const { profiles, indexers } = settings.data.settings;
  const missing = profiles.profiles.length === 0 ? "profile" : indexers.indexers.some((i) => i.enabled) ? null : "indexer";
  return (
    <>
      {missing === "profile" && <p className="w-full">{t("watchtower.off.no_profile")}</p>}
      {missing === "indexer" && <p className="w-full">{t("watchtower.off.no_indexer")}</p>}
      {missing ? (
        <Button size="sm" asChild>
          <Link to={missing === "profile" ? "/settings/profiles" : "/settings/indexers"}>
            {missing === "profile" ? t("watchtower.off.add_profile") : t("watchtower.off.add_indexer")}
          </Link>
        </Button>
      ) : (
        <Button
          size="sm"
          disabled={patch.isPending}
          onClick={() =>
            patch.mutate(
              { changes: { watchtower: { enabled: true } }, revision: settings.data.revision },
              {
                onSuccess: () => {
                  toast.success(t("common.saved"));
                  void client.invalidateQueries({ queryKey: ["watchtower"] });
                },
                onError: (e) => toast.error((e as Error).message),
              },
            )
          }
        >
          {t("watchtower.off.enable")}
        </Button>
      )}
    </>
  );
}

function StatsRow({ stats, total }: { stats: WatchtowerData["stats"]; total: number }) {
  const { t } = useTranslation();
  const cards: { label: MessageKey; n: number; tone: Tone }[] = [
    { label: "watchtower.state.ready", n: stats.ready, tone: "success" },
    { label: "watchtower.state.not_ready", n: stats.scouting, tone: "primary" },
    { label: "watchtower.state.unavailable", n: stats.unavailable, tone: "destructive" },
    { label: "watchtower.state.episodes", n: stats.parked, tone: "warning" },
    { label: "watchtower.state.expander", n: stats.expanders, tone: "muted" },
    { label: "watchtower.stats.total", n: stats.total || total, tone: "muted" },
  ];
  return (
    <div className="grid grid-cols-2 gap-2 sm:grid-cols-3 lg:grid-cols-6">
      {cards.map((card) => (
        <Panel key={card.label} className="p-3">
          <Status tone={card.tone} compact>
            <span className="text-muted-foreground">{t(card.label)}</span>
          </Status>
          <div className="mt-1 text-xl font-semibold tabular-nums">{num(card.n)}</div>
        </Panel>
      ))}
    </div>
  );
}

function SourcesPanel({
  sources,
  disabled,
  onMutate,
}: {
  sources: WtSource[];
  disabled: boolean;
  onMutate: (fields: Record<string, string>, ok: boolean) => void;
}) {
  const [discoverOpen, setDiscoverOpen] = useState(false);
  const [kind, setKind] = useState("stremio-catalog");
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [cap, setCap] = useState("0");
  const [scope, setScope] = useState(DEFAULT_SCOPE);
  const { t } = useTranslation();

  const add = () => {
    onMutate({ action: "add-source", kind, name, url, cap, seriesScope: scopeOf(scope) }, true);
    setName("");
    setUrl("");
    setCap("0");
  };

  return (
    <section className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        <h2 className="text-lg font-semibold">{t("watchtower.sources.title")}</h2>
        <span className="text-muted-foreground text-sm">{sources.length}</span>
        <div className="ml-auto flex flex-wrap gap-2">
          <Button variant="outline" size="sm" onClick={() => setDiscoverOpen(true)}>
            <Search /> {t("watchtower.sources.discover")}
          </Button>
        </div>
      </div>
      <Panel>
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead className="w-10">{t("watchtower.sources.column.on")}</TableHead>
              <TableHead>{t("watchtower.sources.column.kind")}</TableHead>
              <TableHead>{t("watchtower.sources.column.name")}</TableHead>
              <TableHead className="hidden md:table-cell">{t("watchtower.sources.column.url")}</TableHead>
              <TableHead className="hidden sm:table-cell">
                <span className="inline-flex items-center gap-1">
                  {t("watchtower.sources.column.limit")}
                  <InfoTip label={t("watchtower.sources.about_limit")}>{t("watchtower.sources.limit_help")}</InfoTip>
                </span>
              </TableHead>
              <TableHead className="hidden lg:table-cell">{t("watchtower.sources.column.scope")}</TableHead>
              <TableHead className="hidden lg:table-cell">{t("watchtower.sources.column.last_sync")}</TableHead>
              <TableHead className="w-24"></TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {sources.map((s) => (
              <SourceRow key={s.id} source={s} disabled={disabled} onMutate={onMutate} />
            ))}
            {sources.length === 0 && (
              <TableRow>
                <TableCell colSpan={8} className="text-muted-foreground py-6 text-center whitespace-normal">
                  {t("watchtower.sources.empty")}
                </TableCell>
              </TableRow>
            )}
          </TableBody>
        </Table>
      </Panel>
      <form
        className="flex flex-wrap items-end gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          add();
        }}
      >
        <div className="flex flex-col gap-1">
          <Label htmlFor="src-kind">{t("watchtower.sources.field.kind")}</Label>
          <Select value={kind} onValueChange={setKind}>
            <SelectTrigger id="src-kind" className="w-40">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="stremio-catalog">{t("watchtower.kind.stremio_catalog")}</SelectItem>
              <SelectItem value="url-list">{t("watchtower.kind.url_list")}</SelectItem>
              <SelectItem value="manual">{t("watchtower.kind.manual")}</SelectItem>
            </SelectContent>
          </Select>
        </div>
        <div className="flex min-w-32 flex-1 flex-col gap-1">
          <Label htmlFor="src-name">{t("watchtower.sources.field.name")}</Label>
          <Input
            id="src-name"
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder={t("common.optional")}
          />
        </div>
        <div className="flex min-w-40 flex-1 flex-col gap-1">
          <Label htmlFor="src-url">{t("watchtower.sources.field.url")}</Label>
          <Input
            id="src-url"
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder={kind === "manual" ? t("watchtower.sources.placeholder.url_manual") : "https://…"}
            disabled={kind === "manual"}
          />
        </div>
        <div className="flex flex-col gap-1">
          <Label htmlFor="src-cap">{t("watchtower.sources.field.limit")}</Label>
          <Input id="src-cap" className="w-20" value={cap} onChange={(e) => setCap(e.target.value)} inputMode="numeric" />
        </div>
        <div className="flex flex-col gap-1">
          <Label htmlFor="src-scope">{t("watchtower.sources.field.scope")}</Label>
          <Select value={scope} onValueChange={setScope}>
            <SelectTrigger id="src-scope" className="w-44">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {SCOPE_OPTIONS.map((o) => (
                <SelectItem key={o.value} value={o.value}>
                  {t(o.label)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
        <Button type="submit" disabled={disabled || (kind !== "manual" && !url.trim())}>
          <Plus /> {t("watchtower.sources.add")}
        </Button>
      </form>
      <DiscoverDialog open={discoverOpen} onOpenChange={setDiscoverOpen} disabled={disabled} onMutate={onMutate} />
    </section>
  );
}

function SourceRow({
  source,
  disabled,
  onMutate,
}: {
  source: WtSource;
  disabled: boolean;
  onMutate: (fields: Record<string, string>, ok: boolean) => void;
}) {
  const { t } = useTranslation();
  return (
    <TableRow>
      <TableCell>
        <Switch
          checked={source.enabled}
          disabled={disabled}
          aria-label={t("watchtower.sources.enable", { name: source.name })}
          onCheckedChange={(on) => onMutate({ action: "toggle-source", id: source.id, enabled: String(on) }, false)}
        />
      </TableCell>
      <TableCell>
        <Badge variant="outline">
          <ValueLabel labels={kindLabels} value={source.kind} />
        </Badge>
      </TableCell>
      <TableCell className="max-w-48 truncate font-medium" title={source.name}>
        {source.name}
      </TableCell>
      <TableCell className="hidden max-w-64 truncate md:table-cell" title={source.url ?? ""}>
        {source.url ?? "—"}
      </TableCell>
      <TableCell className="hidden tabular-nums sm:table-cell">{source.cap > 0 ? num(source.cap) : "—"}</TableCell>
      <TableCell className="hidden lg:table-cell">
        <Select
          value={scopeChoice(source.seriesScope)}
          onValueChange={(v) => onMutate({ action: "set-source-scope", id: source.id, seriesScope: scopeOf(v) }, false)}
        >
          <SelectTrigger
            className="h-8 w-44"
            aria-label={t("watchtower.sources.scope_of", { name: source.name })}
            disabled={disabled}
          >
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {SCOPE_OPTIONS.map((o) => (
              <SelectItem key={o.value} value={o.value}>
                {t(o.label)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </TableCell>
      <TableCell className="hidden text-xs whitespace-nowrap lg:table-cell" title={source.lastSyncError ?? undefined}>
        {source.lastSyncedAtUnix ? ago(source.lastSyncedAtUnix * 1000) : t("watchtower.sources.never")}
        {source.lastSyncError && (
          <span className="text-destructive block max-w-48 truncate" lang="en">
            {source.lastSyncError}
          </span>
        )}
      </TableCell>
      <TableCell>
        <div className="flex gap-1">
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={t("watchtower.sources.sync", { name: source.name })}
            title={t("watchtower.sources.sync", { name: source.name })}
            disabled={disabled}
            onClick={() => onMutate({ action: "sync-source", id: source.id }, false)}
          >
            <RefreshCw />
          </Button>
          <ConfirmButton
            size="icon-sm"
            icon={<Trash2 />}
            label={t("watchtower.sources.remove", { name: source.name })}
            disabled={disabled}
            title={t("watchtower.sources.delete.title", { name: source.name })}
            message={t("watchtower.sources.delete.message")}
            confirm={t("watchtower.sources.delete.confirm")}
            onConfirm={() => onMutate({ action: "remove-source", id: source.id }, false)}
          />
        </div>
      </TableCell>
    </TableRow>
  );
}

function DiscoverDialog({
  open,
  onOpenChange,
  disabled,
  onMutate,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  disabled: boolean;
  onMutate: (fields: Record<string, string>, ok: boolean) => void;
}) {
  const [url, setUrl] = useState("");
  const [bulkScope, setBulkScope] = useState(DEFAULT_SCOPE);
  const [result, setResult] = useState<{ addonName: string | null; catalogs: DiscoveredCatalog[] } | null>(null);
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [caps, setCaps] = useState<Record<string, string>>({});
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const { t } = useTranslation();

  const discover = async () => {
    setBusy(true);
    setError(null);
    try {
      const r = await discoverCatalogs(url.trim());
      setResult({ addonName: r.addonName, catalogs: r.catalogs });
      setPicked(new Set(r.catalogs.map((c) => c.url)));
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const add = () => {
    if (!result) return;
    const sources = result.catalogs
      .filter((c) => picked.has(c.url))
      .map((c) => ({ url: c.url, name: c.name, cap: Number(caps[c.url] || 0) || 0 }));
    if (sources.length === 0) return;
    onMutate({ action: "add-sources", sources: JSON.stringify(sources), seriesScope: scopeOf(bulkScope) }, true);
    onOpenChange(false);
    setResult(null);
    setUrl("");
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-h-[85dvh] overflow-y-auto sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>{t("watchtower.discover.title")}</DialogTitle>
          <DialogDescription>{t("watchtower.discover.description")}</DialogDescription>
        </DialogHeader>
        <div className="flex gap-2">
          <Input
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder={t("watchtower.discover.manifest_placeholder")}
            aria-label={t("watchtower.discover.manifest_label")}
            className="min-w-0 flex-1"
          />
          <Button onClick={() => void discover()} disabled={busy || !url.trim()}>
            {busy ? "…" : t("watchtower.discover.submit")}
          </Button>
        </div>
        {error && (
          <p className="text-destructive text-sm" lang="en">
            {error}
          </p>
        )}
        {result && (
          <>
            <p className="text-muted-foreground text-sm" lang={result.addonName === null ? undefined : "en"}>
              {result.addonName === null
                ? t("watchtower.discover.catalogs", { count: result.catalogs.length })
                : t("watchtower.discover.catalogs_named", {
                    addon: result.addonName,
                    count: result.catalogs.length,
                  })}
            </p>
            <div className="flex max-h-64 flex-col gap-1 overflow-y-auto rounded-md border p-2">
              {result.catalogs.map((c) => (
                <label key={c.url} className="flex items-center gap-2 rounded px-1 py-1 text-sm hover:bg-accent/50">
                  <Checkbox
                    checked={picked.has(c.url)}
                    onCheckedChange={(on) =>
                      setPicked((s) => {
                        const n = new Set(s);
                        if (on) n.add(c.url);
                        else n.delete(c.url);
                        return n;
                      })
                    }
                  />
                  <span className="min-w-0 flex-1 truncate" title={c.url}>
                    {c.name} <span className="text-muted-foreground">({c.type}/{c.id})</span>
                  </span>
                  {c.extraRequired !== null && c.extraRequired !== undefined && (
                    <span className="text-warning-text text-xs" lang="en">
                      {t("watchtower.discover.required", { field: c.extraRequired })}
                    </span>
                  )}
                  <Input
                    className="h-7 w-20"
                    inputMode="numeric"
                    aria-label={t("watchtower.discover.limit", { name: c.name })}
                    value={caps[c.url] ?? ""}
                    onChange={(e) => setCaps((m) => ({ ...m, [c.url]: e.target.value }))}
                    placeholder={t("watchtower.discover.limit_placeholder")}
                  />
                </label>
              ))}
            </div>
            <div className="flex items-center gap-2">
              <Label htmlFor="bulk-scope">{t("watchtower.discover.scope_all")}</Label>
              <Select value={bulkScope} onValueChange={setBulkScope}>
                <SelectTrigger id="bulk-scope" className="w-44">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {SCOPE_OPTIONS.map((o) => (
                    <SelectItem key={o.value} value={o.value}>
                      {t(o.label)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
          </>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            {t("common.close")}
          </Button>
          <Button onClick={add} disabled={disabled || !result || picked.size === 0}>
            {t("watchtower.discover.add", { count: picked.size })}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function ItemsPanel({
  data,
  params,
  disabled,
  onMutate,
}: {
  data: WatchtowerData;
  params: ReturnType<typeof useParams>;
  disabled: boolean;
  onMutate: (fields: Record<string, string>, ok: boolean, done?: () => void) => void;
}) {
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [qInput, setQInput] = useState(params.q);
  const [addType, setAddType] = useState("series");
  const [addId, setAddId] = useState("");
  const [addTitle, setAddTitle] = useState("");
  const { t } = useTranslation();

  const filtering = params.state !== "" || params.q !== "";
  const browsingShows = !params.expander && !filtering;
  const backTo =
    params.state === "expander" || browsingShows
      ? t("watchtower.items.back_shows")
      : t("watchtower.items.back_items");

  const toggleAll = (on: boolean) =>
    setSelected(on ? new Set(data.items.map((i) => i.key)) : new Set());

  const bulk = (action: "recheck-items" | "remove-items") => {
    // The selection stays until the server has done it, so a failure can be tried again.
    onMutate({ action, keys: [...selected].join("\n") }, true, () => setSelected(new Set()));
  };

  return (
    <section className="flex flex-col gap-3">
      <div className="flex flex-wrap items-center gap-2">
        {params.expander ? (
          <>
            <Button variant="outline" size="sm" onClick={() => params.set({ expander: undefined })}>
              <ArrowLeft /> {backTo}
            </Button>
            <h2 className="max-w-64 truncate text-lg font-semibold" title={params.expander}>
              {params.expander}
            </h2>
          </>
        ) : (
          <h2 className="text-lg font-semibold">
            {browsingShows ? t("watchtower.items.title_shows") : t("watchtower.items.title_items")}
          </h2>
        )}
        <span className="text-muted-foreground text-sm tabular-nums">
          {t("watchtower.items.total", { count: data.total })}
        </span>
        {selected.size > 0 && !params.expander && (
          <div className="ml-auto flex gap-2">
            <Button size="sm" variant="outline" disabled={disabled} onClick={() => bulk("recheck-items")}>
              <RefreshCw /> {t("watchtower.items.recheck", { count: selected.size })}
            </Button>
            <ConfirmButton
              variant="destructive"
              disabled={disabled}
              label={<><Trash2 /> {t("watchtower.items.remove", { count: selected.size })}</>}
              title={t("watchtower.items.delete.title_many", { count: selected.size })}
              message={t("watchtower.items.delete.message")}
              confirm={t("watchtower.items.delete.confirm")}
              onConfirm={() => bulk("remove-items")}
            />
          </div>
        )}
      </div>

      {!params.expander && (
        <div className="flex flex-wrap items-end gap-2">
          <div className="flex flex-col gap-1">
            <Label htmlFor="wt-state">{t("watchtower.items.filter.state")}</Label>
            <Select value={params.state || ALL_STATES} onValueChange={(v) => params.set({ state: v === ALL_STATES ? undefined : v, offset: undefined })}>
              <SelectTrigger id="wt-state" className="w-44">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {STATE_FILTERS.map((o) => (
                  <SelectItem key={o.value} value={o.value}>
                    {t(o.label)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="wt-sort">{t("watchtower.items.filter.sort")}</Label>
            <Select value={params.sort || BY_UPDATE} onValueChange={(v) => params.set({ sort: v === BY_UPDATE ? undefined : v })}>
              <SelectTrigger id="wt-sort" className="w-40">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {SORTS.map((o) => (
                  <SelectItem key={o.value} value={o.value}>
                    {t(o.label)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          <form
            className="flex min-w-40 flex-1 items-end gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              params.set({ q: qInput.trim() || undefined, offset: undefined });
            }}
          >
            <div className="flex min-w-0 flex-1 flex-col gap-1">
              <Label htmlFor="wt-q">{t("watchtower.items.filter.search")}</Label>
              <Input
                id="wt-q"
                value={qInput}
                onChange={(e) => setQInput(e.target.value)}
                placeholder={t("watchtower.items.filter.search_placeholder")}
                className="min-w-0"
              />
            </div>
            <Button type="submit" variant="outline" size="sm">
              <Search /> {t("watchtower.items.filter.search")}
            </Button>
          </form>
        </div>
      )}

      {browsingShows && data.shows.length > 0 && <ShowsList shows={data.shows} onOpen={(key) => params.set({ expander: key })} />}

      <Panel>
        <Table>
          <TableHeader>
            <TableRow>
              {!params.expander && (
                <TableHead className="w-10">
                  <Checkbox
                    aria-label={t("common.selection.select_all", { count: data.items.length })}
                    checked={data.items.length > 0 && selected.size === data.items.length}
                    onCheckedChange={(on) => toggleAll(!!on)}
                  />
                </TableHead>
              )}
              <TableHead>{t("watchtower.items.column.title")}</TableHead>
              <TableHead className="hidden sm:table-cell">{t("watchtower.items.column.type")}</TableHead>
              <TableHead>
                <span className="inline-flex items-center gap-1">
                  {t("watchtower.items.column.state")}
                  <InfoTip label={t("watchtower.items.about_state")}>{t("watchtower.items.state_help")}</InfoTip>
                </span>
              </TableHead>
              <TableHead className="hidden md:table-cell">
                <span className="inline-flex items-center gap-1">
                  {t("watchtower.items.column.releases")}
                  <InfoTip label={t("watchtower.items.about_releases")}>{t("watchtower.items.releases_help")}</InfoTip>
                </span>
              </TableHead>
              <TableHead className="hidden lg:table-cell">{t("watchtower.items.column.next_check")}</TableHead>
              <TableHead className="w-24"></TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {data.items.map((item) => (
              <ItemRow
                key={item.key}
                item={item}
                selectable={!params.expander}
                selected={selected.has(item.key)}
                onSelect={(on) =>
                  setSelected((s) => {
                    const n = new Set(s);
                    if (on) n.add(item.key);
                    else n.delete(item.key);
                    return n;
                  })
                }
                disabled={disabled}
                onMutate={onMutate}
              />
            ))}
            {data.items.length === 0 && (
              <TableRow>
                <TableCell colSpan={7} className="text-muted-foreground py-6 text-center whitespace-normal">
                  {params.expander ? t("watchtower.items.empty_show") : t("watchtower.items.empty")}
                </TableCell>
              </TableRow>
            )}
          </TableBody>
        </Table>
      </Panel>
      <Pager offset={params.offset} more={data.hasMore} onChange={(o) => params.set({ offset: o ? String(o) : undefined })} />

      {!params.expander && (
        <form
          className="flex flex-wrap items-end gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            if (!addId.trim()) return;
            onMutate({ action: "add-item", type: addType, id: addId.trim(), title: addTitle.trim() }, true);
            setAddId("");
            setAddTitle("");
          }}
        >
          <div className="flex flex-col gap-1">
            <Label htmlFor="add-type">{t("watchtower.items.field.type")}</Label>
            <Select value={addType} onValueChange={setAddType}>
              <SelectTrigger id="add-type" className="w-28">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="series">{t("watchtower.type.series")}</SelectItem>
                <SelectItem value="movie">{t("watchtower.type.movie")}</SelectItem>
              </SelectContent>
            </Select>
          </div>
          <div className="flex min-w-40 flex-1 flex-col gap-1">
            <Label htmlFor="add-id">{t("watchtower.items.field.id")}</Label>
            <Input id="add-id" value={addId} onChange={(e) => setAddId(e.target.value)} placeholder={t("watchtower.items.placeholder.id")} className="min-w-0" />
          </div>
          <div className="flex min-w-32 flex-1 flex-col gap-1">
            <Label htmlFor="add-title">{t("watchtower.items.field.title")}</Label>
            <Input
              id="add-title"
              value={addTitle}
              onChange={(e) => setAddTitle(e.target.value)}
              placeholder={t("common.optional")}
              className="min-w-0"
            />
          </div>
          <Button type="submit" disabled={disabled || !addId.trim()}>
            <ListPlus /> {t("watchtower.items.add")}
          </Button>
        </form>
      )}
    </section>
  );
}

function ShowsList({ shows, onOpen }: { shows: WtItem[]; onOpen: (key: string) => void }) {
  const { t } = useTranslation();
  return (
    <Panel>
      <Table>
        <TableHeader>
          <TableRow>
            <TableHead>{t("watchtower.shows.column.show")}</TableHead>
            <TableHead className="hidden sm:table-cell">{t("watchtower.items.column.type")}</TableHead>
            <TableHead className="tabular-nums">{t("watchtower.shows.column.episodes")}</TableHead>
            <TableHead className="hidden md:table-cell tabular-nums">{t("watchtower.state.ready")}</TableHead>
            <TableHead className="hidden md:table-cell tabular-nums">{t("watchtower.state.unavailable")}</TableHead>
            <TableHead className="w-16"></TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {shows.map((s) => (
            <TableRow key={s.key}>
              <TableCell className="max-w-64 truncate font-medium" title={s.title}>
                {s.title}
              </TableCell>
              <TableCell className="hidden sm:table-cell">
                <ValueLabel labels={typeLabels} value={s.type} />
              </TableCell>
              <TableCell className="tabular-nums">{num(s.childTotal ?? 0)}</TableCell>
              <TableCell className="hidden md:table-cell tabular-nums">{num(s.childReady ?? 0)}</TableCell>
              <TableCell className="hidden md:table-cell tabular-nums">{num(s.childUnavailable ?? 0)}</TableCell>
              <TableCell>
                <Button size="sm" variant="outline" onClick={() => onOpen(s.key)}>
                  {t("watchtower.shows.open")}
                </Button>
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </Panel>
  );
}

function ItemRow({
  item,
  selectable,
  selected,
  onSelect,
  disabled,
  onMutate,
}: {
  item: WtItem;
  selectable: boolean;
  selected: boolean;
  onSelect: (on: boolean) => void;
  disabled: boolean;
  onMutate: (fields: Record<string, string>, ok: boolean) => void;
}) {
  const { t } = useTranslation();
  return (
    <TableRow>
      {selectable && (
        <TableCell>
          <Checkbox
            aria-label={t("watchtower.items.select", { title: item.title })}
            checked={selected}
            onCheckedChange={(on) => onSelect(!!on)}
          />
        </TableCell>
      )}
      <TableCell className="max-w-64">
        <div className="truncate font-medium" title={item.title}>
          {item.title}
        </div>
        <div className="text-muted-foreground truncate text-xs" title={item.contentId}>
          {item.contentId}
        </div>
        {item.failReason && (
          <div className="text-destructive truncate text-xs" lang="en">
            {item.failReason}
          </div>
        )}
      </TableCell>
      <TableCell className="hidden sm:table-cell">
        <ValueLabel labels={typeLabels} value={item.type} />
      </TableCell>
      <TableCell>
        <Status tone={stateTone[item.state] ?? "muted"} compact>
          <ValueLabel labels={stateLabels} value={item.state} />
        </Status>
      </TableCell>
      <TableCell className="hidden md:table-cell">
        {item.shortlistCount > 0 ? (
          <span title={item.winnerTitle ?? undefined}>
            {num(item.shortlistCount)} · {bytes(item.winnerSize)}
          </span>
        ) : (
          "—"
        )}
      </TableCell>
      <TableCell className="hidden text-xs whitespace-nowrap lg:table-cell">
        {item.nextCheckAtUnix ? ago(item.nextCheckAtUnix * 1000) : "—"}
      </TableCell>
      <TableCell>
        <div className="flex gap-1">
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={t("watchtower.items.recheck_item", { title: item.title })}
            title={t("watchtower.items.recheck_item", { title: item.title })}
            disabled={disabled}
            onClick={() => onMutate({ action: "recheck-item", key: item.key }, false)}
          >
            <RefreshCw />
          </Button>
          <ConfirmButton
            size="icon-sm"
            icon={<Trash2 />}
            label={t("watchtower.items.remove_item", { title: item.title })}
            disabled={disabled}
            title={t("watchtower.items.delete.title", { title: item.title })}
            message={t("watchtower.items.delete.message")}
            confirm={t("watchtower.items.delete.confirm")}
            onConfirm={() => onMutate({ action: "remove-item", key: item.key }, false)}
          />
        </div>
      </TableCell>
    </TableRow>
  );
}

export { Telescope as WatchtowerIcon };
