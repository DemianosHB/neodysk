import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ChevronDown, Pause, ShieldAlert, Trash2 } from "lucide-react";
import { useId, useState } from "react";
import { toast } from "sonner";
import { clearWatchdogEntries, getWatchdogEntries, type WatchdogEntry } from "../api/fork";
import { useTranslation } from "react-i18next";
import type { MessageKey } from "../i18n";
import { ago, bytes, millis } from "../format";
import { type ClickGroup, entryDetails, entryKey, groupAttempts, onlyFailures, providerName, refreshOptions } from "../lib/watchdog";
import { cn } from "@/lib/utils";
import { ConfirmButton, Failure, IconButton, Loading, NotRefreshed, Panel, ReleaseName, Status, type Tone } from "../ui";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";
import { Toggle } from "@/components/ui/toggle";

const POLL_MS = 5000;

/** Every outcome the server reports, as one whole message. */
const outcomeLabels: Record<string, MessageKey> = {
  PreVerifyAvailable: "watchdog.outcome.pre_verify_available",
  QueueCompleted: "watchdog.outcome.queue_completed",
  Streamed: "watchdog.outcome.streamed",
  PreVerifyDead: "watchdog.outcome.pre_verify_dead",
  QueueFailed: "watchdog.outcome.queue_failed",
  EnqueueFailed: "watchdog.outcome.enqueue_failed",
  PreVerifyTimeout: "watchdog.outcome.pre_verify_timeout",
  BudgetTimeout: "watchdog.outcome.budget_timeout",
  Cancelled: "watchdog.outcome.cancelled",
  ExcludedByPattern: "watchdog.outcome.excluded_by_pattern",
  LinkRefused: "watchdog.outcome.link_refused",
};

const outcomeTone: Record<string, Tone> = {
  PreVerifyAvailable: "success",
  QueueCompleted: "success",
  Streamed: "success",
  PreVerifyDead: "destructive",
  QueueFailed: "destructive",
  EnqueueFailed: "destructive",
  PreVerifyTimeout: "warning",
  BudgetTimeout: "warning",
  Cancelled: "muted",
  ExcludedByPattern: "muted",
  LinkRefused: "warning",
};

