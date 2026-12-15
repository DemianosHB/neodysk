import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { useSaveSettings, useSettings } from "../settings";
import { Failure, Field, Loading, Locked, SettingsPanel, SettingsSection, Toggle } from "../ui";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";

/** Shared plumbing for the v1-fork behavior panels: settings query, save, env-lock lookup. */
function usePanel() {
  const settings = useSettings();
  const save = useSaveSettings();
  const view = settings.data;
  // `locked` paths come from INFINIDYSK__ env vars; match casing-insensitively (snake vs camel).
  const norm = (p: string) => p.replace(/_/g, "").toLowerCase();
  const locked = (path: string) =>
    (view?.locked ?? []).some((l) => {
      const n = norm(l);
      const p = norm(path);
      return n === p || p.startsWith(`${n}.`) || n.startsWith(`${p}.`);
    });
  return { settings, save, view, locked };
}

function PanelFrame({
  title,
  description,
  settings,
  children,
}: {
  title: string;
  description: string;
  settings: ReturnType<typeof useSettings>;
  children: ReactNode;
}) {
  if (settings.isPending) return <SettingsSection title={title} description={description}><Loading /></SettingsSection>;
  if (settings.isError) return <SettingsSection title={title} description={description}><Failure error={settings.error as Error} /></SettingsSection>;
  return (
    <SettingsSection title={title} description={description}>
      <SettingsPanel>{children}</SettingsPanel>
    </SettingsSection>
  );
}

type SectionProps = { title: string; description: string };

/** Repair settings (`repair.*`): read-ahead repair window for active streams. */
export function RepairSettings({ title, description }: SectionProps) {
  const { t } = useTranslation();
  const { settings, save, view, locked } = usePanel();
  if (!view) return <PanelFrame title={title} description={description} settings={settings}><Loading /></PanelFrame>;
  const r = view.settings.repair;
  const patch = (next: Partial<typeof r>) =>
    save.mutate({ ...view.settings, repair: { ...r, ...next } }, { onError: (e) => toast.error((e as Error).message) });
  return (
    <PanelFrame title={title} description={description} settings={settings}>
      <p className="text-muted-foreground text-sm">{t("settings.repair.intro")}</p>
      <Toggle
        id="repair-readahead"
        label={<>{t("settings.repair.readahead.label")} <Locked locked={locked("repair.readahead_enabled")} /></>}
        hint={t("settings.repair.readahead.hint")}
        checked={r.readahead_enabled}
        disabled={locked("repair.readahead_enabled")}
        onChange={(on) => patch({ readahead_enabled: on })}
      />
      <Field
        id="repair-readahead-window"
        label={<>{t("settings.repair.window.label")} <Locked locked={locked("repair.readahead_window_seconds")} /></>}
        hint={t("settings.repair.window.hint")}
      >
        <Input
          id="repair-readahead-window"
          type="number"
          min={5}
          max={600}
          className="font-mono"
          disabled={locked("repair.readahead_window_seconds")}
          value={r.readahead_window_seconds}
          onChange={(e) => patch({ readahead_window_seconds: Number(e.target.value) })}
        />
      </Field>
    </PanelFrame>
  );
}

