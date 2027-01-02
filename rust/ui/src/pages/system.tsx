import { keepPreviousData, useMutation, useQuery, useQueryClient, type UseQueryResult } from "@tanstack/react-query";
import { withBase } from "../base";
import { Archive, ChevronDown, ChevronRight, CircleArrowUp, Cpu, Database, Download, ExternalLink, HardDrive, Info, Loader2, MemoryStick, Search, Tag, TriangleAlert, type LucideIcon, ArrowUp, Pause, Play } from "lucide-react";
import { type CSSProperties, Fragment, useDeferredValue, useEffect, useId, useState, type ReactNode, useMemo, useRef, type RefObject } from "react";
import { Trans, useTranslation } from "react-i18next";
import { Link, useSearchParams } from "react-router";
import { api, body, HttpError, type Schemas } from "../api/client";
import { ago, bytes, clock, date, fixed, nanos, num, stamp } from "../format";
import type { MessageKey } from "../i18n";
import { deliveryLabel } from "../lib/delivery";
import { type Playback, playbacks } from "../lib/playbacks";
import { useHashTarget } from "../lib/hash-target";
import { playbackRows, playbackSummary } from "../lib/sessions";
import { ProbeBadge, ProbeToggle } from "../components/probe";
import { useLive } from "../live-sample";
import { jobTitles } from "../maintenance";
import { cn } from "@/lib/utils";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { Meter } from "../progress";
import { Empty, Failure, Field, InfoTip, Loading, NotRefreshed, PageHeader, Pager, pageWithin, Panel, ReadFailure, ReleaseName, Status, Toggle, IconButton, Swatch } from "../ui";
import { Client, displayName, ImportReportDialog } from "./overview";
import { Tracing } from "./traces";

type Level = Schemas["Level"];

const levels: { level: Level; label: MessageKey }[] = [
  { level: "error", label: "system.logs.level.error" },
  { level: "warn", label: "system.logs.level.warn" },
  { level: "info", label: "system.logs.level.info" },
  { level: "debug", label: "system.logs.level.debug" },
];

const tone: Record<Level, string> = {
  error: "text-destructive",
  warn: "text-warning-text",
  info: "",
  debug: "text-muted-foreground",
  trace: "text-muted-foreground",
};

const LOG_ROWS = 50;

export function System() {
  const { t } = useTranslation();
  const status = useQuery({
    queryKey: ["status"],
    queryFn: () => body(api.GET("/api/v1/status")),
    refetchInterval: 10_000,
  });
  const live = useLive();

  return (
    <>
      <PageHeader title={t("system.title")} description={t("system.description")}>
        {status.data?.api_docs && (
          <Button variant="outline" size="sm" asChild>
            <a href={withBase("/api/v1/docs")} target="_blank" rel="noreferrer">
              <ExternalLink />
              {t("system.api_docs")}
            </a>
          </Button>
        )}
        <SupportPack />
      </PageHeader>
      <NotRefreshed query={status} className="mb-3" />
      {/* A lone last card spans the row instead of leaving a hole. */}
      <div className="mb-6 grid gap-4 lg:grid-cols-2 lg:[&>:last-child:nth-child(odd)]:col-span-2">
        {!status.data ? (
          status.error ? <Failure error={status.error} /> : <Loading />
        ) : (
          <>
            <Version status={status.data} />
            <Card icon={HardDrive}>
              <div className="flex flex-wrap items-center gap-x-3">
                <Status tone={!status.data.mount.enabled ? "muted" : status.data.mount.mounted ? "success" : "warning"}>
                  <span className="font-medium">
                    {!status.data.mount.enabled
                      ? t("system.mount.off")
                      : status.data.mount.mounted
                        ? t("system.mount.mounted")
                        : t("system.mount.not_mounted")}
                  </span>
                </Status>
                <span className="text-muted-foreground truncate font-mono text-xs" title={status.data.mount.dir}>
                  {status.data.mount.dir}
                </span>
              </div>
              {status.data.mount.reason && (
                <p lang="en" className="text-muted-foreground mt-0.5">
                  {status.data.mount.reason}
                </p>
              )}
            </Card>
          </>
        )}
        <Resources live={live.data} />
        {status.data?.disk_cache && <DiskCache cache={status.data.disk_cache} />}
        <Leftovers />
      </div>
      <Tracing />
      <ColdStarts />
      <Sessions />
      <Logs />
    </>
  );
}

function Version({ status }: { status: Schemas["Status"] }) {
  const { t } = useTranslation();
  const report = useQuery({ queryKey: ["upgrade", "report"], queryFn: () => body(api.GET("/api/v1/upgrade/report")) }).data?.report;
  const [open, setOpen] = useState(false);
  const [notes, setNotes] = useState(false);
  return (
    <Card icon={Tag}>
      <div className="flex flex-wrap items-baseline gap-x-3">
        <span className="font-medium">{t("system.version.name", { version: status.version })}</span>
        {status.commit && <span className="text-muted-foreground font-mono text-xs">{status.commit.slice(0, 7)}</span>}
      </div>
      <div className="mt-0.5 flex flex-wrap items-center gap-x-4 gap-y-1.5">
        {status.update && (
          <a
            href={status.update.url}
            target="_blank"
            rel="noreferrer"
            className="text-warning-text flex items-center gap-1.5 underline-offset-4 hover:underline"
          >
            <CircleArrowUp className="size-4" />
            {t("system.version.update_available", { version: status.update.version })}
          </a>
        )}
        <Button variant="link" size="sm" className="h-auto p-0" onClick={() => setNotes(true)}>
          {t("system.version.release_notes")}
        </Button>
        <ReleaseNotesDialog installed={status.version} open={notes} onOpenChange={setNotes} />
        {report && (
          <>
            <Button variant="link" size="sm" className="h-auto p-0" onClick={() => setOpen(true)}>
              {t("system.version.import_report")}
            </Button>
            <ImportReportDialog text={report} open={open} onOpenChange={setOpen} />
          </>
        )}
      </div>
    </Card>
  );
}

