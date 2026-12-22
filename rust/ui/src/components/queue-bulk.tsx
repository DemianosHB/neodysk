import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Loader2, Pause, Play, RotateCcw, Trash2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import { ConfirmDialog, SelectionBar } from "../ui";
import { Button } from "@/components/ui/button";

type Action = Schemas["QueueAction"] | "remove_history";

/** A row the list shows. `state` is the job's or the history entry's status. */
export type Row = { id: string; kind: "queue" | "history"; state: string; name: string };

/** The most ids one request takes, and the most history rows one request returns. */
const BATCH = 1000;
const HISTORY_MAX = 10_000;

type Run = { action: Action; rows: Row[] }[];

/**
 * Actions on the rows the user selected, and "Retry all failed" for the whole filter.
 * `rows` are the selected rows only; each action takes those it applies to and says how many.
 */
export function QueueBulk({
  rows,
  onClear,
  offerRetryAll,
  failedQuery,
}: {
  rows: Row[];
  onClear: () => void;
  offerRetryAll: boolean;
  failedQuery: { search?: string; failed_max_age_ms?: number; finished_after_ms?: number };
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [removing, setRemoving] = useState<Row[] | null>(null);
  const [retrying, setRetrying] = useState<Row[] | null>(null);
  const run = useMutation({
    mutationFn: async (steps: Run) => {
      const done = new Map<Action, number>();
      const failed: { name: string; error: string }[] = [];
      for (const { action, rows } of steps) {
        const names = new Map(rows.map((r) => [r.id, r.name]));
        for (let at = 0; at < rows.length; at += BATCH) {
          const ids = rows.slice(at, at + BATCH).map((r) => r.id);
          const result = await body(
            action === "remove_history"
              ? api.POST("/api/v1/history/remove", { body: { ids } })
              : api.POST("/api/v1/queue/actions", { body: { action, ids } }),
          );
          done.set(action, (done.get(action) ?? 0) + result.applied);
          failed.push(...result.failed.map((f) => ({ name: names.get(f.id) ?? f.id, error: f.error })));
        }
      }
      return { done, failed };
    },
    onSuccess: ({ done, failed }) => {
      const count = (...actions: Action[]) => actions.reduce((n, a) => n + (done.get(a) ?? 0), 0);
      if (count("retry") > 0) toast.success(t("queue.bulk.retried", { count: count("retry") }));
      if (count("pause") > 0) toast.success(t("queue.bulk.paused", { count: count("pause") }));
      if (count("resume") > 0) toast.success(t("queue.bulk.resumed", { count: count("resume") }));
      if (count("remove_queued", "remove_history") > 0)
        toast.success(t("queue.bulk.removed", { count: count("remove_queued", "remove_history") }));
      if (failed.length > 0)
        toast.error(t("queue.bulk.failed", { count: failed.length }), {
          description: (
            <ul>
              {failed.slice(0, 3).map((f, i) => (
                <li key={i} className="break-all">
                  {f.name}: <span lang="en">{f.error}</span>
                </li>
              ))}
            </ul>
          ),
        });
    },
    onError: (error) => toast.error(error.message),
    onSettled: () => {
      onClear();
      return Promise.all([
        client.invalidateQueries({ queryKey: ["queue"] }),
        client.invalidateQueries({ queryKey: ["history"] }),
      ]);
    },
  });
  // Fetched on the click, so the count in the question is the count that runs.
  const findFailed = useMutation({
    mutationFn: async () => {
      const list = await body(
        api.GET("/api/v1/history", { params: { query: { ...failedQuery, status: "failed", limit: HISTORY_MAX } } }),
      );
      return list.map((job): Row => ({ id: job.id, kind: "history", state: job.status, name: job.name }));
    },
    onSuccess: (found) => {
      if (found.length > 0) setRetrying(found);
      else toast.info(t("queue.bulk.none_failed"));
    },
    onError: (error) => toast.error(error.message),
  });

  const retryable = rows.filter((r) => r.kind === "history" && r.state === "failed");
  const pausable = rows.filter((r) => r.kind === "queue" && r.state !== "paused" && r.state !== "importing");
  const resumable = rows.filter((r) => r.kind === "queue" && r.state === "paused");
  const action = (name: Action, list: Row[]) => run.mutate([{ action: name, rows: list }]);
  const remove = (list: Row[]) =>
    run.mutate([
      { action: "remove_queued", rows: list.filter((r) => r.kind === "queue") },
      { action: "remove_history", rows: list.filter((r) => r.kind === "history") },
    ]);
  const queued = removing?.filter((r) => r.kind === "queue").length ?? 0;
  const finished = (removing?.length ?? 0) - queued;

  return (
    <>
      {(rows.length > 0 || offerRetryAll) && (
        <SelectionBar
          selected={rows.length}
          total={rows.length}
          pageSelected={false}
          onSelectAll={() => {}}
          onClear={onClear}
          idle={null}
        >
          {offerRetryAll && rows.length === 0 && (
            <Button variant="outline" size="sm" disabled={run.isPending || findFailed.isPending} onClick={() => findFailed.mutate()}>
              {findFailed.isPending || run.isPending ? <Loader2 className="animate-spin" /> : <RotateCcw />}
              {t("queue.bulk.retry_all")}
            </Button>
          )}
          {retryable.length > 0 && (
            <Button variant="outline" size="sm" disabled={run.isPending} onClick={() => action("retry", retryable)}>
              <RotateCcw />
              {t("queue.bulk.retry", { count: retryable.length })}
            </Button>
          )}
          {pausable.length > 0 && (
            <Button variant="outline" size="sm" disabled={run.isPending} onClick={() => action("pause", pausable)}>
              <Pause />
              {t("queue.bulk.pause", { count: pausable.length })}
            </Button>
          )}
          {resumable.length > 0 && (
            <Button variant="outline" size="sm" disabled={run.isPending} onClick={() => action("resume", resumable)}>
              <Play />
              {t("queue.bulk.resume", { count: resumable.length })}
            </Button>
          )}
          {rows.length > 0 && (
            <Button variant="outline" size="sm" disabled={run.isPending} onClick={() => setRemoving(rows)}>
              <Trash2 />
              {t("queue.bulk.remove", { count: rows.length })}
            </Button>
          )}
        </SelectionBar>
      )}
      <ConfirmDialog
        open={removing !== null}
        onOpenChange={(open) => !open && setRemoving(null)}
        title={t("queue.bulk.remove_title", { count: removing?.length ?? 0 })}
        message={
          <>
            {queued > 0 && <span className="block">{t("queue.bulk.remove_queued_message", { count: queued })}</span>}
            {finished > 0 && <span className="block">{t("queue.bulk.remove_history_message", { count: finished })}</span>}
          </>
        }
        confirm={t("queue.action.remove")}
        onConfirm={() => removing && remove(removing)}
      />
      <ConfirmDialog
        open={retrying !== null}
        onOpenChange={(open) => !open && setRetrying(null)}
        title={t("queue.bulk.retry_all_title", { count: retrying?.length ?? 0 })}
        message={t("queue.bulk.retry_all_message")}
        confirm={t("queue.retry")}
        variant="default"
        onConfirm={() => retrying && action("retry", retrying)}
      />
    </>
  );
}
