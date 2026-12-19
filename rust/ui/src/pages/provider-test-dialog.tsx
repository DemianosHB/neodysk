import { useEffect, useRef } from "react";
import { useTranslation } from "react-i18next";
import type { MessageKey } from "../i18n";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2, TriangleAlert } from "lucide-react";
import { api, body, type Schemas } from "../api/client";
import { bytes, fixed, mbps, num, seconds } from "../format";
import { useSaveSettings, useSettings } from "../settings";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Failure, Status, type Tone } from "../ui";

type Job = Schemas["Job"];
type Run = Schemas["Run"];
type Sample = Schemas["Sample"];

const KEY = ["provider-tests"];

export function useProviderTests() {
  return useQuery({
    queryKey: KEY,
    queryFn: () => body(api.GET("/api/v1/provider-tests")),
    refetchInterval: (query) => (query.state.data?.job?.state === "running" ? 1000 : false),
  });
}

/** A speed test or connection tune of one provider, or auto-tune of every enabled one when `id` is null; `view` shows the running test. */
export type TestTarget = { id: string | null; name?: string; kind?: "speed" | "tune"; view?: boolean };

/** Starts the test `target` describes: a speed test or connection tune of one provider, or auto-tune of every enabled one when `id` is null. */
function useStartTest() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (target: TestTarget) =>
      body(
        target.kind === "tune"
          ? target.id === null
            ? api.POST("/api/v1/providers/tune-pipeline")
            : api.POST("/api/v1/providers/{id}/tune-connections", { params: { path: { id: target.id } } })
          : api.POST("/api/v1/providers/{id}/speed-test", { params: { path: { id: target.id ?? "" } } }),
      ),
    onSuccess: () => client.invalidateQueries({ queryKey: KEY }),
  });
}

const stateTones: Record<Run["state"], Tone> = {
  pending: "muted",
  running: "primary",
  done: "success",
  failed: "destructive",
  cancelled: "warning",
};

const stateLabels: Record<Run["state"], MessageKey> = {
  pending: "providers.test.state.pending",
  running: "providers.test.state.running",
  done: "providers.test.state.done",
  failed: "providers.test.state.failed",
  cancelled: "providers.test.state.cancelled",
};

/**
 * Explains a provider test, starts it, then shows progress and results. Closing it only hides a running test:
 * the page header's "Test running" button opens it again, and Stop is the one way to end it early.
 */