/** Search settings (`search.*`): exclude patterns and user agents. */
export function SearchSettings({ title, description }: SectionProps) {
  const { t } = useTranslation();
  const { settings, save, view, locked } = usePanel();
  if (!view) return <PanelFrame title={title} description={description} settings={settings}><Loading /></PanelFrame>;
  const s = view.settings.search;
  const patch = (next: Partial<typeof s>) =>
    save.mutate({ ...view.settings, search: { ...s, ...next } }, { onError: (e) => toast.error((e as Error).message) });
  return (
    <PanelFrame title={title} description={description} settings={settings}>
      <Field
        id="search-exclude"
        label={<>{t("settings.search.exclude.label")} <Locked locked={locked("search.exclude_patterns")} /></>}
        hint={t("settings.search.exclude.hint")}
      >
        <Textarea
          id="search-exclude"
          className="font-mono min-h-24"
          placeholder={"/\\b(cam|web)-?rip\\b/i"}
          disabled={locked("search.exclude_patterns")}
          value={s.exclude_patterns}
          onChange={(e) => patch({ exclude_patterns: e.target.value })}
        />
      </Field>
      <Field
        id="search-user-agent"
        label={<>{t("settings.search.retrieval_agent.label")} <Locked locked={locked("search.user_agent")} /></>}
        hint={t("settings.search.retrieval_agent.hint")}
      >
        <Input
          id="search-user-agent"
          className="font-mono"
          disabled={locked("search.user_agent")}
          value={s.user_agent}
          onChange={(e) => patch({ user_agent: e.target.value })}
        />
      </Field>
      <Field
        id="search-search-user-agent"
        label={<>{t("settings.search.search_agent.label")} <Locked locked={locked("search.search_user_agent")} /></>}
        hint={t("settings.search.search_agent.hint")}
      >
        <Input
          id="search-search-user-agent"
          className="font-mono"
          disabled={locked("search.search_user_agent")}
          value={s.search_user_agent}
          onChange={(e) => patch({ search_user_agent: e.target.value })}
        />
      </Field>
      <Toggle
        id="search-resolvers"
        label={<>{t("settings.search.resolvers.label")} <Locked locked={locked("search.resolvers_enabled")} /></>}
        hint={t("settings.search.resolvers.hint")}
        checked={s.resolvers_enabled}
        disabled={locked("search.resolvers_enabled")}
        onChange={(on) => patch({ resolvers_enabled: on })}
      />
      <Field
        id="search-result-cache"
        label={<>{t("settings.search.result_cache.label")} <Locked locked={locked("search.result_cache_seconds")} /></>}
        hint={t("settings.search.result_cache.hint")}
      >
        <Input
          id="search-result-cache"
          type="number"
          min={0}
          max={300}
          className="font-mono"
          disabled={locked("search.result_cache_seconds")}
          value={s.result_cache_seconds}
          onChange={(e) =>
            patch({ result_cache_seconds: Math.min(300, Math.max(0, Math.round(Number(e.target.value)) || 0)) })
          }
        />
      </Field>
    </PanelFrame>
  );
}

