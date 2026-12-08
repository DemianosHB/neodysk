import { keepPreviousData, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { ShieldAlert, Trash2 } from "lucide-react";
import { useState } from "react";
import { toast } from "sonner";
import { clearWatchdogEntries, getWatchdogEntries, type WatchdogEntry } from "../api/fork";
import { useTranslation } from "react-i18next";
import type { MessageKey } from "../i18n";
import { ago, bytes, millis, stamp } from "../format";
import { ConfirmButton, Failure, Loading, Panel, Status, type Tone } from "../ui";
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
        <div className="ml-auto flex items-center gap-2">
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
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead className="w-36">{t("watchdog.column.when")}</TableHead>
              <TableHead>{t("watchdog.column.outcome")}</TableHead>
              <TableHead>{t("watchdog.column.requested")}</TableHead>
              <TableHead className="hidden md:table-cell">{t("watchdog.column.candidate")}</TableHead>
              <TableHead className="hidden sm:table-cell">{t("watchdog.column.indexer")}</TableHead>
              <TableHead className="hidden lg:table-cell tabular-nums">{t("watchdog.column.size")}</TableHead>
              <TableHead className="hidden lg:table-cell tabular-nums">{t("watchdog.column.took")}</TableHead>
              <TableHead className="hidden xl:table-cell">{t("watchdog.column.provider")}</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {entries.map((e) => (
              <EntryRow key={`${e.clickId}-${e.candidateTitle}-${e.attemptedAtUnix}`} entry={e} />
            ))}
            {entries.length === 0 && (
              <TableRow>
                <TableCell colSpan={8} className="text-muted-foreground py-6 text-center">
                  {t("watchdog.empty")}
                </TableCell>
              </TableRow>
            )}
          </TableBody>
        </Table>
      </Panel>
      <p className="text-muted-foreground text-xs">
        {t("watchdog.hint")}
      </p>
    </div>
  );
}

function EntryRow({ entry: e }: { entry: WatchdogEntry }) {
  const { t } = useTranslation();
  const outcome = outcomeLabels[e.outcome];
  return (
    <TableRow>
      <TableCell className="text-xs whitespace-nowrap" title={stamp(e.attemptedAtUnix * 1000)}>
        {ago(e.attemptedAtUnix * 1000)}
      </TableCell>
      <TableCell>
        <Status tone={outcomeTone[e.outcome] ?? "muted"} compact>
          {outcome ? t(outcome) : <span lang="en">{e.outcome}</span>}
        </Status>
        {e.failReason && (
          <div className="text-destructive mt-0.5 max-w-56 truncate text-xs" title={e.failReason}>
            <span lang="en">{e.failReason}</span>
          </div>
        )}
      </TableCell>
      <TableCell className="max-w-56 truncate" title={e.requestedTitle}>
        {e.requestedTitle}
        {e.isWinner && (
          <span className="text-success ml-1.5 text-xs font-medium">{t("watchdog.winner")}</span>
        )}
      </TableCell>
      <TableCell className="hidden max-w-56 truncate md:table-cell" title={e.candidateTitle}>
        {e.candidateTitle}
      </TableCell>
      <TableCell className="hidden sm:table-cell">{e.indexerName}</TableCell>
      <TableCell className="hidden lg:table-cell tabular-nums">{bytes(e.size)}</TableCell>
      <TableCell className="hidden lg:table-cell tabular-nums">{millis(e.durationMs)}</TableCell>
      <TableCell className="hidden max-w-40 truncate xl:table-cell" title={e.providerHost ?? undefined}>
        {e.providerNickname ?? e.providerHost ?? "—"}
      </TableCell>
    </TableRow>
  );
}

export { ShieldAlert as WatchdogIcon, Button as _WatchdogButton };