function SupportPack() {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const [note, setNote] = useState("");
  const [traces, setTraces] = useState(false);
  const kept = useQuery({ queryKey: ["traces"], queryFn: () => body(api.GET("/api/v1/traces")), enabled: open });
  const count = kept.data?.length ?? 0;
  const pack = useMutation({
    mutationFn: async () => {
      const { data, error, response } = await api.POST("/api/v1/support-pack", {
        body: { note: note.trim() || null, include_traces: traces && count > 0 },
        parseAs: "blob",
      });
      if (!response.ok || !data) {
        throw new HttpError(
          response.status,
          (error as { error?: string } | undefined)?.error ?? response.statusText,
          undefined,
          undefined,
          true,
        );
      }
      const name = /filename="([^"]+)"/.exec(response.headers.get("Content-Disposition") ?? "")?.[1];
      const a = document.createElement("a");
      a.href = URL.createObjectURL(data);
      a.download = name ?? "neodysk-support.zip";
      a.click();
      URL.revokeObjectURL(a.href);
    },
    onSuccess: () => setOpen(false),
  });
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) pack.reset();
      }}
    >
      <Button variant="outline" size="sm" onClick={() => setOpen(true)}>
        <Download />
        {t("system.support.download")}
      </Button>
      <DialogContent>
        <form
          className="grid gap-4"
          onSubmit={(e) => {
            e.preventDefault();
            pack.mutate();
          }}
        >
          <DialogHeader>
            <DialogTitle>{t("system.support.download")}</DialogTitle>
            <DialogDescription>{t("system.support.description")}</DialogDescription>
          </DialogHeader>
          <Field id="support-note" label={t("system.support.note")} hint={t("system.support.note_hint")}>
            <Textarea id="support-note" rows={4} maxLength={10000} value={note} onChange={(e) => setNote(e.target.value)} />
          </Field>
          <Toggle
            id="support-traces"
            label={t("system.support.traces")}
            hint={count > 0 ? t("system.support.traces_kept", { count }) : kept.data && t("system.support.no_traces")}
            checked={traces && count > 0}
            disabled={count === 0}
            onChange={setTraces}
          />
          <p className="text-muted-foreground flex gap-2 text-xs">
            <Info className="mt-px size-3.5 shrink-0" />
            {t("system.support.privacy")}
          </p>
          <ReadFailure query={kept} modal />
          {pack.isError && <Failure error={pack.error} />}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => setOpen(false)}>
              {t("common.cancel")}
            </Button>
            <Button disabled={pack.isPending}>
              {pack.isPending ? <Loader2 className="animate-spin" /> : <Download />}
              {t("system.support.download")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

function Card({ icon: Icon, children }: { icon: LucideIcon; children: ReactNode }) {
  return (
    <Panel className="flex items-center gap-4 p-4">
      <div className="bg-muted hidden size-9 shrink-0 place-items-center rounded-md sm:grid">
        <Icon className="text-muted-foreground size-4" />
      </div>
      <div className="min-w-0 flex-1">{children}</div>
    </Panel>
  );
}

const notCounted: Record<Schemas["LeftoverReason"], MessageKey> = {
  live_data: "system.leftovers.not_counted.live_data",
  symlink: "system.leftovers.not_counted.symlink",
  unreadable: "system.leftovers.not_counted.unreadable",
  changed: "system.leftovers.not_counted.changed",
};

/** 1.x data an upgraded install no longer reads; measured once per start unless refreshed. */
function Leftovers() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const view = useQuery({ queryKey: ["upgrade", "leftovers"], queryFn: () => body(api.GET("/api/v1/upgrade/leftovers")) });
  const measure = useMutation({
    mutationFn: () => body(api.POST("/api/v1/upgrade/leftovers/scan")),
    onSuccess: (next) => client.setQueryData(["upgrade", "leftovers"], next),
    // The server keeps a measurement whose request failed, so the next GET may have it.
    onError: () => client.invalidateQueries({ queryKey: ["upgrade", "leftovers"] }),
  });
  const v = view.data;
  const unmeasured = !!v?.imported && !v.scan && !v.scan_error;
  const { mutate, isIdle } = measure;
  useEffect(() => {
    if (unmeasured && isIdle) mutate();
  }, [unmeasured, isIdle, mutate]);
  if (!v?.imported || v.scan?.gone) return null;
  const scan = v.scan;
  const measured = scan?.items.filter((i) => i.status === "present") ?? [];
  const skipped = scan?.items.filter((i) => i.status === "not_assessed") ?? [];
  const partial = measured.some((i) => !i.complete);
  const paths = (items: Schemas["Leftover"][]) => (
    <ul className="mt-1.5 space-y-0.5 text-xs">
      {items.map((i) => (
        <li key={i.path} className="flex flex-wrap items-baseline justify-between gap-x-3">
          <span className="min-w-0 truncate font-mono" title={i.path}>
            {i.path}
          </span>
          <span className="text-muted-foreground tabular-nums">
            {i.reason
              ? t(notCounted[i.reason])
              : i.complete
                ? bytes(i.bytes ?? 0)
                : t("system.leftovers.or_more", { size: bytes(i.bytes ?? 0) })}
          </span>
        </li>
      ))}
    </ul>
  );
  return (
    <Card icon={Archive}>
      <div className="flex flex-wrap items-baseline justify-between gap-x-3">
        <span className="font-medium">{t("system.leftovers.title")}</span>
        <span className="text-muted-foreground tabular-nums">
          {measure.isPending ? (
            <span className="flex items-center gap-1.5">
              <Loader2 className="text-primary size-3.5 animate-spin" />
              {t("system.leftovers.measuring")}
            </span>
          ) : scan ? (
            t("system.leftovers.estimate", { size: bytes(scan.bytes) })
          ) : (
            "–"
          )}
        </span>
      </div>
      {v.in_use ? (
        <p className="text-warning-text mt-0.5">
          <Trans i18nKey="system.leftovers.in_use" values={{ reason: v.in_use }} components={{ reason: <span lang="en" /> }} />
        </p>
      ) : (
        measured.length > 0 && (
          <p className="text-muted-foreground mt-0.5">{t("system.leftovers.unused")}</p>
        )
      )}
      {measured.length > 0 && paths(measured)}
      {skipped.length > 0 && (
        <>
          <p className="text-muted-foreground mt-1.5">{t("system.leftovers.skipped")}</p>
          {paths(skipped)}
        </>
      )}
      <div className="text-muted-foreground mt-1.5 space-y-1 text-xs">
        <p>{t("system.leftovers.paths")}</p>
        {partial && <p>{t("system.leftovers.partial")}</p>}
        {v.source === "postgres" && <p>{t("system.leftovers.postgres")}</p>}
        {v.scan_error && (
          <p className="text-warning-text">
            {v.scan_failed_at_ms ? (
              <Trans
                i18nKey="system.leftovers.failed_at"
                values={{ time: stamp(v.scan_failed_at_ms), error: v.scan_error }}
                components={{ error: <span lang="en" /> }}
              />
            ) : (
              <Trans i18nKey="system.leftovers.failed" values={{ error: v.scan_error }} components={{ error: <span lang="en" /> }} />
            )}
          </p>
        )}
        {measure.isError && <Failure error={measure.error} />}
        <p className="flex flex-wrap items-center gap-x-3">
          {scan && <span>{t("system.leftovers.measured", { time: ago(scan.at_ms) })}</span>}
          <Button variant="link" size="sm" className="h-auto p-0 text-xs" disabled={measure.isPending} onClick={() => measure.mutate()}>
            {t("system.leftovers.measure")}
          </Button>
        </p>
      </div>
    </Card>
  );
}

