import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { CheckCheck, ChevronRight, Download, Eye, Info, Loader2, Pause, Play, RotateCcw, Search, Trash2, TriangleAlert, Upload } from "lucide-react";
import { type ReactNode, useEffect, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { Link, useLocation } from "react-router";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import { useOutdated } from "../connection";
import { ago, bytes, duration, pct, stamp } from "../format";
import { useHashTarget } from "../lib/hash-target";
import { playbacks } from "../lib/playbacks";
import { playbackRows } from "../lib/sessions";
import { ProbeBadge, ProbeToggle } from "../components/probe";
import { useLive } from "../live-sample";
import { useSettings } from "../settings";
import { cn } from "@/lib/utils";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { ConfirmDialog, Empty, Failure, IconButton, InfoTip, Loading, NotRefreshed, PAGE, PageCheckbox, PageHeader, Pager, pageWithin, Panel, ReadFailure, ReleaseName, RowActions, Status, useReadFailed } from "../ui";
import { NzbPreviewDialog } from "../nzb-preview";
import { NzbDrop } from "../components/nzb-drop";
import { QueueBulk, type Row } from "../components/queue-bulk";
import { Checkbox } from "@/components/ui/checkbox";

const RING = 2 * Math.PI * 6;
const DAY_MS = 24 * 60 * 60 * 1000;
const SEEN = "infinidysk.queue.seen-through";

function readSeenThrough() {
  try {
    const value = localStorage.getItem(SEEN);
    return value !== null && value.trim() !== "" && Number.isSafeInteger(Number(value)) ? Number(value) : undefined;
  } catch {
    return undefined;
  }
}

/** Fired on `window` after this tab changes the seen marker, so a mounted Queue reads it again. */
const SEEN_CHANGED = "infinidysk:queue-seen";
/**
 * Counts marker changes in this tab, including ones another tab made. An Undo acts only while
 * the count is the one its own mark left: the stored timestamp alone cannot tell a later mark of
 * the same imports from the mark the Undo belongs to.
 */
let seenChanges = 0;
// Registered once with the module, so marks from other tabs count while no Queue is on screen.
addEventListener("storage", (e) => {
  if (e.key !== SEEN && e.key !== null) return;
  seenChanges++;
  dispatchEvent(new Event(SEEN_CHANGED));
});

/** Stores the seen marker; `undefined` clears it. False when the browser refused to store it. */
function writeSeenThrough(value: number | undefined) {
  try {
    if (value === undefined) localStorage.removeItem(SEEN);
    else localStorage.setItem(SEEN, String(value));
    seenChanges++;
    dispatchEvent(new Event(SEEN_CHANGED));
    return true;
  } catch {
    return false;
  }
}

function Importing({ id }: { id: string }) {
  const { t } = useTranslation();
  const outdated = useOutdated();
  // Kept fresh by the `live` server-sent event every 2 s.
  const live = useLive();
  const progress = live.data?.imports.find((i) => i.id === id);
  if (!progress) {
    return (
      <span className="text-primary inline-flex items-center gap-2">
        <Loader2 className="size-3.5 animate-spin" />
        {t("queue.status.importing")}
      </span>
    );
  }
  const eta = outdated || progress.eta_ms == null ? null : duration(Math.max(1, Math.round(progress.eta_ms / 1000)));
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <span className="text-primary inline-flex items-center gap-2 tabular-nums">
          <svg
            viewBox="0 0 16 16"
            className="size-3.5 shrink-0 -rotate-90"
            role="progressbar"
            aria-label={t("queue.importing.progress")}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={progress.percent}
          >
            <circle cx="8" cy="8" r="6" fill="none" strokeWidth="2.5" className="stroke-muted" />
            <circle
              cx="8"
              cy="8"
              r="6"
              fill="none"
              strokeWidth="2.5"
              stroke="currentColor"
              strokeDasharray={RING}
              strokeDashoffset={RING * (1 - progress.percent / 100)}
              className="transition-[stroke-dashoffset] duration-500"
            />
          </svg>
          {pct(progress.percent)}
          {eta && <span className="text-muted-foreground hidden sm:inline">· {t("queue.importing.time_left", { time: eta })}</span>}
        </span>
      </TooltipTrigger>
      <TooltipContent className="max-w-xs text-pretty">
        {eta ? (
          <span lang="en">{progress.step}</span>
        ) : (
          <Trans
            i18nKey="queue.importing.estimating"
            values={{ step: progress.step }}
            components={{ step: <span lang="en" /> }}
          />
        )}
      </TooltipContent>
    </Tooltip>
  );
}

/** Where a job stands at the external SABnzbd it was forwarded to (#571). */
function Forwarded({ job }: { job: Schemas["QueueJob"] }) {
  const { t } = useTranslation();
  const forward = job.forward;
  if (!forward) return null;
  const retrying = forward.attempts > 0 && forward.next_attempt_at != null && forward.phase !== "importing";
  const text = retrying
    ? t("queue.status.forwarded_retrying", { time: stamp(forward.next_attempt_at ?? 0) })
    : forward.phase === "sending"
      ? t("queue.status.forwarded_sending")
      : forward.phase === "importing"
        ? t("queue.status.forwarded_finishing")
        : (forward.progress_permille ?? 0) > 0
          ? t("queue.status.forwarded_downloading", { percent: pct((forward.progress_permille ?? 0) / 10) })
          : t("queue.status.forwarded_queued");
  return (
    <span title={t("queue.forwarded.reason", { reason: forward.reason })}>
      <Status tone={retrying ? "warning" : "muted"} compact>
        {text}
      </Status>
    </span>
  );
}