/** Preflight settings (`preflight.*`): background verification of candidates. */
export function PreflightSettings({ title, description }: SectionProps) {
  const { t } = useTranslation();
  const { settings, save, view, locked } = usePanel();
  if (!view) return <PanelFrame title={title} description={description} settings={settings}><Loading /></PanelFrame>;
  const p = view.settings.preflight;
  const patch = (next: Partial<typeof p>) =>
    save.mutate({ ...view.settings, preflight: { ...p, ...next } }, { onError: (e) => toast.error((e as Error).message) });
  const num =
    (key: "maxAttempts" | "ttlSeconds" | "indexerMaxWaitSeconds" | "parallelChecks" | "streamWaitMs" | "streamDeadlineMs", min: number, max: number) =>
    (e: React.ChangeEvent<HTMLInputElement>) =>
      patch({ [key]: Math.min(max, Math.max(min, Number(e.target.value) || min)) } as Partial<typeof p>);
  return (
    <PanelFrame title={title} description={description} settings={settings}>
      <Field
        id="preflight-mode"
        label={<>{t("settings.preflight.mode.label")} <Locked locked={locked("preflight.mode")} /></>}
        hint={t("settings.preflight.mode.hint")}
      >
        <Select value={p.mode} onValueChange={(v) => patch({ mode: v })} disabled={locked("preflight.mode")}>
          <SelectTrigger id="preflight-mode"><SelectValue /></SelectTrigger>
          <SelectContent>
            <SelectItem value="off">{t("settings.preflight.mode.off")}</SelectItem>
            <SelectItem value="light">{t("settings.preflight.mode.light")}</SelectItem>
            <SelectItem value="standard">{t("settings.preflight.mode.standard")}</SelectItem>
            <SelectItem value="full">{t("settings.preflight.mode.full")}</SelectItem>
          </SelectContent>
        </Select>
      </Field>
      <Field id="preflight-max-attempts" label={<>{t("settings.preflight.max_attempts.label")} <Locked locked={locked("preflight.maxAttempts")} /></>} hint={t("settings.preflight.max_attempts.hint")}>
        <Input id="preflight-max-attempts" type="number" min={1} max={50} className="font-mono" disabled={locked("preflight.maxAttempts")} value={p.maxAttempts} onChange={num("maxAttempts", 1, 50)} />
      </Field>
      <Field id="preflight-ttl" label={<>{t("settings.preflight.ttl.label")} <Locked locked={locked("preflight.ttlSeconds")} /></>} hint={t("settings.preflight.ttl.hint")}>
        <Input id="preflight-ttl" type="number" min={10} max={1800} className="font-mono" disabled={locked("preflight.ttlSeconds")} value={p.ttlSeconds} onChange={num("ttlSeconds", 10, 1800)} />
      </Field>
      <Field id="preflight-indexer-wait" label={<>{t("settings.preflight.indexer_wait.label")} <Locked locked={locked("preflight.indexerMaxWaitSeconds")} /></>} hint={t("settings.preflight.indexer_wait.hint")}>
        <Input id="preflight-indexer-wait" type="number" min={0} max={120} className="font-mono" disabled={locked("preflight.indexerMaxWaitSeconds")} value={p.indexerMaxWaitSeconds} onChange={num("indexerMaxWaitSeconds", 0, 120)} />
      </Field>
      <Field id="preflight-parallel-checks" label={<>{t("settings.preflight.parallel_checks.label")} <Locked locked={locked("preflight.parallelChecks")} /></>} hint={t("settings.preflight.parallel_checks.hint")}>
        <Input id="preflight-parallel-checks" type="number" min={1} max={10} className="font-mono" disabled={locked("preflight.parallelChecks")} value={p.parallelChecks} onChange={num("parallelChecks", 1, 10)} />
      </Field>
      <Field id="preflight-stream-wait" label={<>{t("settings.preflight.stream_wait.label")} <Locked locked={locked("preflight.streamWaitMs")} /></>} hint={t("settings.preflight.stream_wait.hint")}>
        <Input id="preflight-stream-wait" type="number" min={0} max={5000} step={100} className="font-mono" disabled={locked("preflight.streamWaitMs")} value={p.streamWaitMs} onChange={num("streamWaitMs", 0, 5000)} />
      </Field>
      <Field id="preflight-stream-deadline" label={<>{t("settings.preflight.stream_deadline.label")} <Locked locked={locked("preflight.streamDeadlineMs")} /></>} hint={t("settings.preflight.stream_deadline.hint")}>
        <Input id="preflight-stream-deadline" type="number" min={1000} max={5500} step={100} className="font-mono" disabled={locked("preflight.streamDeadlineMs")} value={p.streamDeadlineMs} onChange={num("streamDeadlineMs", 1000, 5500)} />
      </Field>
    </PanelFrame>
  );
}