const cores = (n: number) => fixed(n, Number.isInteger(n) ? 0 : 1);
const share = (part: number, whole: number) => (whole > 0 ? Math.min((part / whole) * 100, 100) : 0);
const percent = (part: number, whole: number) => `${share(part, whole)}%`;

const resourceCards: { id: string; icon: LucideIcon; title: MessageKey }[] = [
  { id: "cpu", icon: Cpu, title: "system.resources.cpu" },
  { id: "memory", icon: MemoryStick, title: "system.resources.memory" },
];

function Resources({ live }: { live?: Schemas["LiveView"] }) {
  const { t } = useTranslation();
  const r = live?.resources;
  if (!r) {
    const reason = live?.resources_unavailable;
    return (
      <>
        {resourceCards.map((card) => (
          <Card key={card.id} icon={card.icon}>
            <div className="font-medium">{t(card.title)}</div>
            <p className="text-muted-foreground mt-0.5">
              {!live ? (
                "–"
              ) : reason ? (
                <Trans i18nKey="system.resources.unavailable_reason" values={{ reason }} components={{ reason: <span lang="en" /> }} />
              ) : (
                t("system.resources.unavailable")
              )}
            </p>
          </Card>
        ))}
      </>
    );
  }
  const used = bytes(r.memory_process_bytes);
  const limit = bytes(r.memory_limit_bytes);
  const app = r.memory_process_bytes - r.memory_segment_cache_bytes;
  const budget = r.memory_segment_cache_limit_bytes;
  const segments = bytes(r.memory_segment_cache_bytes);
  const memory = [
    {
      id: "app",
      tone: "bg-primary",
      size: app,
      text: t("system.resources.app", { size: bytes(app) }),
      about: t("system.resources.app_about"),
      hint: t("system.resources.app_hint"),
    },
    {
      id: "segments",
      tone: "bg-primary/45",
      size: r.memory_segment_cache_bytes,
      text: budget
        ? t("system.resources.segments_of", { size: segments, limit: bytes(budget) })
        : t("system.resources.segments_off", { size: segments }),
      about: t("system.resources.segments_about"),
      hint: t("system.resources.segments_hint"),
    },
    {
      id: "kernel",
      tone: "bg-primary/20",
      size: r.memory_kernel_cache_bytes,
      text: t("system.resources.kernel", { size: bytes(r.memory_kernel_cache_bytes) }),
      about: t("system.resources.kernel_about"),
      hint: t("system.resources.kernel_hint"),
    },
  ];
  return (
    <>
      <Card icon={Cpu}>
        <div className="flex flex-wrap items-baseline justify-between gap-x-3">
          <span className="font-medium">{t("system.resources.cpu")}</span>
          <span className="text-muted-foreground tabular-nums">
            {t("system.resources.cores", {
              used: r.cpu_cores == null ? "–" : fixed(r.cpu_cores, r.cpu_cores < 1 ? 2 : 1),
              limit: cores(r.cpu_limit_cores),
            })}
          </span>
        </div>
        <Meter className="mt-2" label={t("system.resources.cpu_use")} value={share(r.cpu_cores ?? 0, r.cpu_limit_cores)} />
      </Card>
      <Card icon={MemoryStick}>
        <div className="flex flex-wrap items-baseline justify-between gap-x-3">
          <span className="font-medium">{t("system.resources.memory")}</span>
          <span className="text-muted-foreground tabular-nums">
            {r.memory_limited
              ? t("system.resources.memory_of_limit", { used, limit })
              : t("system.resources.memory_of_host", { used, limit })}
          </span>
        </div>
        <div className="relative mt-2">
          <Meter
            label={t("system.resources.memory_use")}
            parts={memory.map((m) => ({ id: m.id, percent: share(m.size, r.memory_limit_bytes), className: m.tone }))}
          />
          {budget > 0 && (
            <div
              aria-hidden
              className="bg-foreground/60 absolute -top-0.5 h-2.5 w-px forced-colors:bg-[CanvasText]"
              style={{ left: percent(app + budget, r.memory_limit_bytes) }}
            />
          )}
        </div>
        <div className="text-muted-foreground mt-1.5 flex flex-wrap gap-x-4 gap-y-1 text-xs tabular-nums">
          {memory.map((m) => (
            <span key={m.id} className="flex items-center gap-1.5">
              <Swatch className={m.tone} />
              {m.text}
              <InfoTip label={m.about}>{m.hint}</InfoTip>
            </span>
          ))}
        </div>
      </Card>
    </>
  );
}