function JobStatus({ job }: { job: Schemas["QueueJob"] }) {
  const { t } = useTranslation();
  switch (job.status) {
    case "forwarded":
      return <Forwarded job={job} />;
    case "importing":
      return <Importing id={job.id} />;
    case "waiting":
      return (
        <span title={job.retry_at ? t("queue.status.retrying", { time: stamp(job.retry_at) }) : undefined}>
          <Status tone="warning" compact>
            {t("queue.status.waiting")}
          </Status>
        </span>
      );
    case "paused":
      return (
        <Status tone="muted" compact>
          {t("queue.status.paused")}
        </Status>
      );
    default:
      return (
        <Status tone="muted" compact>
          {t("queue.status.queued")}
        </Status>
      );
  }
}

/** Deletes the external SABnzbd has not confirmed yet, so a stuck one is not silent. */
function PendingForwardDeletes() {
  const { t } = useTranslation();
  const pending = useQuery({
    queryKey: ["forward-deletes"],
    queryFn: () => body(api.GET("/api/v1/queue/forward-deletes")),
    refetchInterval: 15_000,
  });
  const count = pending.data?.length ?? 0;
  const failed = useReadFailed(pending);
  if (count === 0) return failed ? <ReadFailure query={pending} className="mb-4" /> : null;
  const oldest = pending.data?.find((d) => d.last_error);
  return (
    <>
      <NotRefreshed query={pending} className="mb-2" />
      <Alert className="mb-4">
        <TriangleAlert />
        <AlertTitle>{t("queue.forwarded.deletes_title", { count })}</AlertTitle>
        <AlertDescription>{oldest?.last_error ?? t("queue.forwarded.deletes_body")}</AlertDescription>
      </Alert>
    </>
  );
}

/** An active job's status; with an error from an earlier attempt, it opens that error. */
function ActiveStatus({ job }: { job: Schemas["QueueJob"] }) {
  const { t } = useTranslation();
  if (!job.last_error || job.status === "importing") return <JobStatus job={job} />;
  return (
    <ErrorDetails
      status={<JobStatus job={job} />}
      title={t("queue.error.last_attempt")}
      name={job.name}
      message={job.last_error}
      note={
        [
          job.attempts > 1 && t("queue.error.attempts", { count: job.attempts }),
          job.stuck_count > 0 && (job.stuck_count === 1 ? t("queue.error.stalled_once") : t("queue.error.stalled", { count: job.stuck_count })),
          job.retry_at && t("queue.error.next_try", { time: stamp(job.retry_at) }),
        ]
          .filter(Boolean)
          .join(" · ") || undefined
      }
    />
  );
}

/** A finished job's status; a failure with a message opens it. */
function FinishedStatus({ job, onRetry }: { job: Schemas["HistoryJob"]; onRetry: () => void }) {
  const { t } = useTranslation();
  if (job.status === "completed") {
    return (
      <Status tone="success" compact>
        {t("queue.status.completed")}
        {job.forwarded && <span className="text-muted-foreground ml-1 font-normal">· {t("queue.forwarded.via")}</span>}
      </Status>
    );
  }
  const failed = (
    <Status tone="destructive" compact>
      {t("queue.status.failed")}
    </Status>
  );
  if (!job.fail_message) return failed;
  return <ErrorDetails status={failed} title={t("queue.error.import_failed")} name={job.name} message={job.fail_message} onRetry={onRetry} />;
}

/** Size and relative time for the phone layout, with the absolute time on hover like the wide-screen cells. */
function Meta({ bytes: size, at, finished }: { bytes: number; at: number; finished?: boolean }) {
  const { t } = useTranslation();
  const when = finished ? t("queue.finished_at", { time: stamp(at) }) : t("queue.added_at", { time: stamp(at) });
  return (
    <>
      {bytes(size)} · <span title={when}>{ago(at)}</span>
    </>
  );
}

/**
 * The release name, with an optional reason under it, such as why an import failed.
 * Below `sm` the status, size and time columns are hidden: the name takes the row's width and wraps to two lines,
 * `status` and `meta` show on one line under it, and the reason keeps two lines (the status opens the full text),
 * so jobs that share a long prefix stay distinguishable on a phone.
 */
function Name({ name, href, reason, status, meta }: { name: string; href?: string; reason?: string; status?: ReactNode; meta?: ReactNode }) {
  const nameClass = "line-clamp-2 font-medium whitespace-normal wrap-anywhere sm:line-clamp-1";
  return (
    <TableCell className="w-full max-w-0">
      {href ? (
        <Link to={href} className={cn(nameClass, "hover:underline")} title={name}>
          <ReleaseName name={name} />
        </Link>
      ) : (
        <div className={nameClass} title={name}>
          <ReleaseName name={name} />
        </div>
      )}
      {(status || meta) && (
        <div className="text-muted-foreground mt-0.5 flex flex-wrap items-center gap-x-3 text-xs tabular-nums sm:hidden">
          {status && <span className="text-foreground">{status}</span>}
          {meta && <span>{meta}</span>}
        </div>
      )}
      {reason && (
        <div lang="en" className="text-muted-foreground line-clamp-2 text-xs whitespace-normal wrap-anywhere sm:line-clamp-none">
          {reason}
        </div>
      )}
    </TableCell>
  );
}

