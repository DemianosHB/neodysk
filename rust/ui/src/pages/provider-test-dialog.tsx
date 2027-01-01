import { useMutation, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { type FormEvent, type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { CircleAlert, Info, Loader2, TriangleAlert } from "lucide-react";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import { bytes, millis, mbps, num, seconds, typedBytes } from "../format";
import { useSaveSettings, useSettings } from "../settings";
import type { MessageKey } from "../i18n";
import {
  active,
  afterStart,
  type Job,
  type Preview,
  type Rate,
  type Run,
  type RunState,
  shownEstimate,
  shownRate,
  stopOnClose,
  submittedBudget,
  suggestedBudgetMb,
  timedPercent,
  type Track,
  type View,
  viewOf,
  watching,
} from "../speed-test";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { cn } from "@/lib/utils";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Field, InfoTip, Loading, ReadFailure, Status, type Tone } from "../ui";

export const PROVIDER_TESTS = ["provider-tests"];

export function useProviderTests(poll?: (data: Schemas["TestStatus"] | undefined, updatedAt: number) => boolean) {
  return useQuery({
    queryKey: PROVIDER_TESTS,
    queryFn: () => body(api.GET("/api/v1/provider-tests")),
    refetchInterval: (query) =>
      active(query.state.data?.job?.state) || poll?.(query.state.data, query.state.dataUpdatedAt) ? 1000 : false,
  });
}

export type TestTarget =
  | { id: string | null; name?: string; kind?: "speed" | "tune"; view?: false; enabled?: boolean }
  | { id: string | null; name?: string; kind?: "speed" | "tune"; view: true; enabled?: boolean; job: string };

async function stopJob(client: QueryClient, id: string) {
  await body(api.DELETE("/api/v1/provider-tests/{id}", { params: { path: { id } } }));
  await client.invalidateQueries({ queryKey: PROVIDER_TESTS });
}

const stateTones: Record<RunState, Tone> = {
  pending: "muted",
  running: "primary",
  stopping: "warning",
  done: "success",
  failed: "destructive",
  cancelled: "warning",
};

const stateLabels: Record<RunState, MessageKey> = {
  pending: "providers.test.state.pending",
  running: "providers.test.state.running",
  stopping: "providers.test.state.stopping",
  done: "providers.test.state.done",
  failed: "providers.test.state.failed",
  cancelled: "providers.test.state.cancelled",
};

const phaseLabels: Record<Schemas["TestPhase"], MessageKey> = {
  preparing: "providers.test.phase.preparing",
  waiting: "providers.test.phase.waiting",
  opening: "providers.test.phase.opening",
  warming_up: "providers.test.phase.warming_up",
  measuring: "providers.test.phase.measuring",
  cleaning_up: "providers.test.phase.cleaning_up",
};

const reasonLabels: Record<Schemas["TestReason"], MessageKey> = {
  cancelled: "providers.test.reason.cancelled",
  shutdown: "providers.test.reason.shutdown",
  settings_changed: "providers.test.reason.settings_changed",
  playback: "providers.test.reason.playback",
  busy: "providers.test.reason.busy",
  time_limit: "providers.test.reason.time_limit",
  test_nzb: "providers.test.reason.test_nzb",
  connect: "providers.test.reason.connect",
  budget: "providers.test.reason.budget_full",
  quota: "providers.test.reason.quota_no_room",
  article_missing: "providers.test.reason.article_missing",
  invalid_reply: "providers.test.reason.invalid_reply",
  connection_lost: "providers.test.reason.connection_lost",
  incomplete: "providers.test.reason.incomplete",
  idle_connections: "providers.test.reason.idle_connections",
  no_progress: "providers.test.reason.no_progress",
  internal: "providers.test.reason.internal",
};

const rateLabels: Record<Rate["kind"], MessageKey> = {
  warming: "providers.test.rate_warming",
  window: "providers.test.rate_window",
  checking: "providers.test.rate_checking",
  result: "providers.test.rate_result",
  none: "providers.test.rate_none",
};

const stops = new Set<Schemas["TestReason"]>(["cancelled", "shutdown", "settings_changed", "playback"]);

const warningLabels: Record<Schemas["TestWarning"], MessageKey> = {
  reduced_capacity: "providers.test.warning.reduced_capacity",
  single_connection: "providers.test.warning.single_connection",
  stalls: "providers.test.warning.wire_stalls",
  repeated_articles: "providers.test.warning.repeated_articles",
  cleanup_unverified: "providers.test.warning.cleanup_unverified",
  not_stored: "providers.test.warning.not_stored",
};

export function ProviderTestDialog({ target, onClose }: { target: TestTarget | null; onClose: () => void }) {
  return target && (
    <Session
      key={target.view ? "job" : `draft:${target.kind ?? "speed"}:${target.id ?? "all"}`}
      target={target}
      onClose={onClose}
    />
  );
}

function Session({ target, onClose }: { target: TestTarget; onClose: () => void }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [track, setTrack] = useState<Track>(target.view ? { kind: "job", id: target.job, since: 0 } : { kind: "draft" });
  const session = useRef<{ closed: boolean; stopId: string | null }>({ closed: false, stopId: null });
  const [openedAt] = useState(Date.now);
  const tests = useProviderTests((data, updatedAt) =>
    watching(track, track.kind === "job" ? viewOf(data, updatedAt, track.id, track.since) : null),
  );
  const view = useMemo<View | null>(
    () => (track.kind === "job" ? viewOf(tests.data, tests.dataUpdatedAt, track.id, track.since) : null),
    [track, tests.data, tests.dataUpdatedAt],
  );
  const [startError, setStartError] = useState<Error | null>(null);
  const stop = useMutation({ mutationFn: (id: string) => stopJob(client, id) });
  const job = view?.kind === "job" ? view.job : null;
  const run = job?.providers[0];
  const drafting = track.kind === "draft" || track.kind === "starting";
  const tune = job ? job.kind === "tune" : target.kind === "tune" || target.id === null;

  useEffect(() => {
    session.current.stopId = track.kind === "job" ? stopOnClose(track, view) : null;
  }, [track, view]);

  useEffect(() => {
    const current = session.current;
    current.closed = false;
    return () => {
      current.closed = true;
      queueMicrotask(() => {
        if (current.closed && current.stopId) {
          stopJob(client, current.stopId).catch((error: Error) => toast.error(<StopFailed error={error} />));
        }
      });
    };
  }, [client]);

  useEffect(() => {
    if (!target.view) void client.invalidateQueries({ queryKey: PROVIDER_TESTS });
  }, [client, target.view]);

  const wasActive = useRef(false);
  const activeJob = active(job?.state);
  useEffect(() => {
    if (wasActive.current && !activeJob) void client.invalidateQueries({ queryKey: ["settings"] });
    wasActive.current = activeJob;
  }, [activeJob, client]);

  const start = async (request?: Schemas["SpeedTestRequest"]) => {
    if (target.view) return;
    setStartError(null);
    setTrack({ kind: "starting" });
    try {
      let started: Schemas["Started"];
      if (target.kind === "tune" || target.id === null) {
        started =
          target.id === null
            ? await body(api.POST("/api/v1/providers/tune-pipeline"))
            : await body(
                api.POST("/api/v1/providers/{id}/tune-connections", { params: { path: { id: target.id } } }),
              );
      } else {
        if (!request) throw new Error("missing speed-test request");
        started = await body(
          api.POST("/api/v1/providers/{id}/speed-test", {
            params: { path: { id: target.id } },
            body: request,
          }),
        );
      }
      const next = afterStart(session.current.closed, started.id, Date.now());
      if ("stop" in next) {
        stopJob(client, next.stop).catch((error: Error) => toast.error(<StopFailed error={error} />));
        return;
      }
      session.current.stopId = started.id;
      setTrack(next.follow);
      void client.invalidateQueries({ queryKey: PROVIDER_TESTS });
    } catch (error) {
      if (session.current.closed) return;
      setTrack({ kind: "draft" });
      setStartError(error as Error);
      void client.invalidateQueries({ queryKey: PROVIDER_TESTS });
    }
  };

  const close = () => {
    session.current.closed = true;
    onClose();
  };

  const name = target.name ?? run?.name;
  const live = track.kind === "job" && (view?.kind === "waiting" || active(job?.state));
  const stopping =
    job?.state === "stopping" || (stop.isPending && stop.variables === (track.kind === "job" ? track.id : ""));
  const preview = !target.view && !tune && target.id ? tests.data?.previews?.[target.id] : undefined;
  const fresh = tests.dataUpdatedAt >= openedAt;
  const route = drafting ? (fresh ? preview?.route : undefined) : job?.route;
  const tuneName = target.name ?? (job?.providers.length === 1 ? run?.name : undefined);

  return (
    <Dialog open onOpenChange={(open) => !open && close()}>
      <DialogContent className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>
            {tune
              ? tuneName
                ? t("providers.test.title_tune_named", { name: tuneName })
                : t("providers.auto_tune")
              : name
                ? t("providers.test.title_speed_named", { name })
                : t("providers.test.title_speed")}
          </DialogTitle>
          <DialogDescription>
            {tune ? t("providers.test.description_tune_limits") : t("providers.test.description_window")}
          </DialogDescription>
        </DialogHeader>
        {route === "socks5" && (
          <Alert>
            <Info />
            <AlertDescription>{t("providers.test.proxied")}</AlertDescription>
          </Alert>
        )}
        <ReadFailure query={tests} modal />
        {drafting && !target.view ? (
          tune ? (
            <TuneDraft
              target={target}
              starting={track.kind === "starting"}
              error={startError}
              onStart={() => void start()}
              onCancel={close}
            />
          ) : !fresh ? (
            tests.error && !tests.data ? (
              <DialogFooter>
                <Button onClick={close}>{t("common.close")}</Button>
              </DialogFooter>
            ) : preview ? (
              <SpeedDraft
                key={preview.revision}
                preview={preview}
                enabled={target.enabled ?? true}
                starting={track.kind === "starting"}
                error={startError}
                onStart={(request) => void start(request)}
                onEdit={() => setStartError(null)}
                onCancel={close}
              />
            ) : (
              <Loading />
            )
          ) : preview ? (
            <SpeedDraft
              key={preview.revision}
              preview={preview}
              enabled={target.enabled ?? true}
              starting={track.kind === "starting"}
              error={startError}
              onStart={(request) => void start(request)}
              onEdit={() => setStartError(null)}
              onCancel={close}
            />
          ) : (
            <>
              <Alert variant="destructive">
                <TriangleAlert />
                <AlertDescription>{t("providers.test.no_preview")}</AlertDescription>
              </Alert>
              <DialogFooter>
                <Button onClick={close}>{t("common.close")}</Button>
              </DialogFooter>
            </>
          )
        ) : (
          <>
            {view?.kind === "gone" ? (
              <Alert>
                <Info />
                <AlertDescription>{t("providers.test.gone")}</AlertDescription>
              </Alert>
            ) : !job ? (
              <p className="text-muted-foreground flex items-center gap-2" role="status">
                <Loader2 className="size-4 animate-spin" aria-hidden />
                {t("providers.test.starting")}
              </p>
            ) : job.kind === "tune" ? (
              <ul className="space-y-4">
                {job.providers.map((providerRun) => (
                  <TuneRunView key={providerRun.provider_id} run={providerRun} />
                ))}
              </ul>
            ) : run ? (
              <SpeedRunView job={job} run={run} kept={tests.data?.speeds[run.provider_id] !== undefined} />
            ) : null}
            {stop.isError && <ServerError error={stop.error} />}
            <DialogFooter>
              {live && track.kind === "job" ? (
                <Button variant="outline" disabled={stopping} onClick={() => stop.mutate(track.id)}>
                  {stopping && <Loader2 className="animate-spin" />}
                  {stopping ? t("providers.test.stopping") : t("providers.test.stop")}
                </Button>
              ) : (
                <Button onClick={close}>{t("common.close")}</Button>
              )}
            </DialogFooter>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}

function TuneDraft({
  target,
  starting,
  error,
  onStart,
  onCancel,
}: {
  target: TestTarget;
  starting: boolean;
  error: Error | null;
  onStart: () => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  return (
    <div className="space-y-4">
      {error && <ServerError error={error} />}
      <DialogFooter>
        <Button variant="outline" onClick={onCancel}>
          {t("common.cancel")}
        </Button>
        <Button disabled={starting} onClick={onStart}>
          {starting && <Loader2 className="animate-spin" />}
          {starting
            ? t("providers.test.starting")
            : target.id === null
              ? t("providers.test.start_tune")
              : t("providers.test.start_tune_existing")}
        </Button>
      </DialogFooter>
    </div>
  );
}

function ServerError({ error }: { error: Error }) {
  return (
    <Alert variant="destructive">
      <CircleAlert />
      <AlertDescription lang="en" className="break-words">
        {error.message}
      </AlertDescription>
    </Alert>
  );
}

function StopFailed({ error }: { error: Error }) {
  return <Trans i18nKey="providers.test.stop_failed" values={{ error: error.message }} components={{ error: <span lang="en" /> }} />;
}

function Fact({ label, tip, children }: { label: string; tip?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex items-baseline justify-between gap-3 px-3 py-2">
      <dt className="text-muted-foreground flex items-center gap-1.5">
        {label}
        {tip && <InfoTip label={label}>{tip}</InfoTip>}
      </dt>
      <dd className="text-right tabular-nums">{children}</dd>
    </div>
  );
}

function SpeedDraft({
  preview,
  enabled,
  starting,
  error,
  onStart,
  onEdit,
  onCancel,
}: {
  preview: Preview;
  enabled: boolean;
  starting: boolean;
  error: Error | null;
  onStart: (request: Schemas["SpeedTestRequest"]) => void;

  onEdit: () => void;
  onCancel: () => void;
}) {
  const { t } = useTranslation();
  const [budget, setBudget] = useState("");
  const [allowBlock, setAllowBlock] = useState(false);
  const edit =
    <T,>(set: (value: T) => void) =>
    (value: T) => {
      set(value);
      onEdit();
    };
  const [checked, setChecked] = useState(false);
  const budgetBytes = typedBytes(budget, 6);
  const budgetValid = budgetBytes !== undefined && budgetBytes > 0;
  const consentMissing = preview.block_consent_required && !allowBlock;
  const remaining = preview.remaining_quota_bytes;
  const usedUp = remaining === 0;
  const quotaTooLow = remaining != null && remaining > 0 && remaining <= preview.in_flight_bytes;
  const budgetTooLow = !quotaTooLow && budgetValid && submittedBudget(budgetBytes, remaining) <= preview.in_flight_bytes;
  const estimate = shownEstimate(preview);
  const limited = preview.limit_mb_per_s != null;
  const placeholderMb = String(suggestedBudgetMb(preview));

  const submit = (event: FormEvent) => {
    event.preventDefault();
    setChecked(true);
    if (!budgetValid || consentMissing || usedUp || starting) return;
    onStart({
      budget_bytes: submittedBudget(budgetBytes, remaining),
      allow_block: preview.block_consent_required && allowBlock,
      revision: preview.revision,
    });
  };

  return (
    <form className="space-y-4" onSubmit={submit} noValidate>
      {!enabled && <p className="text-muted-foreground text-xs">{t("providers.test.disabled_provider")}</p>}
      <dl className="divide-y rounded-md border text-sm">
        <Fact label={t("providers.test.route")}>
          {preview.route === "socks5" ? t("providers.test.via_socks5") : t("providers.test.direct")}
        </Fact>
        <Fact label={t("providers.test.limit")}>
          {!limited ? t("providers.test.no_limit") : mbps(preview.limit_mb_per_s ?? 0, 0)}
        </Fact>
        <Fact label={t("providers.test.remaining_quota")} tip={t("providers.test.remaining_quota_tip")}>
          {remaining == null ? t("providers.test.no_quota") : bytes(remaining)}
        </Fact>
        <Fact
          label={t("providers.test.in_flight")}
          tip={t("providers.test.in_flight_floor_tip", {
            count: preview.tested_connections,
            depth: preview.depth,
          })}
        >
          {t("providers.test.up_to", { size: bytes(preview.in_flight_bytes) })}
        </Fact>
        <Fact label={t("providers.test.estimate")} tip={t("providers.test.estimate_download_tip")}>
          {estimate != null
            ? t("providers.test.estimate_about", { size: bytes(estimate) })
            : t("providers.test.estimate_unknown_comparable")}
        </Fact>
      </dl>
      {usedUp && (
        <Alert variant="destructive">
          <TriangleAlert />
          <AlertDescription>{t("providers.test.quota_used_up")}</AlertDescription>
        </Alert>
      )}
      {quotaTooLow && (
        <Alert>
          <TriangleAlert className="text-warning-text" />
          <AlertDescription>
            {t("providers.test.quota_below_in_flight", {
              quota: bytes(remaining),
              size: bytes(preview.in_flight_bytes),
              count: preview.tested_connections,
              depth: preview.depth,
            })}
          </AlertDescription>
        </Alert>
      )}
      <Field
        id="speed-budget"
        label={t("providers.test.budget")}
        error={checked && !budgetValid ? t("providers.test.budget_invalid") : undefined}
        hint={
          <>
            <span className="block">
              {budgetValid ? t("providers.test.budget_at_most", { count: budgetBytes }) : t("providers.test.budget_reserve_hint")}
            </span>
            {budgetValid && remaining != null && remaining > 0 && budgetBytes > remaining && (
              <span className="block">{t("providers.test.budget_held", { size: bytes(remaining) })}</span>
            )}
          </>
        }
      >
        <div className="flex items-center gap-2">
          <Input
            id="speed-budget"
            className="w-40"
            inputMode="decimal"
            autoComplete="off"
            required
            placeholder={placeholderMb}
            value={budget}
            onChange={(e) => edit(setBudget)(e.target.value)}
          />
          {/* A unit symbol, the same in every language. i18next-instrument-ignore-next-line */}
          <span className="text-muted-foreground">MB</span>
        </div>
      </Field>
      {budgetTooLow && (
        <Alert>
          <TriangleAlert className="text-warning-text" />
          <AlertDescription>
            {t("providers.test.budget_below_in_flight", {
              size: bytes(preview.in_flight_bytes),
              count: preview.tested_connections,
              depth: preview.depth,
            })}
          </AlertDescription>
        </Alert>
      )}
      {limited && (
        <Choice
          id="speed-ignore-limit"
          label={t("providers.test.ignore_limit")}
          hint={t("providers.test.ignore_limit_unavailable_hint")}
          checked={false}
          disabled
        />
      )}
      {preview.block_consent_required && (
        <Choice
          id="speed-allow-block"
          label={t("providers.test.allow_block")}
          hint={t("providers.test.allow_block_hint")}
          error={checked && consentMissing ? t("providers.test.allow_block_required") : undefined}
          checked={allowBlock}
          onChange={edit(setAllowBlock)}
        />
      )}
      {error && <ServerError error={error} />}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={onCancel}>

          {t("common.cancel")}
        </Button>
        <Button type="submit" disabled={starting || usedUp}>
          {starting && <Loader2 className="animate-spin" />}
          {starting ? t("providers.test.starting") : t("providers.test.start_speed")}
        </Button>
      </DialogFooter>
    </form>
  );
}

function Choice({
  id,
  label,
  hint,
  error,
  checked,
  onChange,
  disabled,
}: {
  id: string;
  label: string;
  hint: string;
  error?: string;
  checked: boolean;
  onChange?: (checked: boolean) => void;
  disabled?: boolean;
}) {
  return (
    <div className="flex items-start gap-3">
      <Checkbox
        id={id}
        className="mt-0.5"
        aria-describedby={error ? `${id}-hint ${id}-error` : `${id}-hint`}
        aria-invalid={error ? true : undefined}
        aria-disabled={disabled || undefined}
        checked={checked}
        onCheckedChange={(on) => {
          if (!disabled) onChange?.(on === true);
        }}
      />
      <div className="space-y-0.5">
        <Label htmlFor={id} className={disabled ? "text-muted-foreground" : undefined}>
          {label}
        </Label>
        <p id={`${id}-hint`} className="text-muted-foreground text-xs">
          {hint}
        </p>
        {error && (
          <p id={`${id}-error`} className="text-destructive text-xs">
            {error}
          </p>
        )}
      </div>
    </div>
  );
}

function SpeedRunView({ job, run, kept }: { job: Job; run: Run; kept: boolean }) {
  const { t } = useTranslation();
  const s = run.sample;
  const running = active(run.state);
  const rate = shownRate(run);
  const rateValue = rate?.kind === "window" || rate?.kind === "result" ? rate.mb_per_s : null;
  const percent = running ? timedPercent(s) : undefined;
  const now =
    run.state === "pending" && !run.stage
      ? t("providers.test.phase.queued")
      : run.stage
        ? t(phaseLabels[run.stage])
        : t(stateLabels[run.state]);
  const problem = run.failure;
  return (
    <div className="space-y-3">
      <div className="flex items-center justify-between gap-3">

        <p className="text-muted-foreground min-w-0 truncate text-sm" role="status">
          {running ? now : <span className="sr-only">{t(stateLabels[run.state])}</span>}
        </p>
        <Status tone={stateTones[run.state]}>{t(stateLabels[run.state])}</Status>
      </div>
      {rate && (
        <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
          <span className={cn("font-mono text-2xl font-medium tabular-nums", rateValue == null && "text-muted-foreground")}>
            {rateValue != null ? mbps(rateValue) : "–"}
          </span>
          <span className="text-muted-foreground inline-flex items-center gap-1.5 text-xs">
            {t(rateLabels[rate.kind])}
            <InfoTip label={t(rateLabels[rate.kind])}>{t("providers.test.rate_tip")}</InfoTip>
          </span>
        </div>
      )}
      {running && s && (
        <div
          className="bg-muted h-1.5 overflow-hidden rounded-full"
          role="progressbar"
          aria-label={t("providers.test.progress")}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={percent}
        >
          <div className="bg-primary h-full transition-[width]" style={{ width: `${percent ?? 0}%` }} />
        </div>
      )}
      <p className="text-muted-foreground text-xs tabular-nums">

        {[
          job.budget_bytes != null &&
          t("providers.test.received", { size: bytes(run.received_bytes), budget: bytes(job.budget_bytes) }),
          s && t("providers.test.elapsed", { time: seconds(s.elapsed_ms, 0) }),
          s && t("providers.test.speed_depth", { depth: s.depth }),
          job.route === "socks5" ? t("providers.test.via_socks5") : t("providers.test.direct"),
          job.ignore_download_limit
            ? t("providers.test.limit_ignored_run")
            : job.limit_mb_per_s != null
              ? t("providers.test.limited_to", { rate: mbps(job.limit_mb_per_s, 0) })
              : t("providers.test.no_limit"),
        ]
          .filter(Boolean)
          .join(" · ")}
      </p>
      <Connections run={run} />
      {run.limit_evidence && run.limit_evidence.kind !== "none" && <Evidence evidence={run.limit_evidence} />}
      {s && (s.stalls > 0 || s.repeats > 0 || s.longest_silence_ms != null) && (
        <p className="text-muted-foreground flex items-center gap-1.5 text-xs tabular-nums">
          <span>
            {[
              s.stalls > 0 && t("providers.test.stall_count", { count: s.stalls }),
              s.repeats > 0 && t("providers.test.repeats", { count: s.repeats }),
              s.longest_silence_ms != null && t("providers.test.longest_silence", { time: millis(s.longest_silence_ms) }),
            ]
              .filter(Boolean)
              .join(" · ")}
          </span>
          <InfoTip label={t("providers.test.stalls_title")}>{t("providers.test.stalls_tip")}</InfoTip>
        </p>
      )}
      {s && !running && (s.status_wait || s.body) && <Timings sample={s} />}
      {problem && (
        <Alert variant={stops.has(problem.reason) ? "default" : "destructive"}>
          {stops.has(problem.reason) ? <Info /> : <TriangleAlert />}
          <AlertDescription>
            <p>{t(reasonLabels[problem.reason])}</p>
            <p lang="en" className="font-mono text-xs break-words">
              {problem.detail}
            </p>
          </AlertDescription>
        </Alert>
      )}
      {!problem && run.error && (
        <Alert variant="destructive">
          <TriangleAlert />
          <AlertDescription lang="en" className="break-words">
            {run.error}
          </AlertDescription>
        </Alert>
      )}
      {run.warnings.length > 0 && (
        <ul className="space-y-1 text-xs">
          {run.warnings.map((w) => (
            <li key={w} className="flex items-start gap-2">
              <TriangleAlert className="text-warning-text mt-px size-3.5 shrink-0" aria-hidden />
              {t(warningLabels[w])}
            </li>
          ))}
        </ul>
      )}
      {!running && (
        <p className="text-sm">
          {run.saved ? t("providers.test.speed_saved") : kept ? t("providers.test.speed_not_saved") : t("providers.test.speed_not_saved_none")}
        </p>
      )}
    </div>
  );
}

type Count = "configured_connections" | "peak_open_connections" | "reserved_connections" | "tested_connections" | "sustained_connections";

const counts: Count[] = ["configured_connections", "peak_open_connections", "reserved_connections", "tested_connections", "sustained_connections"];

const countLabels: Record<Count, MessageKey> = {
  configured_connections: "providers.test.count.configured",
  peak_open_connections: "providers.test.count.peak_open",
  reserved_connections: "providers.test.count.reserved",
  tested_connections: "providers.test.count.tested",
  sustained_connections: "providers.test.count.sustained",
};

function Connections({ run }: { run: Run }) {
  const { t } = useTranslation();
  const tiles = counts.map((key) => [key, run[key]] as const);
  return (
    <div className="space-y-1.5">
      <p className="text-muted-foreground flex items-center gap-1.5 text-xs font-medium tracking-wide uppercase">
        {t("providers.test.count.title")}
        <InfoTip label={t("providers.test.count.title")}>{t("providers.test.count.tip")}</InfoTip>
      </p>
      <dl className="bg-border grid grid-cols-2 gap-px overflow-hidden rounded-lg border sm:grid-cols-5">
        {tiles.map(([key, value]) => (
          <div key={key} className="bg-popover p-2 last:col-span-2 sm:last:col-span-1">
            <dt className="text-muted-foreground text-xs">{t(countLabels[key])}</dt>
            <dd className="font-mono tabular-nums">{value != null ? num(value) : "–"}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

function Evidence({ evidence }: { evidence: Schemas["LimitEvidence"] }) {
  const { t } = useTranslation();
  return (
    <div className="space-y-0.5 text-xs">
      <p>{evidence.kind === "explicit" ? t("providers.test.evidence.explicit") : t("providers.test.evidence.suspected")}</p>
      {(evidence.stage || evidence.reason) && (
        <p lang="en" className="text-muted-foreground font-mono break-words">
          {[evidence.stage, evidence.reason].filter(Boolean).join(" · ")}
        </p>
      )}
    </div>
  );
}

function Timings({ sample }: { sample: Schemas["Sample"] }) {
  const { t } = useTranslation();
  const line = (p: Schemas["TestPercentiles"]) =>
    t("providers.test.percentiles", { p50: millis(p.p50), p90: millis(p.p90), p99: millis(p.p99) });
  const label = (name: string, tip: string) => (
    <dt className="text-muted-foreground inline-flex items-center gap-1.5">
      {name}
      <InfoTip label={name}>{tip}</InfoTip>
    </dt>
  );
  return (
    <dl className="grid grid-cols-[auto_1fr] items-center gap-x-3 gap-y-0.5 text-xs tabular-nums">
      {sample.status_wait && (
        <>
          {label(t("providers.test.status_wait"), t("providers.test.status_wait_tip"))}
          <dd>{line(sample.status_wait)}</dd>
        </>
      )}
      {sample.body && (
        <>
          {label(t("providers.test.body_time"), t("providers.test.body_time_tip"))}
          <dd>{line(sample.body)}</dd>
        </>
      )}
    </dl>
  );
}

function TuneRunView({ run }: { run: Run }) {
  const { t } = useTranslation();
  return (
    <li className="space-y-2">
      <div className="flex items-center justify-between gap-3">
        <span className="truncate font-medium">{run.name}</span>
        <Status tone={stateTones[run.state]}>{t(stateLabels[run.state])}</Status>
      </div>
      <p className="text-muted-foreground min-h-4 text-xs" aria-live="polite">
        {run.phase}
      </p>
      {run.limit_evidence?.kind === "explicit" && run.tested_connections != null && (
        <div className="space-y-0.5 text-xs">
          <p className="text-warning-text">{t("providers.test.limit_lowered", { count: run.tested_connections })}</p>
          {run.limit_evidence.reason && (
            <p lang="en" className="text-muted-foreground font-mono break-words">
              {run.limit_evidence.reason}
            </p>
          )}
        </div>
      )}
      <ComboChart run={run} />
      <DepthChart run={run} />
      <ApplyRecommendation run={run} />
      {run.error && (
        <p className="text-destructive text-sm" lang="en">
          {run.error}
        </p>
      )}
    </li>
  );
}

const DEPTHS = [1, 4, 8, 16];

/** The second line of a measurement whose connections the provider dropped. */
function LostConnections({ count }: { count: number }) {
  const { t } = useTranslation();
  if (!count) return null;
  return <span className="text-warning-text col-span-2 col-start-2 -mt-1">{t("providers.test.lost_connections", { count })}</span>;
}

function DepthChart({ run }: { run: Run }) {
  const { t } = useTranslation();
  const samples = new Map<number, Schemas["TuneSample"]>(run.depths.map((s) => [s.depth, s]));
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
            <LostConnections count={s?.lost_connections ?? 0} />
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
            <LostConnections count={c.lost_connections} />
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
    save.mutate(
      { settings: { ...settings.data.settings, providers }, revision: settings.data.revision },
      { onError: (e) => toast.error((e as Error).message) },
    );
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