function DiskCache({ cache: c }: { cache: Schemas["DiskCacheStatus"] }) {
  const { t } = useTranslation();
  const dir = (
    <span className="text-muted-foreground truncate font-mono text-xs" title={c.dir}>
      {c.dir}
    </span>
  );
  if (c.reason) {
    return (
      <Card icon={Database}>
        <div className="flex flex-wrap items-center gap-x-3">
          <Status tone="warning">
            <span className="font-medium">{t("system.disk.not_running")}</span>
          </Status>
          {dir}
        </div>
        <p className="text-muted-foreground mt-0.5">
          <Trans
            i18nKey="system.disk.not_writable"
            values={{ reason: c.reason }}
            components={{
              reason: <span lang="en" />,
              settings: (
                <Link
                  to="/settings/performance"
                  className="text-primary relative underline-offset-4 after:absolute after:-inset-y-1 after:inset-x-0 hover:underline"
                />
              ),
            }}
          />
        </p>
      </Card>
    );
  }
  const h = c.max_age_hours;
  const evictions = h % 24 ? t("system.disk.evictions_hint_hours", { count: h }) : t("system.disk.evictions_hint_days", { count: h / 24 });
  return (
    <Card icon={Database}>
      <div className="flex flex-wrap items-baseline justify-between gap-x-3">
        <span className="flex min-w-0 items-baseline gap-3">
          <span className="shrink-0 font-medium">{t("system.disk.title")}</span>
          {dir}
        </span>
        <span className="text-muted-foreground shrink-0 tabular-nums">
          {t("system.disk.used", { used: bytes(c.used_bytes), capacity: bytes(c.capacity_bytes) })}
        </span>
      </div>
      <Meter className="mt-2" label={t("system.disk.use")} value={share(c.used_bytes, c.capacity_bytes)} />
      <div className="text-muted-foreground mt-1.5 space-y-1 text-xs tabular-nums">
        <p>
          {c.free_bytes != null
            ? t("system.disk.segments_free", { count: c.segments, free: bytes(c.free_bytes) })
            : t("system.disk.segments", { count: c.segments })}
        </p>
        <p className="flex items-center gap-1.5">
          {t("system.disk.since_start", { count: c.hits, written: bytes(c.written_bytes), evicted: bytes(c.evicted_bytes) })}
          <InfoTip label={t("system.disk.evictions_about")}>{evictions}</InfoTip>
        </p>
        {c.edge_limit_bytes > 0 && <p>{t("system.disk.edge", { count: c.edge_segments, used: bytes(c.edge_bytes), limit: bytes(c.edge_limit_bytes) })}</p>}
        {c.indexing && (
          <p className="flex items-center gap-1.5">
            <Loader2 className="text-primary size-3.5 animate-spin" />
            {t("system.disk.indexing")}
          </p>
        )}
        {c.capacity_bytes < c.limit_bytes && (
          <p className="text-warning-text">{t("system.disk.lowered", { size: bytes(c.limit_bytes) })}</p>
        )}
        {c.skipped_writes > 0 && (
          <p className="flex items-center gap-1.5">
            {t("system.disk.skipped", { count: c.skipped_writes })}
            <InfoTip label={t("system.disk.skipped_about")}>{t("system.disk.skipped_hint")}</InfoTip>
          </p>
        )}
        {c.failed_writes > 0 && (
          <p className="text-warning-text">
            {t("system.disk.failed", { count: c.failed_writes })}
          </p>
        )}
      </div>
    </Card>
  );
}