/** A status followed by an icon that opens the full error, which is too long for the row. */
function ErrorDetails({
  status,
  title,
  name,
  message,
  note,
  onRetry,
}: {
  status: ReactNode;
  title: string;
  name: string;
  message: string;
  note?: string;
  onRetry?: () => void;
}) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  return (
    <span className="inline-flex items-center gap-1">
      {status}
      <IconButton size="icon-xs" className="text-muted-foreground" label={t("queue.error.show")} onClick={() => setOpen(true)}>
        <Info />
      </IconButton>
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogContent className="sm:max-w-2xl">
          <DialogHeader>
            <DialogTitle>{title}</DialogTitle>
            <DialogDescription className="break-all">
              <ReleaseName name={name} />
            </DialogDescription>
          </DialogHeader>
          <div lang="en" className="bg-muted/50 max-h-[60vh] overflow-auto rounded-md border p-3 font-mono text-xs wrap-anywhere whitespace-pre-wrap">
            {message}
          </div>
          {note && <p className="text-muted-foreground text-xs">{note}</p>}
          <DialogFooter>
            {onRetry && (
              <Button
                variant="outline"
                onClick={() => {
                  onRetry();
                  setOpen(false);
                }}
              >
                <RotateCcw />
                {t("queue.retry")}
              </Button>
            )}
            <Button onClick={() => setOpen(false)}>{t("common.close")}</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </span>
  );
}