/** Playback settings (`play.*`): candidate selection, verification and failover. */
export function PlaySettings({ title, description }: SectionProps) {
  const { t } = useTranslation();
  const { settings, save, view, locked } = usePanel();
  if (!view) return <PanelFrame title={title} description={description} settings={settings}><Loading /></PanelFrame>;
  const p = view.settings.play;
  const patch = (next: Partial<typeof p>) =>
    save.mutate({ ...view.settings, play: { ...p, ...next } }, { onError: (e) => toast.error((e as Error).message) });
  const num =
    (key: "verifySampleCount" | "totalBudgetSeconds" | "archiveInspectTimeoutSeconds" | "archiveInspectTimeoutSecondsPerGb" | "nzbFetchTimeoutSeconds" | "hedgeDelaySeconds" | "maxCandidates" | "maxConnectionsPerStream" | "maxAttempts" | "stallNegativeMarkingMinutes" | "candidateNegativeCacheMinutes" | "resolutionCacheTtlHours", min: number, max: number) =>
    (e: React.ChangeEvent<HTMLInputElement>) =>
      patch({ [key]: Math.min(max, Math.max(min, Number(e.target.value) || min)) } as Partial<typeof p>);
  const numField = (
    id: string,
    path: string,
    label: string,
    hint: string,
    key: Parameters<typeof num>[0],
    min: number,
    max: number,
    value: number,
  ) => (
    <Field id={id} label={<>{label} <Locked locked={locked(path)} /></>} hint={hint}>
      <Input id={id} type="number" min={min} max={max} className="font-mono" disabled={locked(path)} value={value} onChange={num(key, min, max)} />
    </Field>
  );
  return (
    <PanelFrame title={title} description={description} settings={settings}>
      <Field
        id="play-stream-mode"
        label={<>{t("settings.play.stream_mode.label")} <Locked locked={locked("play.streamMode")} /></>}
        hint={t("settings.play.stream_mode.hint")}
      >
        <Select value={p.streamMode} onValueChange={(v) => patch({ streamMode: v })} disabled={locked("play.streamMode")}>
          <SelectTrigger id="play-stream-mode"><SelectValue /></SelectTrigger>
          <SelectContent>
            <SelectItem value="direct">{t("settings.play.stream_mode.direct")}</SelectItem>
            <SelectItem value="queue">{t("settings.play.stream_mode.queue")}</SelectItem>
          </SelectContent>
        </Select>
      </Field>
      <Field
        id="play-verify-mode"
        label={<>{t("settings.play.verify.label")} <Locked locked={locked("play.verifyMode")} /></>}
        hint={t("settings.play.verify.hint")}
      >
        <Select value={p.verifyMode} onValueChange={(v) => patch({ verifyMode: v })} disabled={locked("play.verifyMode")}>
          <SelectTrigger id="play-verify-mode"><SelectValue /></SelectTrigger>
          <SelectContent>
            <SelectItem value="none">{t("settings.play.verify.none")}</SelectItem>
            <SelectItem value="stat">{t("settings.play.verify.stat")}</SelectItem>
            <SelectItem value="body">{t("settings.play.verify.body")}</SelectItem>
          </SelectContent>
        </Select>
      </Field>
      {numField(
        "play-verify-samples",
        "play.verifySampleCount",
        t("settings.play.samples.label"),
        t("settings.play.samples.hint"),
        "verifySampleCount",
        1,
        10,
        p.verifySampleCount,
      )}
      {numField(
        "play-budget",
        "play.totalBudgetSeconds",
        t("settings.play.budget.label"),
        t("settings.play.budget.hint"),
        "totalBudgetSeconds",
        3,
        180,
        p.totalBudgetSeconds,
      )}
      {numField(
        "play-inspect-timeout",
        "play.archiveInspectTimeoutSeconds",
        t("settings.play.inspect.label"),
        t("settings.play.inspect.hint"),
        "archiveInspectTimeoutSeconds",
        5,
        600,
        p.archiveInspectTimeoutSeconds,
      )}
      {numField(
        "play-inspect-per-gb",
        "play.archiveInspectTimeoutSecondsPerGb",
        t("settings.play.inspect_per_gb.label"),
        t("settings.play.inspect_per_gb.hint"),
        "archiveInspectTimeoutSecondsPerGb",
        0,
        60,
        p.archiveInspectTimeoutSecondsPerGb,
      )}
      {numField(
        "play-nzb-fetch",
        "play.nzbFetchTimeoutSeconds",
        t("settings.play.nzb_fetch.label"),
        t("settings.play.nzb_fetch.hint"),
        "nzbFetchTimeoutSeconds",
        3,
        120,
        p.nzbFetchTimeoutSeconds,
      )}
      {numField(
        "play-hedge",
        "play.hedgeDelaySeconds",
        t("settings.play.hedge.label"),
        t("settings.play.hedge.hint"),
        "hedgeDelaySeconds",
        1,
        30,
        p.hedgeDelaySeconds,
      )}
      {numField(
        "play-max-connections",
        "play.maxConnectionsPerStream",
        t("settings.play.max_connections_per_stream.label"),
        t("settings.play.max_connections_per_stream.hint"),
        "maxConnectionsPerStream",
        0,
        1000,
        p.maxConnectionsPerStream,
      )}
      {numField(
        "play-max-candidates",
        "play.maxCandidates",
        t("settings.play.max_candidates.label"),
        t("settings.play.max_candidates.hint"),
        "maxCandidates",
        1,
        200,
        p.maxCandidates,
      )}
      {numField(
        "play-max-attempts",
        "play.maxAttempts",
        t("settings.play.max_attempts.label"),
        t("settings.play.max_attempts.hint"),
        "maxAttempts",
        1,
        10,
        p.maxAttempts,
      )}
      <Toggle id="play-prefer-subtitles" label={<>{t("settings.play.subtitles.label")} <Locked locked={locked("play.preferSubtitles")} /></>} hint={t("settings.play.subtitles.hint")} checked={p.preferSubtitles} disabled={locked("play.preferSubtitles")} onChange={(on) => patch({ preferSubtitles: on })} />
      <Toggle id="play-watchdog" label={<>{t("settings.play.watchdog.label")} <Locked locked={locked("play.watchdogEnabled")} /></>} hint={t("settings.play.watchdog.hint")} checked={p.watchdogEnabled} disabled={locked("play.watchdogEnabled")} onChange={(on) => patch({ watchdogEnabled: on })} />
      <Toggle
        id="play-stall-marking"
        label={<>{t("settings.play.stall_marking.label")} <Locked locked={locked("play.stallNegativeMarkingEnabled")} /></>}
        hint={t("settings.play.stall_marking.hint")}
        checked={p.stallNegativeMarkingEnabled}
        disabled={locked("play.stallNegativeMarkingEnabled")}
        onChange={(on) => patch({ stallNegativeMarkingEnabled: on })}
      />
      <Toggle
        id="play-abandon-marking"
        label={<>{t("settings.play.abandon_marking.label")} <Locked locked={locked("play.abandonMarkingEnabled")} /></>}
        hint={t("settings.play.abandon_marking.hint")}
        checked={p.abandonMarkingEnabled}
        disabled={locked("play.abandonMarkingEnabled")}
        onChange={(on) => patch({ abandonMarkingEnabled: on })}
      />
      {numField(
        "play-stall-minutes",
        "play.stallNegativeMarkingMinutes",
        t("settings.play.stall_marking_lifetime.label"),
        t("settings.play.stall_marking_lifetime.hint"),
        "stallNegativeMarkingMinutes",
        1,
        1440,
        p.stallNegativeMarkingMinutes,
      )}
      {numField(
        "play-neg-cache",
        "play.candidateNegativeCacheMinutes",
        t("settings.play.negative_cache.label"),
        t("settings.play.negative_cache.hint"),
        "candidateNegativeCacheMinutes",
        1,
        1440,
        p.candidateNegativeCacheMinutes,
      )}
      {numField(
        "play-res-cache",
        "play.resolutionCacheTtlHours",
        t("settings.play.resolution_cache.label"),
        t("settings.play.resolution_cache.hint"),
        "resolutionCacheTtlHours",
        1,
        720,
        p.resolutionCacheTtlHours,
      )}
      <Toggle
        id="play-emit-nzb-url"
        label={<>{t("settings.play.native_nzb.label")} <Locked locked={locked("play.emitNzbUrl")} /></>}
        hint={t("settings.play.native_nzb.hint")}
        checked={p.emitNzbUrl}
        disabled={locked("play.emitNzbUrl")}
        onChange={(on) => patch({ emitNzbUrl: on })}
      />
      {p.emitNzbUrl ? (
        <Field
          id="play-nzb-url-source"
          label={<>{t("settings.play.nzb_url_source.label")} <Locked locked={locked("play.nzbUrlSource")} /></>}
          hint={t("settings.play.nzb_url_source.hint")}
        >
          <Select value={p.nzbUrlSource} onValueChange={(v) => patch({ nzbUrlSource: v })} disabled={locked("play.nzbUrlSource")}>
            <SelectTrigger id="play-nzb-url-source"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value="server">{t("settings.play.nzb_url_source.server")}</SelectItem>
              <SelectItem value="indexer">{t("settings.play.nzb_url_source.indexer")}</SelectItem>
            </SelectContent>
          </Select>
        </Field>
      ) : null}
      <Field
        id="play-exclude"
        label={<>{t("settings.play.exclude.label")} <Locked locked={locked("play.excludePatterns")} /></>}
        hint={t("settings.play.exclude.hint")}
      >
        <Textarea
          id="play-exclude"
          className="font-mono min-h-24"
          placeholder={"/\\b(cam|web)-?rip\\b/i"}
          disabled={locked("play.excludePatterns")}
          value={p.excludePatterns}
          onChange={(e) => patch({ excludePatterns: e.target.value })}
        />
      </Field>
    </PanelFrame>
  );
}