/** The release notes this build ships with; the server text stays English and is marked as such. */
function ReleaseNotesDialog({ installed, open, onOpenChange }: { installed: string; open: boolean; onOpenChange: (open: boolean) => void }) {
  const { t } = useTranslation();
  const notes = useQuery({
    queryKey: ["release-notes"],
    queryFn: () => body(api.GET("/api/v1/release-notes")),
    enabled: open,
    staleTime: Infinity,
  });
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t("system.release_notes.title")}</DialogTitle>
          <DialogDescription>{t("system.release_notes.description")}</DialogDescription>
        </DialogHeader>
        {!notes.data ? (
          notes.error ? <Failure error={notes.error} /> : <Loading />
        ) : (
          <div className="space-y-6">
            <NotRefreshed query={notes} modal />
            {notes.data.map((release) => (
              <section key={release.version}>
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                  <h3 className="font-mono font-medium">
                    {release.url ? (
                      <a href={release.url} target="_blank" rel="noreferrer" className="underline-offset-4 hover:underline">
                        {release.version}
                      </a>
                    ) : (
                      release.version
                    )}
                  </h3>
                  {release.version === installed && <Badge variant="outline">{t("system.release_notes.installed")}</Badge>}
                  {release.date && <span className="text-muted-foreground text-xs">{date(Date.parse(release.date), true)}</span>}
                </div>
                {release.sections.map((section) => (
                  <div key={section.title} className="mt-3">
                    <h4 className="text-muted-foreground flex items-center gap-1.5 text-xs font-medium tracking-wide uppercase">
                      {section.breaking && <TriangleAlert className="text-warning-text size-3.5" aria-hidden />}
                      <span lang="en">{section.title}</span>
                    </h4>
                    <ul className="marker:text-muted-foreground mt-1.5 list-disc space-y-1 pl-5">
                      {section.changes.map((change, i) => (
                        <li key={i} className="text-pretty">
                          {change.scope && <span className="text-muted-foreground font-mono text-xs">{change.scope}: </span>}
                          <span lang="en">{change.text}</span>
                          {change.links.map((link) => (
                            <Fragment key={link.url}>
                              {" "}
                              <a
                                href={link.url}
                                target="_blank"
                                rel="noreferrer"
                                className="text-muted-foreground hover:text-foreground font-mono text-xs underline-offset-4 hover:underline"
                              >
                                {link.label}
                              </a>
                            </Fragment>
                          ))}
                        </li>
                      ))}
                    </ul>
                  </div>
                ))}
              </section>
            ))}
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}

// The server sends these untyped; they mirror the admin API's session views.
type SessionDto = {
  id: number;
  item_id: string;
  path: string;
  delivery: "fuse" | "webdav" | "play";
  client: string;
  opened_at: number;
  closed_at: number | null;
  size: number;
  served: number;
  position: number;
  traced: boolean;
  player: string | null;
  first_byte_ms: number | null;
  stalls: number;
  stall_ms: number;
  seeks: number;
  /** A finished read of less than 10 MB or 1 % of the file (a probe); an open read never is. */
  short: boolean;
  handle: number | null;
  pending: { request: number; offset: number; size: number; age_ms: number; stage: string; stage_ms: number }[];
  summary: Summary | null;
  dropped?: number | null;
};

type Summary = {
  events: number;
  stalls: number;
  stall_ns: number;
  longest_stall_ns: number;
  served: number;
  attempts: number;
  failed: number;
  hedges: number;
  hedges_won: number;
  hedges_lost: number;
  hedge_ns: number;
  seeks: number;
};

async function getJson<T>(path: string): Promise<T> {
  const response = await fetch(withBase(path), { credentials: "same-origin" });
  if (!response.ok) throw new HttpError(response.status, response.statusText);
  return (await response.json()) as T;
}

type ColdStartDto = { title: string; phase: string; declared_bytes: number; elapsed_secs: number };

/** Releases being prepared before their first byte can play (#915); renders nothing while none are. */
function ColdStarts() {
  const { t } = useTranslation();
  const starts = useQuery({
    queryKey: ["cold-starts"],
    queryFn: () => getJson<ColdStartDto[]>("/api/v1/cold-starts"),
    refetchInterval: 5_000,
  });
  if (!starts.data || starts.data.length === 0)
    return starts.error ? (
      <section className="mb-6">
        <h2 className="mb-3 font-medium">{t("system.cold_starts.title")}</h2>
        <ReadFailure query={starts} />
      </section>
    ) : null;
  return (
    <section className="mb-6">
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <h2 className="mr-auto font-medium">{t("system.cold_starts.title")}</h2>
        <span className="text-muted-foreground text-xs">{t("system.cold_starts.hint")}</span>
      </div>
      <NotRefreshed query={starts} className="mb-3" />
      <Panel>
        <Table>
          <TableBody>
            {starts.data.map((c, i) => (
              <TableRow key={`${i}-${c.title}`}>
                <TableCell className="w-full max-w-0">
                  <span className="block truncate font-medium" title={c.title}>
                    {c.title}
                  </span>
                  <div className="text-muted-foreground text-xs">
                    {c.phase === "inspecting-archive" ? t("system.cold_starts.phase_inspecting-archive") : c.phase}
                    {" · "}
                    {t("system.cold_starts.declared", { size: bytes(c.declared_bytes) })}
                  </div>
                </TableCell>
                <TableCell className="text-right tabular-nums whitespace-nowrap">
                  {t("system.cold_starts.elapsed", { count: c.elapsed_secs })}
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </Panel>
    </section>
  );
}

/** Live and recent read sessions — FUSE, WebDAV and addon play URLs (#193). */
const SESSIONS_PAGE = 10;

type Session = SessionDto;

/**
 * Every fact of a session, whole: the full path and client string (a long user agent wraps here),
 * the absolute open time and what the server measured. The path, client and time come from the list; the rest loads with the details.
 */
function SessionFacts({ s, detail }: { s: Session; detail: UseQueryResult<SessionDto> }) {
  const { t } = useTranslation();
  const row = "flex justify-between gap-2";
  return !detail.data ? (
    detail.error ? <Failure error={detail.error} /> : <Loading />
  ) : (
    <>
      <NotRefreshed query={detail} className="mb-2" />
      <dl className="grid gap-x-6 gap-y-1 text-xs sm:grid-cols-2 lg:grid-cols-3">
        <div className="sm:col-span-full">
          <dt className="text-muted-foreground">{t("system.sessions.path")}</dt>
          <dd className="wrap-anywhere">{s.path}</dd>
        </div>
        <div className="sm:col-span-full">
          <dt className="text-muted-foreground">{t("system.sessions.client")}</dt>
          <dd className="wrap-anywhere">{s.client || t("system.sessions.unknown_client")}</dd>
        </div>
        <div className={row}>
          <dt className="text-muted-foreground">{t("system.sessions.opened")}</dt>
          <dd className="tabular-nums">{stamp(s.opened_at)}</dd>
        </div>
        <div className={row}>
          <dt className="text-muted-foreground">{t("system.sessions.position")}</dt>
          <dd className="tabular-nums">{bytes(detail.data.position)}</dd>
        </div>
        <div className={row}>
          <dt className="text-muted-foreground">{t("system.sessions.first_byte")}</dt>
          <dd className="tabular-nums">{detail.data.first_byte_ms == null ? "–" : `${num(detail.data.first_byte_ms)} ms`}</dd>
        </div>
        <div className={row}>
          <dt className="text-muted-foreground">{t("system.sessions.seeks")}</dt>
          <dd className="tabular-nums">{num(detail.data.seeks)}</dd>
        </div>
        <div className={row}>
          <dt className="text-muted-foreground">{t("system.sessions.stall_total")}</dt>
          <dd className="tabular-nums">{fixed(detail.data.stall_ms / 1000, 1)}s</dd>
        </div>
        <div className={row}>
          <dt className="text-muted-foreground">{t("system.sessions.player")}</dt>
          <dd className="break-all">{detail.data.player ?? "–"}</dd>
        </div>
        <div className={row}>
          <dt className="text-muted-foreground">{t("system.sessions.state")}</dt>
          <dd>{detail.data.closed_at == null ? t("system.sessions.open") : `${t("system.sessions.closed")} ${ago(detail.data.closed_at)}`}</dd>
        </div>
        {detail.data.summary && (
          <>
            <div className={row}>
              <dt className="text-muted-foreground">{t("system.sessions.attempts")}</dt>
              <dd className="tabular-nums">{num(detail.data.summary.attempts)}</dd>
            </div>
            <div className={row}>
              <dt className="text-muted-foreground">{t("system.sessions.failed")}</dt>
              <dd className="tabular-nums">{num(detail.data.summary.failed)}</dd>
            </div>
            <div className={row}>
              <dt className="text-muted-foreground">{t("system.sessions.hedges")}</dt>
              <dd className="tabular-nums">
                {num(detail.data.summary.hedges)}
                {detail.data.summary.hedges > 0 &&
                  ` (${num(detail.data.summary.hedges_won)} ${t("system.sessions.hedges_won")}, ${num(detail.data.summary.hedges_lost)} ${t("system.sessions.hedges_lost")})`}
              </dd>
            </div>
            {detail.data.summary.hedges_won > 0 && detail.data.summary.hedge_ns > 0 && (
              <div className={row}>
                <dt className="text-muted-foreground">{t("system.sessions.hedge_time")}</dt>
                <dd className="tabular-nums">{nanos(detail.data.summary.hedge_ns / detail.data.summary.hedges_won)}</dd>
              </div>
            )}
          </>
        )}
        {detail.data.pending.length > 0 && (
          <div className={row}>
            <dt className="text-muted-foreground">{t("system.sessions.pending")}</dt>
            <dd className="tabular-nums">{num(detail.data.pending.length)}</dd>
          </div>
        )}
      </dl>
      {detail.data.dropped != null && detail.data.dropped > 0 && (
        <p className="text-warning-text mt-2 text-xs">{t("system.sessions.dropped", { count: detail.data.dropped })}</p>
      )}
    </>
  );
}

const stallText = (count: number, ms: number) => `${num(count)} · ${fixed(ms / 1000, 1)}s`;

/** One read or probe on a phone: when it opened, what it served, its stalls, and its own details button. */
function SessionLine({
  s,
  probe,
  open,
  onToggle,
  detail,
}: {
  s: Session;
  probe: boolean;
  open: boolean;
  onToggle: () => void;
  detail: UseQueryResult<SessionDto>;
}) {
  const { t } = useTranslation();
  const region = useId();
  return (
    <li className={cn("flex min-w-0 flex-col gap-1 px-3 py-2", probe && "text-muted-foreground")}>
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1 text-xs">
        {probe && <ProbeBadge />}
        {s.closed_at == null && <span className="text-primary">{t("system.sessions.open")}</span>}
        <span>
          {t("overview.reads.opened_at", { time: clock(s.opened_at) })} · {ago(s.opened_at)}
        </span>
      </div>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs tabular-nums">
        <span>
          {bytes(s.served)}
          {s.size > 0 && <span className="text-muted-foreground"> / {bytes(s.size)}</span>}
        </span>
        {s.stalls > 0 && <span className="text-warning-text">{t("overview.reads.stall_count", { count: s.stalls })} · {fixed(s.stall_ms / 1000, 1)}s</span>}
      </div>
      <div className="-ml-2.5">
        <Button type="button" variant="ghost" size="sm" aria-expanded={open} aria-controls={region} onClick={onToggle}>
          <ChevronDown className={cn("transition-transform", open && "rotate-180")} aria-hidden />
          {t("system.sessions.details_short")}
        </Button>
      </div>
      <div id={region} hidden={!open} className="bg-muted/50 rounded-md px-3 py-2">
        {open && <SessionFacts s={s} detail={detail} />}
      </div>
    </li>
  );
}

/** A playback on a phone: its file, delivery and client, how many opens and probes, then its reads and, once expanded, its probes. */
function PlaybackCard({
  playback: p,
  expanded,
  onToggleProbes,
  open,
  onToggle,
  detail,
}: {
  playback: Playback<Session>;
  expanded: boolean;
  onToggleProbes: () => void;
  open: number | null;
  onToggle: (id: number) => void;
  detail: UseQueryResult<SessionDto>;
}) {
  const { t } = useTranslation();
  const sum = playbackSummary(p);
  const l = p.latest;
  return (
    <li>
      <div className="bg-muted/50 flex min-w-0 flex-col gap-1 px-3 py-2.5">
        <div className="font-medium whitespace-normal wrap-anywhere">
          <ReleaseName name={displayName(l.path)} />
        </div>
        <div className="text-muted-foreground flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs">
          <Badge variant="outline">{deliveryLabel(t, l.delivery)}</Badge>
          {/* One line: the full client is in each read's details. */}
          <span className="line-clamp-1 min-w-0 break-all">
            <Client client={l.client} />
          </span>
        </div>
        <div className="text-muted-foreground flex flex-wrap gap-x-2 gap-y-0.5 text-xs">
          {sum.opens > 0 && <span>{t("overview.reads.opens", { count: sum.opens })}</span>}
          {sum.probes > 0 &&
            (sum.probeOnly ? (
              <span>{t("overview.reads.probes", { count: sum.probes })}</span>
            ) : (
              <ProbeToggle count={sum.probes} expanded={expanded} onClick={onToggleProbes} />
            ))}
          {sum.open && <span className="text-primary">{t("system.sessions.open")}</span>}
          {sum.stalls > 0 && <span className="text-warning-text">{t("overview.reads.stall_count", { count: sum.stalls })} · {fixed(sum.stallMs / 1000, 1)}s</span>}
        </div>
      </div>
      <ol className="divide-y border-y">
        {playbackRows(p, expanded).map(({ s, probe }) => (
          <SessionLine key={s.id} s={s} probe={probe} open={open === s.id} onToggle={() => onToggle(s.id)} detail={detail} />
        ))}
      </ol>
    </li>
  );
}

function Sessions() {
  const { t } = useTranslation();
  useHashTarget("sessions");
  const sessions = useQuery({
    queryKey: ["sessions"],
    queryFn: () => getJson<SessionDto[]>("/api/v1/sessions"),
    refetchInterval: 5_000,
  });
  const [open, setOpen] = useState<number | null>(null);
  const toggle = (id: number) => setOpen((o) => (o === id ? null : id));
  const detail = useQuery({
    queryKey: ["sessions", open],
    queryFn: () => getJson<SessionDto>(`/api/v1/sessions/${open}`),
    enabled: open != null,
  });
  // The playbacks whose probes show, by the id of their oldest read: unlike `key`, it does not move when that read closes.
  const [expanded, setExpanded] = useState<Set<number>>(new Set());
  const probeId = (p: Playback<Session>) => p.oldest.id;
  const toggleProbes = (id: number) =>
    setExpanded((prev) => {
      const next = new Set(prev);
      if (!next.delete(id)) next.add(id);
      return next;
    });
  // The list is paged by playback: a playback's reads and probes stay on one page, each with its own details button.
  const groups = playbacks(sessions.data ?? []);
  const [offset, setOffset] = useState(0);
  const start = pageWithin(offset, groups.length, SESSIONS_PAGE);
  // A list that shrank leaves the last page; keep that page when the list grows again.
  if (start !== offset) setOffset(start);
  const page = groups.slice(start, start + SESSIONS_PAGE);
  // A probe sits under the playback it belongs to, dimmed, behind the toggle on the playback's first row.
  const rows = page.flatMap((p) => {
    const id = probeId(p);
    const shown = expanded.has(id);
    const toggle =
      p.reads.length > 0 && p.probes.length > 0 ? <ProbeToggle count={p.probes.length} expanded={shown} onClick={() => toggleProbes(id)} /> : null;
    return playbackRows(p, shown).map((row, i) => ({ ...row, toggle: i === 0 ? toggle : null }));
  });
  return (
    <section id="sessions" tabIndex={-1} aria-labelledby="sessions-title" className="mb-6 scroll-mt-16 outline-none">
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <h2 id="sessions-title" className="mr-auto font-medium">
          {t("system.sessions.title")}
        </h2>
        <span className="text-muted-foreground text-xs">{t("system.sessions.hint")}</span>
      </div>
      <NotRefreshed query={sessions} className="mb-3" />
      {!sessions.data ? (
        sessions.error ? <Failure error={sessions.error} /> : <Loading />
      ) : sessions.data.length === 0 ? (
        <Empty title={t("system.sessions.empty_title")}>{t("system.sessions.empty_body")}</Empty>
      ) : (
        <Panel>
          {/* Below xl: a card per playback, every fact wraps; the table, from xl, shows every column. */}
          <ul className="divide-y xl:hidden">
            {page.map((p) => (
              <PlaybackCard
                key={p.key}
                playback={p}
                expanded={expanded.has(probeId(p))}
                onToggleProbes={() => toggleProbes(probeId(p))}
                open={open}
                onToggle={toggle}
                detail={detail}
              />
            ))}
          </ul>
          <div className="hidden xl:block">
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t("system.sessions.file")}</TableHead>
                  <TableHead className="w-24">{t("system.sessions.delivery")}</TableHead>
                  <TableHead className="w-28 text-right">{t("system.sessions.served")}</TableHead>
                  <TableHead className="w-24 text-right">{t("system.sessions.stalls")}</TableHead>
                  <TableHead className="w-24 text-right">{t("system.sessions.opened")}</TableHead>
                  <TableHead className="w-12">
                    <span className="sr-only">{t("system.sessions.actions")}</span>
                  </TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.map(({ s, probe, nested, toggle: probes }) => (
                  <SessionRow key={s.id} s={s} probe={probe} nested={nested} probes={probes} open={open === s.id} onToggle={() => toggle(s.id)} detail={detail} />
                ))}
              </TableBody>
            </Table>
          </div>
        </Panel>
      )}
      {sessions.data && <Pager offset={start} more={start + SESSIONS_PAGE < groups.length} onChange={setOffset} size={SESSIONS_PAGE} />}
    </section>
  );
}

function SessionRow({
  s,
  probe,
  nested,
  probes,
  open,
  onToggle,
  detail,
}: {
  s: Session;
  probe: boolean;
  nested: boolean;
  probes: ReactNode;
  open: boolean;
  onToggle: () => void;
  detail: UseQueryResult<SessionDto>;
}) {
  const { t } = useTranslation();
  const region = useId();
  return (
    <>
      <TableRow className={cn(nested && "bg-muted/30", probe && "text-muted-foreground")}>
        <TableCell className={cn("w-full max-w-0", nested && "pl-9")}>
          <span className="block font-medium whitespace-normal wrap-anywhere">
            <ReleaseName name={displayName(s.path)} />
          </span>
          <div className="text-muted-foreground text-xs whitespace-normal wrap-anywhere">
            {s.client || t("system.sessions.unknown_client")}
            {s.closed_at == null && <span className="text-primary"> · {t("system.sessions.open")}</span>}
            {probe && (
              <>
                {" "}
                <ProbeBadge />
              </>
            )}
          </div>
          {probes && <div className="text-muted-foreground text-xs">{probes}</div>}
        </TableCell>
        <TableCell>
          <Badge variant="outline">{deliveryLabel(t, s.delivery)}</Badge>
        </TableCell>
        <TableCell className="text-right tabular-nums">
          {bytes(s.served)}
          {s.size > 0 && <span className="text-muted-foreground"> / {bytes(s.size)}</span>}
        </TableCell>
        <TableCell className={cn("text-right tabular-nums", s.stalls > 0 && "text-warning-text")}>
          {s.stalls > 0 ? stallText(s.stalls, s.stall_ms) : "0"}
        </TableCell>
        <TableCell className="text-muted-foreground text-right tabular-nums">{ago(s.opened_at)}</TableCell>
        <TableCell className="text-right">
          <Button variant="ghost" size="icon-sm" aria-label={t("system.sessions.details")} aria-expanded={open} aria-controls={region} onClick={onToggle}>
            {open ? <ChevronDown /> : <ChevronRight />}
          </Button>
        </TableCell>
      </TableRow>
      <TableRow id={region} hidden={!open} className="hover:bg-transparent">
        <TableCell colSpan={6} className="bg-muted/40 whitespace-normal">
          {open && <SessionFacts s={s} detail={detail} />}
        </TableCell>
      </TableRow>
    </>
  );
}

type LogRow = Schemas["Entry"] & { id: string };

/** Entries with an ID that later ones do not change, so a row is never built again and text selected in it stays selected. */
function withIds(entries: Schemas["Entry"][]): LogRow[] {
  const seen = new Map<number, number>();
  return entries.map((e) => {
    const n = seen.get(e.time) ?? 0;
    seen.set(e.time, n + 1);
    return { ...e, id: `${e.time}-${n}` };
  });
}

/** Whether some text in `element` is selected, also by a selection that starts above it. */
function hasSelection(element: HTMLElement) {
  const selection = getSelection();
  return !!selection && !selection.isCollapsed && selection.getRangeAt(0).intersectsNode(element);
}

/** Whether someone reads inside `list`: its first child, a marker, is scrolled out of sight, or some of its text is selected. */
function useReading(list: RefObject<HTMLElement | null>) {
  const [scrolled, setScrolled] = useState(false);
  const [selecting, setSelecting] = useState(false);
  useEffect(() => {
    const element = list.current!;
    // Everything further down counts as in sight. A fling can carry the marker from below the window to above it at once,
    // and an observer of the window alone sees no change then.
    const watch = new IntersectionObserver(([entry]) => setScrolled(!entry!.isIntersecting), { rootMargin: "0px 0px 1000000px" });
    watch.observe(element.firstElementChild!);
    const select = () => setSelecting(hasSelection(element));
    document.addEventListener("selectionchange", select);
    return () => {
      watch.disconnect();
      document.removeEventListener("selectionchange", select);
    };
  }, [list]);
  // When the selected row goes away, such as with another level, no event says so.
  useEffect(() => setSelecting(hasSelection(list.current!)));
  return scrolled || selecting;
}

function Logs() {
  const { t } = useTranslation();
  const [paused, setPaused] = useState(false);
  const title = useRef<HTMLHeadingElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const [level, setLevel] = useState<Level>("info");
  const [filter, setFilter] = useState("");
  const [limit, setLimit] = useState(LOG_ROWS);
  const [params, setParams] = useSearchParams();
  const task = params.get("task") ?? undefined;
  const search = useDeferredValue(filter.trim().toLowerCase());
  const logs = useQuery({
    queryKey: ["logs", level, task],
    queryFn: () => body(api.GET("/api/v1/logs", { params: { query: { level, task } } })),
    refetchInterval: 3000,
    placeholderData: keepPreviousData,
    // A level that is opened again while the list holds starts from its current entries, not from those of last time.
    gcTime: 0,
  });
  const entries = useMemo(() => withIds(logs.data ?? []), [logs.data]);
  const matches = (e: LogRow) => !search || `${e.message} ${e.fields} ${e.target}`.toLowerCase().includes(search);
  const reading = useReading(list);
  const hold = (reading || paused) && logs.data !== undefined;
  // The entries from when the reading began. The server sends only the newest ones, so it cannot give them again.
  const [held, setHeld] = useState<{ view: string; entries: LogRow[] }>();
  const view = `${level} ${task ?? ""}`;
  useEffect(() => {
    if (!hold || logs.isPlaceholderData) setHeld(undefined);
    else setHeld((h) => (h?.view === view ? h : { view, entries }));
  }, [hold, view, entries, logs.isPlaceholderData]);
  const still = hold && held?.view === view ? held.entries : undefined;
  const waiting = useMemo(() => {
    if (!still) return [];
    const last = still.at(-1)?.time ?? 0;
    const known = new Set(still.map((e) => e.id));
    return entries.filter((e) => e.time >= last && !known.has(e.id));
  }, [still, entries]).filter(matches).length;
  const shown = (still ?? entries).filter(matches).reverse();
  const rows = shown.slice(0, limit);
  // Timestamps differ in length ("2:11:25 PM", "12:58:47 PM"). The list is monospace, so the longest one in
  // characters sets one width for all, and the level and message columns line up.
  const stampWidth = `${Math.max(0, ...rows.map((e) => stamp(e.time).length))}ch`;

  return (
    <section>
      <div className="mb-3 flex flex-wrap items-center gap-2">
        <h2 ref={title} tabIndex={-1} className="mr-auto scroll-mt-16 font-medium lg:scroll-mt-4">
          {t("system.logs.title")}
        </h2>
        <IconButton
          size="icon"
          variant={paused ? "secondary" : "outline"}
          label={paused ? t("system.logs.follow") : t("system.logs.pause")}
          onClick={() => {
            // Selected text holds the list as well.
            if (paused) getSelection()?.removeAllRanges();
            setPaused(!paused);
          }}
        >
          {paused ? <Play /> : <Pause />}
        </IconButton>
        <Select
          value={task ?? "all"}
          onValueChange={(v) =>
            setParams(
              (p) => {
                if (v === "all") p.delete("task");
                else p.set("task", v);
                return p;
              },
              { replace: true },
            )
          }
        >
          <SelectTrigger aria-label={t("system.logs.task")} className="w-full sm:w-52">
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="all">{t("system.logs.all")}</SelectItem>
            {Object.entries(jobTitles).map(([job, title]) => (
              <SelectItem key={job} value={job}>
                {t(title)}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <div className="relative w-full sm:w-56">
          <Search className="text-muted-foreground pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2" aria-hidden />
          <Input
            type="search"
            className="pl-8"
            placeholder={t("system.logs.filter")}
            aria-label={t("system.logs.filter_label")}
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
          />
        </div>
        <ToggleGroup
          type="single"
          variant="outline"
          aria-label={t("system.logs.level_label")}
          value={level}
          onValueChange={(value) => value && setLevel(value as Level)}
        >
          {levels.map((l) => (
            <ToggleGroupItem key={l.level} value={l.level} className="data-[state=on]:bg-primary/15 data-[state=on]:text-primary px-3">
              {t(l.label)}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      </div>
      <NotRefreshed query={logs} className="mb-3" />
      {/* The bar also shows when no held entry matches the filter, because one that came later may. */}
      <div ref={list}>
        {/* The marker of `useReading`. Below `lg` it sits as much higher as the top bar covers. */}
        <div aria-hidden className="pointer-events-none relative -top-12 h-px lg:top-0" />
        {/* It takes no height, so nothing moves when it shows, and it sits where rows are mostly empty. */}
        <div className="sticky top-14 z-10 flex h-0 items-start justify-end px-2 lg:top-2">
          {/* The number of new entries grows all the time, so only that the list holds is announced. */}
          <span role="status" className="sr-only">
            {hold && t("system.logs.held")}
          </span>
          {hold && (
            <div className="bg-popover text-popover-foreground flex min-h-8 max-w-full flex-wrap items-center gap-x-2.5 gap-y-1 rounded-lg border py-0.5 pr-1 pl-3 text-xs shadow-md">
              <Pause className="text-muted-foreground size-3.5" aria-hidden />
              <span className="tabular-nums">{waiting > 0 ? t("system.logs.new", { count: waiting }) : t("system.logs.held")}</span>
              <Button
                size="xs"
                variant="outline"
                onClick={() => {
                  setPaused(false);
                  getSelection()?.removeAllRanges();
                  title.current?.scrollIntoView({ block: "start" });
                  title.current?.focus({ preventScroll: true });
                }}
              >
                <ArrowUp />
                {t("system.logs.latest")}
              </Button>
            </div>
          )}
        </div>
        {!logs.data ? (
          logs.error ? <Failure error={logs.error} /> : <Loading />
        ) : shown.length === 0 ? (
          <Empty title={t("system.logs.empty_title")}>{search ? t("system.logs.no_match") : t("system.logs.empty")}</Empty>
        ) : (
          <>
            <ul className="bg-card divide-y rounded-lg border font-mono text-xs">
              {rows.map((e, i) => (
                <Fragment key={e.id}>
                  <li className="hover:bg-muted/40 flex flex-wrap gap-x-3 px-3 py-1.5 sm:flex-nowrap">
                    <time
                      className="text-muted-foreground shrink-0 tabular-nums sm:min-w-(--stamp)"
                      style={{ "--stamp": stampWidth } as CSSProperties}
                      title={stamp(e.time)}
                    >
                      <span className="sm:hidden">{clock(e.time)}</span>
                      <span className="hidden sm:inline">{stamp(e.time)}</span>
                    </time>
                    <span className={cn("w-10 shrink-0 uppercase", tone[e.level])}>{e.level}</span>
                    <div className="min-w-0 flex-1 basis-full break-words sm:basis-auto">
                      <span lang="en">{e.message}</span>
                      {e.task && !task && (
                        <Badge variant="outline" className="ml-1.5 max-w-full align-middle font-sans">
                          {Object.hasOwn(jobTitles, e.task) ? t(jobTitles[e.task as keyof typeof jobTitles]) : e.task}
                        </Badge>
                      )}
                      {e.fields && (
                        <span lang="en" className="text-muted-foreground">
                          {" "}
                          {e.fields}
                        </span>
                      )}
                      <span className="text-muted-foreground"> · {e.target}</span>
                    </div>
                  </li>
                  {i + 1 < Math.min(limit, shown.length) && shown[i + 1]?.run !== e.run && (
                    <li className="bg-muted/40 text-muted-foreground flex items-center gap-2 px-3 py-1.5 font-sans">
                      <span data-slot="status-dot" className="bg-primary size-1.5 rounded-full" />
                      <span className="text-foreground font-medium">{t("system.logs.restarted")}</span>
                      {e.run && <time className="tabular-nums">{stamp(e.run)}</time>}
                    </li>
                  )}
                </Fragment>
              ))}
            </ul>
            {shown.length > LOG_ROWS && (
              <div className="text-muted-foreground mt-3 flex items-center justify-end gap-2 text-xs">
                <span className="tabular-nums">
                  {t("system.logs.shown", { shown: Math.min(limit, shown.length), total: shown.length })}
                </span>
                {limit > LOG_ROWS && (
                  <Button variant="ghost" size="sm" onClick={() => setLimit(LOG_ROWS)}>
                    {t("system.logs.fewer")}
                  </Button>
                )}
                {limit < shown.length && (
                  <Button variant="outline" size="sm" onClick={() => setLimit((n) => n + LOG_ROWS)}>
                    {t("system.logs.more")}
                  </Button>
                )}
              </div>
            )}
          </>
        )}
      </div>
    </section>
  );
}