/** Picks NZB files and queues each under the chosen category. */
function AddNzbs() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const settings = useSettings();
  const input = useRef<HTMLInputElement>(null);
  const previewInput = useRef<HTMLInputElement>(null);
  const [previewed, setPreviewed] = useState<File | null>(null);
  const [category, setCategory] = useState<string>();
  const sab = settings.data?.settings.sab;
  // Radix Select throws on an empty item value, so blanks never reach it.
  const categories = sab
    ? [...new Set([sab.manual_category, ...sab.categories].map((c) => c.trim()).filter(Boolean))]
    : [];
  const chosen = category ?? categories[0];
  const upload = useMutation({
    mutationFn: async (files: File[]) => {
      let queued = 0;
      let rejected = 0;
      let stopped: string | null = null;
      for (const file of files) {
        const form = new FormData();
        if (chosen) form.append("category", chosen);
        form.append("nzb", file);
        try {
          const { ids, rejected: failed, error } = await body(api.POST("/api/v1/queue", { body: {} as Schemas["Upload"], bodySerializer: () => form }));
          queued += ids.length;
          rejected += failed.length;
          // An upload that stopped part-way still queued the ids above; its reason is shown.
          if (error && stopped === null) stopped = error;
        } catch (error) {
          toast.error(`${file.name}: ${(error as Error).message}`);
        }
      }
      return { queued, rejected, stopped };
    },
    onSuccess: ({ queued, rejected, stopped }) => {
      if (queued > 0) toast.success(t("queue.add.queued", { count: queued, category: chosen }));
      if (rejected > 0) toast.error(t("queue.add.rejected", { count: rejected }));
      if (stopped) toast.error(t("queue.add.stopped", { reason: stopped }));
    },
    onSettled: () => client.invalidateQueries({ queryKey: ["queue"] }),
  });

  return (
    <div className="flex max-w-full min-w-0 items-center gap-2">
      <Select value={chosen ?? ""} onValueChange={setCategory} disabled={!sab}>
        <SelectTrigger size="sm" className={cn("max-w-56 min-w-0", !chosen && "w-44")} aria-label={t("queue.add.category_label")}>
          <SelectValue placeholder={t("queue.add.category")}>
            {chosen && (
              <span className="truncate">
                <Trans
                  i18nKey="queue.add.category_value"
                  values={{ category: chosen }}
                  components={{ muted: <span className="text-muted-foreground" /> }}
                />
              </span>
            )}
          </SelectValue>
        </SelectTrigger>
        <SelectContent>
          {categories.map((c) => (
            <SelectItem key={c} value={c}>
              {c}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Button size="sm" disabled={!sab || upload.isPending} onClick={() => input.current?.click()}>
        {upload.isPending ? <Loader2 className="animate-spin" /> : <Upload />}
        {t("queue.add.button")}
      </Button>
      <Button size="sm" variant="outline" disabled={!sab} onClick={() => previewInput.current?.click()}>
        <Eye />
        {t("preview.action")}
      </Button>
      <input
        ref={input}
        type="file"
        accept=".nzb,.gz,.bz2,.zip,.rar,.7z,application/x-nzb,application/gzip,application/x-bzip2,application/zip,application/x-rar-compressed,application/x-7z-compressed,application/octet-stream"
        multiple
        hidden
        onChange={(e) => {
          const files = Array.from(e.target.files ?? []);
          e.target.value = "";
          if (files.length > 0) upload.mutate(files);
        }}
      />
      <input
        ref={previewInput}
        type="file"
        accept=".nzb,.gz,.bz2,application/x-nzb,application/gzip,application/x-bzip2,application/octet-stream"
        hidden
        onChange={(e) => {
          const [file] = Array.from(e.target.files ?? []);
          e.target.value = "";
          if (file) setPreviewed(file);
        }}
      />
      <NzbPreviewDialog source={previewed && { file: previewed }} onClose={() => setPreviewed(null)} />
      <NzbDrop
        category={chosen}
        refused={!sab ? t("queue.drop.not_ready") : upload.isPending ? t("queue.drop.busy") : undefined}
        onFiles={(files) => upload.mutate(files)}
      />
    </div>
  );
}

/** Finished downloads an Arr will not import for a reason only the user can settle, counted per Arr, and Arr queues too long to read in full. */
function ArrIssues({ instances: all }: { instances: Schemas["ArrInstanceStatus"][] }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [removing, setRemoving] = useState<{ id: string; name: string; count: number } | null>(null);
  // Overview links here with this hash: open the list, since the Arr's messages are the point of the visit.
  const { hash } = useLocation();
  useHashTarget("arr-issues");
  const instances = all
    .map((i) => ({
      id: i.id,
      name: i.name,
      downloads: i.queue_issues.flatMap((issue) => (issue.kind === "download" ? [issue] : [])),
    }))
    .filter((i) => i.downloads.length > 0);
  const issues = instances.flatMap((i) => i.downloads.map((issue) => ({ arr: i.name, ...issue })));
  const remove = useMutation({
    mutationFn: (target: { id: string; name: string }) =>
      body(api.POST("/api/v1/arr/queue/remove-unimportable", { body: { instance: target.id } })),
    onSuccess: (result, target) =>
      toast.success(t("queue.issues.removed", { count: result.removed, arr: target.name })),
    onSettled: () => client.invalidateQueries({ queryKey: ["arr-status"] }),
  });
  const partial = all.flatMap((i) => i.queue_issues.flatMap((issue) => (issue.kind === "partial_queue" ? [{ arr: i.name, ...issue }] : [])));
  return (
    <>
      {partial.length > 0 && (
        <Alert className="mb-6">
          <TriangleAlert className="text-warning-text" />
          <AlertTitle>
            {partial.length === 1
              ? partial.some((p) => p.total == null)
                ? t("queue.partial.title_single_maybe", { arr: partial[0]?.arr })
                : t("queue.partial.title_single", { arr: partial[0]?.arr })
              : partial.some((p) => p.total == null)
                ? t("queue.partial.title_several_maybe")
                : t("queue.partial.title_several")}
          </AlertTitle>
          <AlertDescription>
            {partial.map((p) => (
              <div key={p.arr}>
                {p.total != null
                  ? t("queue.partial.read_of_total", { arr: p.arr, read: p.read, count: p.total })
                  : t("queue.partial.read_more", { arr: p.arr, count: p.read })}
              </div>
            ))}
            <div>{t("queue.partial.note")}</div>
          </AlertDescription>
        </Alert>
      )}
      {issues.length > 0 && (
        <Alert id="arr-issues" tabIndex={-1} className="mb-6 scroll-mt-16 outline-none">
          <TriangleAlert className="text-warning-text" />
          <AlertTitle>
            {t("queue.issues.title", { count: issues.length })}
          </AlertTitle>
          <AlertDescription>
            {instances.map((i) => (
              <div key={i.id} className="flex flex-wrap items-center gap-x-3 gap-y-1">
                <span>{t("queue.issues.in_arr", { count: i.downloads.length, arr: i.name })}</span>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={remove.isPending}
                  onClick={() => setRemoving({ id: i.id, name: i.name, count: i.downloads.length })}
                >
                  <Trash2 />
                  {t("queue.issues.remove_unimportable")}
                </Button>
              </div>
            ))}
            <Collapsible className="group/issues w-full" defaultOpen={hash === "#arr-issues"}>
              <CollapsibleTrigger className="text-muted-foreground hover:text-foreground relative mt-2 flex items-center gap-1 rounded-sm text-xs font-medium tracking-wide uppercase outline-none after:absolute after:-inset-x-2 after:-inset-y-3 focus-visible:ring-3 focus-visible:ring-ring/50">
                <ChevronRight className="size-3.5 transition-transform group-data-[state=open]/issues:rotate-90" />
                {t("queue.issues.downloads")}
              </CollapsibleTrigger>
              <CollapsibleContent>
                <ul className="w-full divide-y">
                  {issues.map((issue, i) => (
                    <li key={i} className="min-w-0 py-2">
                      <div className="text-foreground truncate" title={issue.title}>
                        <ReleaseName name={issue.title} />
                        <span className="text-muted-foreground"> · {issue.arr}</span>
                      </div>
                      {/* The Arr's reason is what the user must act on, so it wraps instead of truncating. */}
                      {issue.messages.map((m, j) => (
                        <div key={j} lang="en" className="text-xs break-words text-pretty">
                          {m}
                        </div>
                      ))}
                    </li>
                  ))}
                </ul>
              </CollapsibleContent>
            </Collapsible>
          </AlertDescription>
        </Alert>
      )}
      {remove.error && <Failure error={remove.error} className="mb-6" />}
      <ConfirmDialog
        open={removing !== null}
        onOpenChange={(open) => {
          if (!open) setRemoving(null);
        }}
        title={t("queue.issues.remove_title", { arr: removing?.name })}
        message={
          removing ? t("queue.issues.remove_message", { count: removing.count }) : null
        }
        confirm={t("queue.issues.remove_confirm")}
        onConfirm={() => {
          if (removing) remove.mutate({ id: removing.id, name: removing.name });
          setRemoving(null);
        }}
      />
    </>
  );
}

/** Active jobs first, then finished ones, paged as one list. */
const PLAYS_PAGE = 10;

/** Finished direct plays of the last 7 days: streamed straight from an NZB, so they are no import and not in the history above (#633). */
function Plays() {
  const { t } = useTranslation();
  const plays = useQuery({
    queryKey: ["history", "plays"],
    queryFn: () => body(api.GET("/api/v1/history/plays")),
    refetchInterval: 30_000,
  });
  const [offset, setOffset] = useState(0);
  // The playbacks whose probes show, by their key.
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const toggle = (key: string) =>
    setExpanded((prev) => {
      const next = new Set(prev);
      if (!next.delete(key)) next.add(key);
      return next;
    });
  // Paged by playback, so a play and its probes stay on one page.
  const all = playbacks(plays.data ?? []);
  // A list that shrank leaves the last page; keep that page when the list grows again.
  const start = pageWithin(offset, all.length, PLAYS_PAGE);
  if (start !== offset) setOffset(start);
  const failed = useReadFailed(plays);
  if (!plays.data) return plays.error ? <Failure error={plays.error} className="mt-6" /> : null;
  if (all.length === 0) return failed ? <ReadFailure query={plays} className="mt-6" /> : null;
  const rows = all.slice(start, start + PLAYS_PAGE).flatMap((p) => {
    const shown = expanded.has(p.key);
    const probes =
      p.reads.length > 0 && p.probes.length > 0 ? <ProbeToggle count={p.probes.length} expanded={shown} onClick={() => toggle(p.key)} /> : null;
    return playbackRows(p, shown).map((row, i) => ({ ...row, toggle: i === 0 ? probes : null }));
  });
  return (
    <section className="mt-8">
      <h2 className="mb-1 font-medium">{t("queue.plays.title")}</h2>
      <p className="text-muted-foreground mb-3 text-sm">{t("queue.plays.recent")}</p>
      <NotRefreshed query={plays} className="mb-3" />
      <Panel>
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>{t("queue.plays.release")}</TableHead>
              <TableHead className="hidden sm:table-cell">{t("queue.plays.closed")}</TableHead>
              <TableHead className="text-right">{t("queue.plays.served")}</TableHead>
              <TableHead className="hidden text-right sm:table-cell">{t("queue.plays.duration")}</TableHead>
              <TableHead className="hidden text-right md:table-cell">{t("queue.plays.stalls")}</TableHead>
              <TableHead className="hidden text-right md:table-cell">{t("queue.plays.seeks")}</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map(({ s: r, probe, nested, toggle: probes }) => {
              const name = r.label ?? r.path;
              return (
                <TableRow key={`${r.opened_at}-${r.closed_at}-${r.path}-${r.client}`} className={cn(nested && "bg-muted/30", probe && "text-muted-foreground")}>
                  <TableCell className={cn("w-full max-w-0", nested && "pl-9")}>
                    <span className="block font-medium whitespace-normal wrap-anywhere" title={name}>
                      <ReleaseName name={name} />
                    </span>
                    <span className="text-muted-foreground block text-xs whitespace-normal wrap-anywhere">
                      {r.client}
                      {probe && (
                        <>
                          {" "}
                          <ProbeBadge />
                        </>
                      )}
                    </span>
                    {probes && <div className="text-muted-foreground text-xs">{probes}</div>}
                  </TableCell>
                  <TableCell className="text-muted-foreground hidden sm:table-cell">{ago(r.closed_at)}</TableCell>
                  <TableCell className="text-right tabular-nums">{bytes(r.served)}</TableCell>
                  <TableCell className="hidden text-right tabular-nums sm:table-cell">{duration(Math.max(1, Math.round((r.closed_at - r.opened_at) / 1000)))}</TableCell>
                  <TableCell className="hidden text-right tabular-nums md:table-cell">{r.stalls}</TableCell>
                  <TableCell className="hidden text-right tabular-nums md:table-cell">{r.seeks}</TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      </Panel>
      <Pager offset={start} more={start + PLAYS_PAGE < all.length} onChange={setOffset} size={PLAYS_PAGE} />
    </section>
  );
}

export function Queue() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [offset, setOffset] = useState(0);
  const [search, setSearch] = useState("");
  const [status, setStatus] = useState<"any" | Schemas["HistoryStatus"]>("any");
  const [seenThrough, setSeenThrough] = useState(readSeenThrough);
  // The toast's Undo can run after this page was left and opened again, and another tab can
  // move the marker: follow the stored value either way.
  useEffect(() => {
    const sync = () => {
      setSeenThrough(readSeenThrough());
      setOffset(0);
    };
    addEventListener(SEEN_CHANGED, sync);
    return () => removeEventListener(SEEN_CHANGED, sync);
  }, []);
  const term = search.trim();
  const filtered = term !== "" || status !== "any";
  const queue = useQuery({ queryKey: ["queue"], queryFn: () => body(api.GET("/api/v1/queue")) });
  const paused = useQuery({ queryKey: ["queue", "paused"], queryFn: () => body(api.GET("/api/v1/queue/paused")) });
  const setPaused = useMutation({
    mutationFn: (value: boolean) => body(api.PUT("/api/v1/queue/paused", { body: { paused: value } })),
    // The button turns with the answer, not only with the read that follows it.
    onSuccess: (state) => client.setQueryData(["queue", "paused"], state),
    onSettled: () => client.invalidateQueries({ queryKey: ["queue"] }),
  });
  const pauseJob = useMutation({
    mutationFn: ({ id, value }: { id: string; value: boolean }) =>
      body(api.PUT("/api/v1/queue/{id}/paused", { params: { path: { id } }, body: { paused: value } })),
    onSettled: () => client.invalidateQueries({ queryKey: ["queue"] }),
  });
  // Finished jobs filter on the server; active ones only by name, and not at all once a finished status is picked.
  const queued =
    queue.data?.filter((job) => status === "any" && (!term || job.name.toLowerCase().includes(term.toLowerCase()))) ?? [];
  const active = queued.slice(offset, offset + PAGE);
  const historyOffset = Math.max(0, offset - queued.length);
  const historyLimit = PAGE - active.length;
  const historyQuery = {
    limit: historyLimit + 1,
    offset: historyOffset,
    search: term || undefined,
    status: status === "any" ? undefined : status,
    // Search and status filters include the full history.
    failed_max_age_ms: filtered ? undefined : DAY_MS,
    finished_after_ms: filtered ? undefined : seenThrough,
  };
  const history = useQuery({
    queryKey: ["history", historyQuery],
    queryFn: () => body(api.GET("/api/v1/history", { params: { query: historyQuery } })),
    // Not `isSuccess`: a failed refresh keeps the queue, and with it the filters and the pages of the history.
    enabled: queue.data !== undefined,
    refetchInterval: filtered ? false : 60_000,
    placeholderData: keepPreviousData,
  });
  const arrs = useQuery({ queryKey: ["arr-status"], queryFn: () => body(api.GET("/api/v1/arr/status")), refetchInterval: 10_000 });
  const removeJob = useMutation({
    mutationFn: (id: string) => body(api.DELETE("/api/v1/queue/{id}", { params: { path: { id } } })),
    onSettled: () => client.invalidateQueries({ queryKey: ["queue"] }),
  });
  const removeHistory = useMutation({
    mutationFn: (id: string) => body(api.DELETE("/api/v1/history/{id}", { params: { path: { id } } })),
    onSettled: () => client.invalidateQueries({ queryKey: ["history"] }),
  });
  const retry = useMutation({
    mutationFn: (id: string) => body(api.POST("/api/v1/history/{id}/retry", { params: { path: { id } } })),
    onSuccess: () => toast.success(t("queue.toast.queued_again")),
    onSettled: () => client.invalidateQueries({ queryKey: ["queue"] }),
  });
  const removeError = removeJob.error ?? removeHistory.error ?? retry.error ?? setPaused.error ?? pauseJob.error;
  const finished = history.data?.slice(0, historyLimit) ?? [];
  const more = queued.length > offset + PAGE || (history.data?.length ?? 0) > historyLimit;
  const blank = offset === 0 && active.length === 0 && finished.length === 0 && !filtered;
  const canMarkSeen = !filtered && !history.isPlaceholderData && (history.data?.length ?? 0) > 0;
  // Check for hidden history when blank. On later pages, get the newest finish time across all pages.
  const anyHistory = useQuery({
    queryKey: ["history", { limit: 1 }],
    queryFn: () => body(api.GET("/api/v1/history", { params: { query: { limit: 1 } } })),
    enabled: history.data !== undefined && (blank || (canMarkSeen && historyOffset > 0)),
  });
  // Use the server's timestamps so a fast browser clock can't hide future imports.
  const newest = (historyOffset === 0 ? history.data : anyHistory.data)?.[0]?.created_at;
  const markSeenUnavailable = historyOffset > 0 && (anyHistory.isFetching || anyHistory.isError);
  const seenActive = !filtered && seenThrough !== undefined;
  const setSeen = (value: number | undefined) => {
    setSeenThrough(value);
    setOffset(0);
    return writeSeenThrough(value);
  };
  const markSeen = (at: number) => {
    // Another tab may already have marked newer imports.
    const before = readSeenThrough();
    const through = Math.max(at, before ?? at);
    if (!setSeen(through)) {
      toast.warning(t("queue.toast.finished_seen_not_saved"));
      return;
    }
    const mark = seenChanges;
    toast.success(t("queue.toast.marked_finished_seen"), {
      action: {
        label: t("queue.toast.undo"),
        // Only while nothing has changed the marker since, in this tab or another: a later
        // mark, even of the same imports, or Show all wins.
        // Writes storage only: the Queue on screen, maybe a newer one, follows SEEN_CHANGED.
        onClick: () => {
          if (seenChanges === mark) writeSeenThrough(before);
        },
      },
    });
  };
  // A selection belongs to the rows of one page and filter. An entry that left them, or that
  // turned from a queued job into a history entry, is not selected any more.
  const rows: Row[] = [
    ...active.map((job) => ({ id: job.id, kind: "queue" as const, state: job.status, name: job.name })),
    ...finished.map((job) => ({ id: job.id, kind: "history" as const, state: job.status, name: job.name })),
  ];
  const view = JSON.stringify([offset, term, status]);
  const [selection, setSelection] = useState<{ view: string; kinds: ReadonlyMap<string, Row["kind"]> }>({ view, kinds: new Map() });
  const kinds = selection.view === view ? selection.kinds : new Map<string, Row["kind"]>();
  const picked = rows.filter((row) => kinds.get(row.id) === row.kind);
  const selected = new Set(picked.map((row) => row.id));
  const select = (ids: ReadonlySet<string>) =>
    setSelection({ view, kinds: new Map(rows.filter((row) => ids.has(row.id)).map((row) => [row.id, row.kind])) });
  const toggle = (id: string, on: boolean) => {
    const next = new Set(selected);
    if (on) next.add(id);
    else next.delete(id);
    select(next);
  };
  const box = (id: string, name: string) => (
    <TableCell className="w-8">
      <Checkbox
        aria-label={t("queue.bulk.select_row", { name })}
        checked={selected.has(id)}
        onCheckedChange={(on) => toggle(id, on === true)}
      />
    </TableCell>
  );
  const clearFilters = () => {
    setSearch("");
    setStatus("any");
    setOffset(0);
  };

  return (
    <>
      <PageHeader
        title={t("queue.title")}
        description={t("queue.description")}
      >
        {queue.data && queue.data.length > 0 && (
          <span className="text-muted-foreground whitespace-nowrap tabular-nums">
            {t("queue.jobs_size", {
              count: queue.data.length,
              size: bytes(queue.data.reduce((sum, job) => sum + job.total_bytes, 0)),
            })}
          </span>
        )}
        {/* It is there from the start, so the header does not wrap and push the list down once the answer comes. */}
        {(paused.data || paused.isPending) && (
          <Button
            size="sm"
            variant="outline"
            disabled={!paused.data || setPaused.isPending}
            onClick={() => paused.data && setPaused.mutate(!paused.data.paused)}
          >
            {paused.data?.paused ? <Play /> : <Pause />}
            {paused.data?.paused ? t("queue.resume_queue") : t("queue.pause_queue")}
          </Button>
        )}
        <AddNzbs />
      </PageHeader>
      {paused.data?.paused && (
        <Alert className="mb-6">
          <TriangleAlert className="text-warning-text" />
          <AlertTitle>{t("queue.paused.title")}</AlertTitle>
          <AlertDescription>{t("queue.paused.description")}</AlertDescription>
        </Alert>
      )}
      {removeError && <Failure error={removeError} className="mb-6" />}
      {/* The table shows the error of its own reads. Without the others nobody knows whether something is held up. */}
      <ReadFailure query={[queue, history, arrs, paused].filter((read) => !read.data)} className="mb-6" />
      <ArrIssues instances={arrs.data?.instances ?? []} />
      <NotRefreshed query={[queue, history, arrs, paused, anyHistory]} className="mb-3" />
      {!queue.data || !history.data ? (
        !queue.error && !history.error && <Loading />
      ) : blank && !anyHistory.data ? (
        anyHistory.error ? null : <Loading />
      ) : blank && !anyHistory.isFetching && anyHistory.data?.length === 0 ? (
        <Empty title={t("queue.empty.title")}>{t("queue.empty.description")}</Empty>
      ) : (
        <>
          <div className="mb-3 flex flex-wrap items-center gap-2">
            <div className="relative min-w-40 flex-1 sm:max-w-80">
              <Search className="text-muted-foreground pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2" aria-hidden />
              <Input
                className="pl-8"
                placeholder={t("queue.search")}
                aria-label={t("queue.search")}
                value={search}
                onChange={(e) => {
                  setSearch(e.target.value);
                  setOffset(0);
                }}
              />
            </div>
            <Select
              value={status}
              onValueChange={(v) => {
                setStatus(v as typeof status);
                setOffset(0);
              }}
            >
              <SelectTrigger className="w-36" aria-label={t("queue.filter.label")}>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="any">{t("queue.filter.any")}</SelectItem>
                <SelectItem value="completed">{t("queue.status.completed")}</SelectItem>
                <SelectItem value="failed">{t("queue.status.failed")}</SelectItem>
              </SelectContent>
            </Select>
            {canMarkSeen && newest !== undefined && (seenThrough === undefined || newest > seenThrough) && (
              // InfoTip, not a hover tooltip: the explanation must open on tap and keyboard before the action runs.
              <span className="ml-auto inline-flex items-center gap-2">
                <InfoTip label={t("queue.action.mark_seen_about")}>{t("queue.action.mark_finished_seen_hint")}</InfoTip>
                <Button
                  variant="outline"
                  size="sm"
                  aria-disabled={markSeenUnavailable || undefined}
                  className="aria-disabled:opacity-50"
                  onClick={() => {
                    if (!markSeenUnavailable) markSeen(newest);
                  }}
                >
                  <CheckCheck aria-hidden />
                  {t("queue.action.mark_seen")}
                </Button>
              </span>
            )}
          </div>
          {seenActive && !blank && (
            <p className="text-muted-foreground mb-3 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs">
              <span>{t("queue.seen.hidden")}</span>
              <Button
                variant="link"
                size="sm"
                className="relative h-auto p-0 text-xs after:absolute after:-inset-x-2 after:-inset-y-1.5"
                onClick={() => setSeen(undefined)}
              >
                {t("queue.seen.show_all")}
              </Button>
            </p>
          )}
          <QueueBulk
            rows={picked}
            onClear={() => select(new Set())}
            offerRetryAll={status === "failed" || (status === "any" && finished.some((job) => job.status === "failed"))}
            failedQuery={{
              search: term || undefined,
              failed_max_age_ms: filtered ? undefined : DAY_MS,
              finished_after_ms: filtered ? undefined : seenThrough,
            }}
          />
          {blank ? (
            <div className="rounded-lg border border-dashed px-6 py-10 text-center">
              <p className="font-medium">{t("queue.quiet.no_new_imports")}</p>
              <p className="text-muted-foreground mt-1">{t("queue.quiet.hidden_finished")}</p>
              <div className="mt-4 flex flex-wrap justify-center gap-2">
                {seenThrough !== undefined && (
                  <Button variant="outline" size="sm" onClick={() => setSeen(undefined)}>
                    {t("queue.seen.show_all")}
                  </Button>
                )}
                {seenThrough !== undefined && (
                  <Button variant="outline" size="sm" onClick={() => setStatus("completed")}>
                    {t("queue.quiet.show_completed")}
                  </Button>
                )}
                <Button variant="outline" size="sm" onClick={() => setStatus("failed")}>
                  {t("queue.quiet.show_failed")}
                </Button>
              </div>
            </div>
          ) : offset === 0 && active.length === 0 && finished.length === 0 ? (
            <div className="rounded-lg border border-dashed px-6 py-10 text-center">
              <p className="font-medium">{t("common.no_results")}</p>
              <p className="text-muted-foreground mt-1">
                {term ? t("queue.no_results.search", { term }) : t("queue.no_results.status")}
              </p>
              <Button variant="outline" size="sm" className="mt-4" onClick={clearFilters}>
                {t("common.clear_filters")}
              </Button>
            </div>
          ) : (
            <>
              <Panel>
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead className="w-8">
                        <PageCheckbox
                          ids={rows.map((row) => row.id)}
                          selected={selected}
                          onChange={select}
                          label={t("queue.bulk.select_page")}
                        />
                      </TableHead>
                      <TableHead>{t("queue.column.name")}</TableHead>
                      <TableHead className="hidden w-32 md:table-cell">{t("queue.column.category")}</TableHead>
                      <TableHead className="hidden w-24 text-right sm:table-cell">{t("queue.column.size")}</TableHead>
                      <TableHead className="hidden sm:table-cell">{t("queue.column.status")}</TableHead>
                      <TableHead className="hidden w-24 text-right lg:table-cell">
                        <span className="inline-flex items-center gap-1">
                          {t("queue.column.took")}
                          <InfoTip label={t("queue.column.took_about")}>{t("queue.column.took_hint")}</InfoTip>
                        </span>
                      </TableHead>
                      <TableHead className="hidden w-28 sm:table-cell">{t("queue.column.time")}</TableHead>
                      <TableHead className="w-20">
                        <span className="sr-only">{t("common.actions")}</span>
                      </TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {active.map((job) => (
                      <TableRow key={job.id} data-state={selected.has(job.id) ? "selected" : undefined}>
                        {box(job.id, job.name)}
                        <Name name={job.name} status={<ActiveStatus job={job} />} meta={<Meta bytes={job.total_bytes} at={job.created_at} />} />
                        <TableCell className="text-muted-foreground hidden md:table-cell">{job.category}</TableCell>
                        <TableCell className="hidden text-right tabular-nums sm:table-cell">{bytes(job.total_bytes)}</TableCell>
                        <TableCell className="hidden sm:table-cell">
                          <ActiveStatus job={job} />
                        </TableCell>
                        <TableCell className="text-muted-foreground hidden text-right lg:table-cell">–</TableCell>
                        <TableCell className="text-muted-foreground hidden sm:table-cell" title={t("queue.added_at", { time: stamp(job.created_at) })}>
                          {ago(job.created_at)}
                        </TableCell>
                        <TableCell>
                          <RowActions
                            name={job.name}
                            actions={[
                              job.status !== "importing" && {
                                label: job.status === "paused" ? t("queue.action.resume") : t("queue.action.pause"),
                                icon: job.status === "paused" ? <Play /> : <Pause />,
                                disabled: pauseJob.isPending,
                                onSelect: () => pauseJob.mutate({ id: job.id, value: job.status !== "paused" }),
                              },
                              { label: t("queue.action.download_nzb"), icon: <Download />, href: `/api/v1/queue/${job.id}/nzb` },
                              {
                                label: t("queue.action.remove"),
                                icon: <Trash2 />,
                                onSelect: () => removeJob.mutate(job.id),
                                confirm: { title: t("queue.action.remove_queue_title"), message: job.name, confirm: t("queue.action.remove") },
                              },
                            ]}
                          />
                        </TableCell>
                      </TableRow>
                    ))}
                    {finished.map((job) => (
                      <TableRow key={job.id} data-state={selected.has(job.id) ? "selected" : undefined}>
                        {box(job.id, job.name)}
                        <Name
                          name={job.name}
                          href={job.status === "completed" && job.path ? `/explorer?${new URLSearchParams({ search: `${job.path}/` })}` : undefined}
                          reason={job.status === "failed" ? job.fail_message?.split("\n", 1)[0] : undefined}
                          status={<FinishedStatus job={job} onRetry={() => retry.mutate(job.id)} />}
                          meta={<Meta bytes={job.total_bytes} at={job.created_at} finished />}
                        />
                        <TableCell className="text-muted-foreground hidden md:table-cell">{job.category}</TableCell>
                        <TableCell className="hidden text-right tabular-nums sm:table-cell">{bytes(job.total_bytes)}</TableCell>
                        <TableCell className="hidden sm:table-cell">
                          <FinishedStatus job={job} onRetry={() => retry.mutate(job.id)} />
                        </TableCell>
                        <TableCell className="text-muted-foreground hidden text-right tabular-nums lg:table-cell">
                          {job.download_seconds > 0 ? duration(job.download_seconds) : "–"}
                        </TableCell>
                        <TableCell className="text-muted-foreground hidden sm:table-cell" title={t("queue.finished_at", { time: stamp(job.created_at) })}>
                          {ago(job.created_at)}
                        </TableCell>
                        <TableCell>
                          <RowActions
                            name={job.name}
                            actions={[
                              job.status === "failed" && {
                                label: t("queue.retry"),
                                icon: <RotateCcw />,
                                disabled: retry.isPending,
                                onSelect: () => retry.mutate(job.id),
                              },
                              { label: t("queue.action.download_nzb"), icon: <Download />, href: `/api/v1/history/${job.id}/nzb` },
                              {
                                label: t("queue.action.remove"),
                                icon: <Trash2 />,
                                onSelect: () => removeHistory.mutate(job.id),
                                confirm: {
                                  title: t("queue.action.remove_history_title"),
                                  message: t("queue.action.remove_history_message"),
                                  confirm: t("queue.action.remove"),
                                },
                              },
                            ]}
                          />
                        </TableCell>
                      </TableRow>
                    ))}
                  </TableBody>
                </Table>
              </Panel>
              <Pager offset={offset} more={more} onChange={setOffset} />
            </>
          )}
        </>
      )}
      <PendingForwardDeletes />
      <Plays />
    </>
  );
}