export function Watchdog() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [limit, setLimit] = useState("200");
  const [failuresOnly, setFailuresOnly] = useState(false);
  const [paused, setPaused] = useState(false);
  const query = useQuery({
    queryKey: ["watchdog", limit],
    queryFn: () => getWatchdogEntries(Number(limit)),
    placeholderData: keepPreviousData,
    ...refreshOptions(paused, POLL_MS),
  });
  const clear = useMutation({
    mutationFn: () => clearWatchdogEntries(),
    onSuccess: (r) => {
      toast.success(t("watchdog.toast.cleared", { count: r.deleted }));
      void client.invalidateQueries({ queryKey: ["watchdog"] });
    },
    onError: (e) => toast.error((e as Error).message),
  });

  if (!query.data) return query.error ? <Failure error={query.error} /> : <Loading />;
  const entries = query.data.entries;
  const all = groupAttempts(entries);
  const groups = failuresOnly ? onlyFailures(all) : all;
  const shown = groups.reduce((sum, g) => sum + g.attempts.length, 0);

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2">
        <h1 className="text-xl font-semibold">{t("watchdog.title")}</h1>
        <span className="text-muted-foreground text-sm tabular-nums">{t("watchdog.shown", { count: shown })}</span>
        <div className="ml-auto flex flex-wrap items-center gap-2">
          <Label htmlFor="wd-limit" className="text-muted-foreground text-sm">
            {t("watchdog.limit")}
          </Label>
          <Select value={limit} onValueChange={setLimit}>
            <SelectTrigger id="wd-limit" className="w-24">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {["50", "200", "500"].map((n) => (
                <SelectItem key={n} value={n}>
                  {n}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          <ConfirmButton
            label={t("watchdog.clear_all")}
            icon={<Trash2 />}
            title={t("watchdog.clear_title")}
            message={t("watchdog.clear_message", { count: entries.length })}
            confirm={t("watchdog.clear")}
            variant="outline"
            disabled={clear.isPending || entries.length === 0}
            onConfirm={() => clear.mutate()}
          />
        </div>
      </div>
      <div className="flex flex-wrap items-center gap-x-4 gap-y-2">
        <div className="flex items-center gap-2">
          <Switch id="wd-failures" checked={failuresOnly} onCheckedChange={setFailuresOnly} />
          <Label htmlFor="wd-failures">{t("watchdog.only_failures")}</Label>
        </div>
        <div className="flex items-center gap-2">
          {/* One label, and the pressed state says whether refresh is paused; the status text says it too. */}
          <Toggle
            variant="outline"
            size="sm"
            pressed={paused}
            onPressedChange={(next) => {
              setPaused(next);
              if (!next) void query.refetch();
            }}
          >
            <Pause aria-hidden />
            {t("watchdog.pause")}
          </Toggle>
          <span role="status" className="text-muted-foreground text-xs">
            {paused ? t("watchdog.refresh_paused") : t("watchdog.refresh_live")}
          </span>
        </div>
      </div>
      <Legend />
      <NotRefreshed query={query} />
      <Panel>
        {/* Below xl: one card list per click, every fact wraps; the table, from xl, shows every column. */}
        <ul className="divide-y xl:hidden">
          {groups.map((g) => (
            <li key={g.key}>
              <GroupHeader group={g} className="px-3 py-2.5" />
              <ol className="divide-y border-t">
                {g.attempts.map((e, i) => (
                  <AttemptCard key={entryKey(e)} entry={e} position={i + 1} />
                ))}
              </ol>
            </li>
          ))}
          {groups.length === 0 && (
            <li className="text-muted-foreground px-3 py-6 text-center text-sm">
              {entries.length > 0 ? t("watchdog.no_failures") : t("watchdog.empty")}
            </li>
          )}
        </ul>
        <div className="hidden xl:block">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{t("watchdog.column.attempt")}</TableHead>
                <TableHead>{t("watchdog.column.when")}</TableHead>
                <TableHead>{t("watchdog.column.outcome")}</TableHead>
                <TableHead>{t("watchdog.column.candidate")}</TableHead>
                <TableHead>{t("watchdog.column.indexer")}</TableHead>
                <TableHead className="text-right">{t("watchdog.column.size")}</TableHead>
                <TableHead className="text-right">{t("watchdog.column.took")}</TableHead>
                <TableHead>{t("watchdog.column.provider")}</TableHead>
                <TableHead>
                  <span className="sr-only">{t("watchdog.details")}</span>
                </TableHead>
              </TableRow>
            </TableHeader>
            {groups.map((g) => (
              <TableBody key={g.key}>
                <TableRow className="bg-muted/50 hover:bg-muted/50">
                  <TableCell colSpan={COLUMNS} className="whitespace-normal">
                    <GroupHeader group={g} />
                  </TableCell>
                </TableRow>
                {g.attempts.map((e, i) => (
                  <AttemptRow key={entryKey(e)} entry={e} position={i + 1} />
                ))}
              </TableBody>
            ))}
            {groups.length === 0 && (
              <TableBody>
                <TableRow>
                  <TableCell colSpan={COLUMNS} className="text-muted-foreground py-6 text-center">
                    {entries.length > 0 ? t("watchdog.no_failures") : t("watchdog.empty")}
                  </TableCell>
                </TableRow>
              </TableBody>
            )}
          </Table>
        </div>
      </Panel>
      <p className="text-muted-foreground text-xs">{t("watchdog.hint")}</p>
    </div>
  );
}

const COLUMNS = 9;

/** What the three words mean, above the list. Winner claims no more than the server records. */
function Legend() {
  const { t } = useTranslation();
  return (
    <dl className="text-muted-foreground grid gap-x-3 gap-y-1 text-xs sm:grid-cols-[max-content_minmax(0,1fr)]">
      <dt className="text-foreground font-medium">{t("watchdog.column.requested")}</dt>
      <dd>{t("watchdog.legend.requested")}</dd>
      <dt className="text-foreground font-medium">{t("watchdog.column.candidate")}</dt>
      <dd>{t("watchdog.legend.candidate")}</dd>
      <dt className="text-foreground font-medium">{t("watchdog.legend.term_winner")}</dt>
      <dd>{t("watchdog.legend.winner")}</dd>
    </dl>
  );
}

/** One click: the release that was requested, whether a winner was selected, and how many attempts failed. */
function GroupHeader({ group: g, className }: { group: ClickGroup; className?: string }) {
  const { t } = useTranslation();
  return (
    <div className={cn("bg-muted/50 flex min-w-0 flex-col gap-1", className)}>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <Status tone={g.winner ? "success" : "muted"} compact>
          {g.winner ? t("watchdog.group.winner") : t("watchdog.group.no_winner")}
        </Status>
        <span className="text-muted-foreground text-xs">
          {t("watchdog.group.summary", { count: g.attempts.length, failed: g.failed })}
        </span>
        <span className="text-muted-foreground ml-auto text-xs whitespace-nowrap">{ago(g.startedAtUnix * 1000)}</span>
      </div>
      <div className="text-sm">
        <span className="text-muted-foreground text-xs">{t("watchdog.column.requested")}</span>
        <div className="break-all">
          <ReleaseName name={g.requestedTitle} />
        </div>
      </div>
    </div>
  );
}

function OutcomeStatus({ entry: e }: { entry: WatchdogEntry }) {
  const { t } = useTranslation();
  const outcome = outcomeLabels[e.outcome];
  return (
    <Status tone={outcomeTone[e.outcome] ?? "muted"} compact>
      {outcome ? t(outcome) : <span lang="en">{e.outcome}</span>}
    </Status>
  );
}

function Winner() {
  const { t } = useTranslation();
  return <span className="text-success ml-1.5 text-xs font-medium whitespace-nowrap">{t("watchdog.winner")}</span>;
}

/** The failure reason as the server wrote it: English, whole, wrapping. */
function FailReason({ reason, className }: { reason: string; className?: string }) {
  return (
    <p lang="en" className={cn("text-destructive text-xs break-words whitespace-normal", className)}>
      {reason}
    </p>
  );
}

/** The button that opens an attempt's details; the state is announced through `aria-expanded`. */
function DetailsToggle({
  open,
  controls,
  onToggle,
  iconOnly = false,
}: {
  open: boolean;
  controls: string;
  onToggle: () => void;
  iconOnly?: boolean;
}) {
  const { t } = useTranslation();
  const icon = <ChevronDown className={cn("transition-transform", open && "rotate-180")} aria-hidden />;
  if (iconOnly) {
    return (
      <IconButton label={t("watchdog.details")} aria-expanded={open} aria-controls={controls} onClick={onToggle}>
        {icon}
      </IconButton>
    );
  }
  return (
    <Button type="button" variant="ghost" size="sm" aria-expanded={open} aria-controls={controls} onClick={onToggle}>
      {icon}
      {t("watchdog.details")}
    </Button>
  );
}

/** Every fact of one attempt, whole: release names break anywhere, server text stays English. */
function DetailList({ entry, inline = false }: { entry: WatchdogEntry; inline?: boolean }) {
  const { t } = useTranslation();
  return (
    <dl className="grid gap-x-4 gap-y-1 text-xs sm:grid-cols-[max-content_minmax(0,1fr)]">
      {entryDetails(entry, t, inline).map((d) => (
        <div key={d.id} className="contents">
          <dt className="text-muted-foreground">{d.label}</dt>
          <dd
            className={cn(
              "min-w-0 whitespace-normal",
              d.kind === "release" && "break-all",
              d.kind === "reason" && "text-destructive break-words",
              d.kind === "mono" && "font-mono break-all",
            )}
            lang={d.kind === "reason" ? "en" : undefined}
          >
            {d.id === "attempted" ? <time dateTime={new Date(entry.attemptedAtUnix * 1000).toISOString()}>{d.value}</time> : d.value}
          </dd>
        </div>
      ))}
    </dl>
  );
}

/** An attempt on a phone: its number, outcome and time, the candidate, the reason and the secondary facts. */
function AttemptCard({ entry: e, position }: { entry: WatchdogEntry; position: number }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const details = useId();
  const provider = providerName(e);
  return (
    <li className="flex min-w-0 flex-col gap-1.5 px-3 py-2.5">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span className="text-muted-foreground text-xs">{t("watchdog.attempt", { position })}</span>
        <OutcomeStatus entry={e} />
        <span className="text-muted-foreground ml-auto text-xs whitespace-nowrap">{ago(e.attemptedAtUnix * 1000)}</span>
      </div>
      <dl className="text-sm">
        <dt className="text-muted-foreground text-xs">{t("watchdog.column.candidate")}</dt>
        <dd className="break-all">
          <ReleaseName name={e.candidateTitle} />
          {e.isWinner && <Winner />}
        </dd>
      </dl>
      {e.failReason && <FailReason reason={e.failReason} />}
      <dl className="flex flex-wrap gap-x-3 gap-y-0.5 text-xs">
        {e.indexerName && (
          <div className="flex min-w-0 gap-1">
            <dt className="text-muted-foreground">{t("watchdog.column.indexer")}</dt>
            <dd className="break-all">{e.indexerName}</dd>
          </div>
        )}
        <div className="flex gap-1">
          <dt className="text-muted-foreground">{t("watchdog.column.size")}</dt>
          <dd className="tabular-nums">{bytes(e.size)}</dd>
        </div>
        <div className="flex gap-1">
          <dt className="text-muted-foreground">{t("watchdog.column.took")}</dt>
          <dd className="tabular-nums">{millis(e.durationMs)}</dd>
        </div>
        {provider && (
          <div className="flex min-w-0 gap-1">
            <dt className="text-muted-foreground">{t("watchdog.column.provider")}</dt>
            <dd className="break-all">{provider}</dd>
          </div>
        )}
      </dl>
      <div className="-ml-2.5">
        <DetailsToggle open={open} controls={details} onToggle={() => setOpen((o) => !o)} />
      </div>
      <div id={details} hidden={!open} className="bg-muted/50 rounded-md px-3 py-2">
        <DetailList entry={e} inline />
      </div>
    </li>
  );
}

/** A truncated title that keeps its winner mark in view. */
function TitleCell({ title, winner }: { title: string; winner: boolean }) {
  return (
    <div className="flex min-w-0 items-baseline">
      <span className="truncate">{title}</span>
      {winner && <Winner />}
    </div>
  );
}

function AttemptRow({ entry: e, position }: { entry: WatchdogEntry; position: number }) {
  const [open, setOpen] = useState(false);
  const details = useId();
  return (
    <>
      <TableRow>
        <TableCell className="text-muted-foreground tabular-nums">{position}</TableCell>
        <TableCell className="text-xs whitespace-nowrap">{ago(e.attemptedAtUnix * 1000)}</TableCell>
        <TableCell>
          <OutcomeStatus entry={e} />
          {e.failReason && <FailReason reason={e.failReason} className="mt-0.5 w-56" />}
        </TableCell>
        {/* max-w-0 with a share of the width: the title takes what is left; Details has it whole. */}
        <TableCell className="w-2/5 max-w-0">
          <TitleCell title={e.candidateTitle} winner={e.isWinner} />
        </TableCell>
        <TableCell>{e.indexerName}</TableCell>
        <TableCell className="text-right tabular-nums">{bytes(e.size)}</TableCell>
        <TableCell className="text-right tabular-nums">{millis(e.durationMs)}</TableCell>
        <TableCell className="max-w-32 truncate">{providerName(e) ?? "–"}</TableCell>
        <TableCell className="text-right">
          <DetailsToggle open={open} controls={details} onToggle={() => setOpen((o) => !o)} iconOnly />
        </TableCell>
      </TableRow>
      <TableRow id={details} hidden={!open} className="bg-muted/50 hover:bg-muted/50">
        <TableCell colSpan={COLUMNS} className="whitespace-normal">
          <DetailList entry={e} />
        </TableCell>
      </TableRow>
    </>
  );
}

export { ShieldAlert as WatchdogIcon };