export function ProviderTestDialog({ target, onClose }: { target: TestTarget | null; onClose: () => void }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const tests = useProviderTests();
  const start = useStartTest();
  const cancel = useMutation({
    mutationFn: () => body(api.DELETE("/api/v1/provider-tests")),
    onSuccess: () => client.invalidateQueries({ queryKey: KEY }),
  });
  const ready = target !== null && !target.view && !start.isSuccess;
  const job = ready ? null : (tests.data?.job ?? null);
  const running = job?.state === "running";
  const tune = ready ? target.kind === "tune" || target.id === null : job?.kind === "tune";

  // Saved depths change the settings; refresh them once the job ends.
  const wasRunning = useRef(false);
  useEffect(() => {
    if (wasRunning.current && !running) void client.invalidateQueries({ queryKey: ["settings"] });
    wasRunning.current = running;
  }, [running, client]);

  const close = () => {
    start.reset();
    onClose();
  };

  return (
    <Dialog open={target !== null} onOpenChange={(next) => !next && close()}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>
            {tune
              ? target?.id
                ? t("providers.test.title_tune_named", { name: target.name ?? "" })
                : t("providers.auto_tune")
              : ready && target.name
                ? t("providers.test.title_speed_named", { name: target.name })
                : t("providers.test.title_speed")}
          </DialogTitle>
          <DialogDescription>
            {tune ? t("providers.test.description_tune_skipping") : t("providers.test.description_speed")}
          </DialogDescription>
        </DialogHeader>
        {tests.isError && <Failure error={tests.error} />}
        {ready ? null : !job ? (
          <div className="text-muted-foreground flex items-center gap-2">
            <Loader2 className="size-4 animate-spin" />
            {t("providers.test.starting")}
          </div>
        ) : (
          <ul className="space-y-4">
            {job.providers.map((run) => (
              <RunView key={run.provider_id} job={job} run={run} />
            ))}
          </ul>
        )}
        {running && <p className="text-muted-foreground text-xs">{t("providers.test.runs_on")}</p>}
        {start.isError && <Failure error={start.error} />}
        {cancel.isError && <Failure error={cancel.error} />}
        <DialogFooter>
          {ready ? (
            <>
              <Button variant="outline" onClick={close}>
                {t("common.cancel")}
              </Button>
              <Button disabled={start.isPending} onClick={() => start.mutate(target)}>
                {start.isPending && <Loader2 className="animate-spin" />}
                {tune
                  ? target.id === null
                    ? t("providers.test.start_tune")
                    : t("providers.test.start_tune_existing")
                  : t("providers.test.start_speed")}
              </Button>
            </>
          ) : running ? (
            <Button variant="outline" disabled={cancel.isPending} onClick={() => cancel.mutate()}>
              {t("providers.test.stop")}
            </Button>
          ) : (
            <Button onClick={close}>{t("common.close")}</Button>
          )}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function RunView({ job, run }: { job: Job; run: Run }) {
  const { t } = useTranslation();
  const tone = stateTones[run.state];
  const label = stateLabels[run.state];
  return (
    <li className="space-y-2">
      <div className="flex items-center justify-between gap-3">
        <span className="truncate font-medium">{run.name}</span>
        <Status tone={tone}>{t(label)}</Status>
      </div>
      <p className="text-muted-foreground min-h-4 text-xs" aria-live="polite">
        {run.phase}
      </p>
      {job.kind === "speed" ? (
        <SpeedResult run={run} />
      ) : (
        <>
          <ComboChart run={run} />
          <DepthChart run={run} />
          <ApplyRecommendation run={run} />
        </>
      )}
      {run.error && (
        <p className="text-destructive text-sm" lang="en">
          {run.error}
        </p>
      )}
    </li>
  );
}

function SpeedResult({ run }: { run: Run }) {
  const { t } = useTranslation();
  const s = run.sample;
  if (!s) return null;
  const left = Math.max(0, Math.ceil((s.duration_ms - s.elapsed_ms) / 1000));
  const size = bytes(s.bytes);
  const took = seconds(s.elapsed_ms, 0);
  const count = run.connections;
  const depth = num(s.depth);
  return (
    <div className="flex flex-wrap items-baseline gap-x-4 gap-y-1">
      <span className={cn("font-mono text-lg font-medium tabular-nums", s.warming && "text-muted-foreground")}>{mbps(s.mb_per_s)}</span>
      <span className="text-muted-foreground text-xs tabular-nums">
        {run.state === "running" && !s.warming
          ? t("providers.test.status.left", { size, took, count, depth, left: fixed(left) })
          : s.failed > 0
            ? t("providers.test.status.failed", { size, took, count, depth, failed: s.failed })
            : run.state === "running"
              ? t("providers.test.status.warming", { size, took, count, depth })
              : t("providers.test.status.done", { size, took, count, depth })}
      </span>
    </div>
  );
}

const DEPTHS = [1, 4, 8, 16];

function DepthChart({ run }: { run: Run }) {
  const { t } = useTranslation();
  const samples = new Map<number, Sample>(run.depths.map((s) => [s.depth, s]));
  const top = Math.max(1, ...run.depths.map((s) => s.mb_per_s));
  return (
    <div className="space-y-1.5">
      {DEPTHS.map((depth) => {
        const s = samples.get(depth);
        const best = run.recommended_depth === depth;
        return (
          <div key={depth} className="grid grid-cols-[4.5rem_1fr_6rem] items-center gap-2 text-xs">
            <span className="text-muted-foreground">{t("providers.test.depth", { depth: num(depth) })}</span>
            <div className="bg-muted h-2 overflow-hidden rounded-full">
              <div
                className={cn("h-full rounded-full transition-[width]", best ? "bg-success" : "bg-primary/70")}
                style={{ width: `${s ? (s.mb_per_s / top) * 100 : 0}%` }}
              />
            </div>
            <span className={cn("text-right tabular-nums", best && "font-medium")}>{s ? mbps(s.mb_per_s) : "–"}</span>
          </div>
        );
      })}
      {run.recommended_depth != null && (
        <p className="text-sm">
          {run.applied
            ? run.recommended_depth === run.current_depth
              ? t("providers.test.already_fastest", { depth: num(run.current_depth) })
              : t("providers.test.saved", {
                  depth: num(run.recommended_depth),
                  was: num(run.current_depth),
                })
            : t("providers.test.not_saved", { depth: num(run.recommended_depth) })}
        </p>
      )}
      {run.depth_connections != null && (
        <p className="text-muted-foreground text-xs">
          {t("providers.test.connections_testing", { count: run.depth_connections })}
        </p>
      )}
    </div>
  );
}

/** The port/security/connections combos a tune measured, fastest first. */
function ComboChart({ run }: { run: Run }) {
  const { t } = useTranslation();
  const recommended = run.recommended;
  const combos = [...run.combos].sort((a, b) => b.mb_per_s - a.mb_per_s);
  if (combos.length === 0) return null;
  const top = Math.max(1, ...combos.map((c) => c.mb_per_s));
  return (
    <div className="space-y-1.5">
      {combos.slice(0, 8).map((c) => {
        const best =
          recommended != null &&
          recommended.tls === c.tls &&
          recommended.port === c.port &&
          recommended.connections === c.connections;
        return (
          <div key={`${c.tls}-${c.port}-${c.connections}`} className="grid grid-cols-[7.5rem_1fr_6rem] items-center gap-2 text-xs">
            <span className="text-muted-foreground">
              {c.tls
                ? t("providers.test.combo.ssl", { port: c.port, count: c.connections })
                : t("providers.test.combo.plain", { port: c.port, count: c.connections })}
            </span>
            <div className="bg-muted h-2 overflow-hidden rounded-full">
              <div
                className={cn("h-full rounded-full transition-[width]", best ? "bg-success" : "bg-primary/70")}
                style={{ width: `${(c.mb_per_s / top) * 100}%` }}
              />
            </div>
            <span className={cn("text-right tabular-nums", best && "font-medium")}>{c.articles === 0 ? t("providers.test.combo.skipped") : mbps(c.mb_per_s)}</span>
          </div>
        );
      })}
      {combos.length > 8 && (
        <p className="text-muted-foreground text-xs">
          {t("providers.test.combos_more", { count: combos.length - 8 })}
        </p>
      )}
    </div>
  );
}

/** Saves a tune run's recommended port/security/connections into the provider settings. */
function ApplyRecommendation({ run }: { run: Run }) {
  const { t } = useTranslation();
  const settings = useSettings();
  const save = useSaveSettings();
  const recommended = run.recommended;
  if (recommended == null || !settings.data) return null;
  const current = settings.data.settings.providers.find((p) => p.id === run.provider_id);
  const unchanged =
    current != null &&
    current.port === recommended.port &&
    current.tls === recommended.tls &&
    current.max_connections === recommended.connections;
  if (unchanged) {
    return <p className="text-muted-foreground text-xs">{t("providers.test.combo.unchanged")}</p>;
  }
  const apply = () => {
    if (!settings.data) return;
    const providers = settings.data.settings.providers.map((p) =>
      p.id === run.provider_id
        ? { ...p, port: recommended.port, tls: recommended.tls, max_connections: recommended.connections }
        : p,
    );
    save.mutate({ ...settings.data.settings, providers });
  };
  return (
    <div className="space-y-1.5">
      {!recommended.tls && (
        <p className="text-warning-text flex items-center gap-1.5 text-xs">
          <TriangleAlert className="size-3.5 shrink-0" aria-hidden />
          {t("providers.test.plain_warning")}
        </p>
      )}
      <Button size="sm" variant="outline" disabled={save.isPending} onClick={apply}>
        {save.isPending && <Loader2 className="animate-spin" />}
        {recommended.tls
          ? t("providers.test.apply.ssl", { port: recommended.port, count: recommended.connections })
          : t("providers.test.apply.plain", { port: recommended.port, count: recommended.connections })}
      </Button>
    </div>
  );
}
