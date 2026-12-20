import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ChevronDown, ShieldAlert, Trash2 } from "lucide-react";
import { useId, useState } from "react";
import { toast } from "sonner";
import { clearWatchdogEntries, getWatchdogEntries, type WatchdogEntry } from "../api/fork";
import { useTranslation } from "react-i18next";
import type { MessageKey } from "../i18n";
import { ago, bytes, millis } from "../format";
import { candidateDiffers, entryDetails, entryKey, providerName } from "../lib/watchdog";
import { cn } from "@/lib/utils";
import { ConfirmButton, Failure, IconButton, Loading, Panel, ReleaseName, Status, type Tone } from "../ui";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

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
};

export function Watchdog() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [limit, setLimit] = useState("200");
  const query = useQuery({
    queryKey: ["watchdog", limit],
    queryFn: () => getWatchdogEntries(Number(limit)),
    placeholderData: keepPreviousData,
    refetchInterval: POLL_MS,
  });
  const clear = useMutation({
    mutationFn: () => clearWatchdogEntries(),
    onSuccess: (r) => {
      toast.success(t("watchdog.toast.cleared", { count: r.deleted }));
      void client.invalidateQueries({ queryKey: ["watchdog"] });
    },
    onError: (e) => toast.error((e as Error).message),
  });

  if (query.isPending) return <Loading />;
  if (query.isError) return <Failure error={query.error as Error} />;
  const entries = query.data.entries;

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-center gap-2">
        <h1 className="text-xl font-semibold">{t("watchdog.title")}</h1>
        <span className="text-muted-foreground text-sm tabular-nums">
          {t("watchdog.shown", { count: entries.length })}
        </span>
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
      <Panel>
        {/* Below xl: one card per attempt, every fact wraps; the table, from xl, shows every column. */}
        <ul className="divide-y xl:hidden">
          {entries.map((e) => (
            <EntryCard key={entryKey(e)} entry={e} />
          ))}
          {entries.length === 0 && <li className="text-muted-foreground px-3 py-6 text-center text-sm">{t("watchdog.empty")}</li>}
        </ul>
        <div className="hidden xl:block">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{t("watchdog.column.when")}</TableHead>
                <TableHead>{t("watchdog.column.outcome")}</TableHead>
                <TableHead>{t("watchdog.column.requested")}</TableHead>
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
            <TableBody>
              {entries.map((e) => (
                <EntryRow key={entryKey(e)} entry={e} />
              ))}
              {entries.length === 0 && (
                <TableRow>
                  <TableCell colSpan={COLUMNS} className="text-muted-foreground py-6 text-center">
                    {t("watchdog.empty")}
                  </TableCell>
                </TableRow>
              )}
            </TableBody>
          </Table>
        </div>
      </Panel>
      <p className="text-muted-foreground text-xs">
        {t("watchdog.hint")}
      </p>
    </div>
  );
}

const COLUMNS = 9;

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

function EntryCard({ entry: e }: { entry: WatchdogEntry }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const details = useId();
  const differs = candidateDiffers(e);
  const provider = providerName(e);
  return (
    <li className="flex min-w-0 flex-col gap-1.5 px-3 py-2.5">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <OutcomeStatus entry={e} />
        <span className="text-muted-foreground ml-auto text-xs whitespace-nowrap">{ago(e.attemptedAtUnix * 1000)}</span>
      </div>
      <dl className="grid gap-y-1 text-sm">
        <div>
          <dt className="text-muted-foreground text-xs">{t("watchdog.column.requested")}</dt>
          <dd className="break-all">
            <ReleaseName name={e.requestedTitle} />
            {e.isWinner && !differs && <Winner />}
          </dd>
        </div>
        {differs && (
          <div>
            <dt className="text-muted-foreground text-xs">{t("watchdog.column.candidate")}</dt>
            <dd className="break-all">
              <ReleaseName name={e.candidateTitle} />
              {e.isWinner && <Winner />}
            </dd>
          </div>
        )}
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

function EntryRow({ entry: e }: { entry: WatchdogEntry }) {
  const [open, setOpen] = useState(false);
  const details = useId();
  const differs = candidateDiffers(e);
  return (
    <>
      <TableRow>
        <TableCell className="text-xs whitespace-nowrap">{ago(e.attemptedAtUnix * 1000)}</TableCell>
        <TableCell>
          <OutcomeStatus entry={e} />
          {e.failReason && <FailReason reason={e.failReason} className="mt-0.5 w-56" />}
        </TableCell>
        {/* max-w-0 with a share of the width: the titles take what is left; Details has them whole. */}
        <TableCell className="w-1/4 max-w-0">
          <TitleCell title={e.requestedTitle} winner={e.isWinner && !differs} />
        </TableCell>
        <TableCell className="w-1/4 max-w-0">
          {differs ? <TitleCell title={e.candidateTitle} winner={e.isWinner} /> : <span className="text-muted-foreground">–</span>}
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