/** Stall failover settings (`grab.*`): what happens when a chosen candidate stalls during playback. */
export function GrabSettings({ title, description }: SectionProps) {
  const { t } = useTranslation();
  const { settings, save, view, locked } = usePanel();
  if (!view) return <PanelFrame title={title} description={description} settings={settings}><Loading /></PanelFrame>;
  const g = view.settings.grab;
  const patch = (next: Partial<typeof g>) =>
    save.mutate({ ...view.settings, grab: { ...g, ...next } }, { onError: (e) => toast.error((e as Error).message) });
  const num = (key: "stallFailoverWindowSeconds" | "stallFailoverCeilingSeconds", min: number, max: number) => (e: React.ChangeEvent<HTMLInputElement>) =>
    patch({ [key]: Math.min(max, Math.max(min, Number(e.target.value) || min)) } as Partial<typeof g>);
  return (
    <PanelFrame title={title} description={description} settings={settings}>
      <Toggle
        id="grab-stall-failover"
        label={<>{t("settings.grab.stall_failover.label")} <Locked locked={locked("grab.stallFailoverEnabled")} /></>}
        hint={t("settings.grab.stall_failover.hint")}
        checked={g.stallFailoverEnabled}
        disabled={locked("grab.stallFailoverEnabled")}
        onChange={(on) => patch({ stallFailoverEnabled: on })}
      />
      <Field id="grab-window" label={<>{t("settings.grab.window.label")} <Locked locked={locked("grab.stallFailoverWindowSeconds")} /></>} hint={t("settings.grab.window.hint")}>
        <Input id="grab-window" type="number" min={2} max={60} className="font-mono" disabled={locked("grab.stallFailoverWindowSeconds")} value={g.stallFailoverWindowSeconds} onChange={num("stallFailoverWindowSeconds", 2, 60)} />
      </Field>
      <Field id="grab-ceiling" label={<>{t("settings.grab.ceiling.label")} <Locked locked={locked("grab.stallFailoverCeilingSeconds")} /></>} hint={t("settings.grab.ceiling.hint")}>
        <Input id="grab-ceiling" type="number" min={5} max={120} className="font-mono" disabled={locked("grab.stallFailoverCeilingSeconds")} value={g.stallFailoverCeilingSeconds} onChange={num("stallFailoverCeilingSeconds", 5, 120)} />
      </Field>
    </PanelFrame>
  );
}
