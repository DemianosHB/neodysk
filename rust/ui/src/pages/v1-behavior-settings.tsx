import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { api, body } from "../api/client";
import { Button } from "@/components/ui/button";
import { AdvancedSettings, Field, Locked, SettingsPanel, SettingsSection, Toggle } from "../ui";
import { useSettingsForm } from "./settings/form";
import { SecretField } from "../components/secret-field";
import { advancedDefaults, changedFrom, settingsIndex } from "./settings/settings-index";
import { NumberInput } from "@/components/number-input";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";

/** What the panels below share: the draft of the settings page and the env-lock lookup. */
function usePanel() {
  const { draft, patch, view, fieldError, rejected, secrets } = useSettingsForm();
  // `locked` paths come from INFINIDYSK__ env vars; match casing-insensitively (snake vs camel).
  const norm = (p: string) => p.replace(/_/g, "").toLowerCase();
  const locked = (path: string) =>
    view.locked.some((l) => {
      const n = norm(l);
      const p = norm(path);
      return n === p || p.startsWith(`${n}.`) || n.startsWith(`${p}.`);
    });
  /** What a closed "Advanced settings" section of `prefix` shows, and when it may not be closed. */
  const advanced = (prefix: string) => {
    const paths = Object.keys(advancedDefaults).filter((path) => path.startsWith(prefix));
    return {
      anchors: settingsIndex.flatMap((s) => (s.path && s.anchor && paths.includes(s.path) ? [s.anchor] : [])),
      changed: changedFrom(advancedDefaults, draft, prefix),
      keepOpen: paths.some((path) => locked(path) || rejected(path)),
    };
  };
  return { draft, patch, locked, fieldError, advanced, secrets };
}

function PanelFrame({ title, description, children }: SectionProps & { children: ReactNode }) {
  return (
    <SettingsSection title={title} description={description}>
      <SettingsPanel>{children}</SettingsPanel>
    </SettingsSection>
  );
}

type SectionProps = { title: string; description: string };

/** Has the server ask `AvailNZB` for a key and save it, so it is stored at once. */
function CreateAvailabilityKey() {
  const { t } = useTranslation();
  const queryClient = useQueryClient();
  const create = useMutation({
    mutationFn: () => body(api.POST("/api/v1/search/availability-key")),
    // The draft follows the refetched settings, so other edits on the page stay.
    onSuccess: () => queryClient.invalidateQueries({ queryKey: ["settings"] }),
  });
  return (
    <div className="space-y-1">
      <Button type="button" variant="outline" size="sm" disabled={create.isPending} onClick={() => create.mutate()}>
        {t("settings.search.availability_key.create")}
      </Button>
      <p className="text-muted-foreground text-xs">{t("settings.search.availability_key.create_hint")}</p>
      {create.error && (
        <p role="alert" lang="en" className="text-destructive text-sm">
          {create.error.message}
        </p>
      )}
    </div>
  );
}

/** Repair settings (`repair.*`): read-ahead repair window for active streams. */
export function RepairSettings({ title, description }: SectionProps) {
  const { t } = useTranslation();
  const { draft, patch: patchDraft, locked, fieldError } = usePanel();
  const r = draft.repair;
  const patch = (next: Partial<typeof r>) => patchDraft("repair", next);
  return (
    <PanelFrame title={title} description={description}>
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
        error={fieldError("repair.readahead_window_seconds")}
      >
        <NumberInput
          id="repair-readahead-window"
          min={5}
          max={600}
          className="font-mono"
          disabled={locked("repair.readahead_window_seconds")}
          value={r.readahead_window_seconds}
          onChange={(value) => patch({ readahead_window_seconds: value })}
        />
      </Field>
    </PanelFrame>
  );
}

/** Search settings (`search.*`): exclude patterns and user agents. */
export function SearchSettings({ title, description }: SectionProps) {
  const { t } = useTranslation();
  const { draft, patch: patchDraft, locked, secrets } = usePanel();
  const s = draft.search;
  const patch = (next: Partial<typeof s>) => patchDraft("search", next);
  return (
    <PanelFrame title={title} description={description}>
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
      <Toggle id="search-merge" label={<>{t("settings.search.merge.label")} <Locked locked={locked("search.merge_identical_releases")} /></>} hint={t("settings.search.merge.hint")} checked={s.merge_identical_releases} disabled={locked("search.merge_identical_releases")} onChange={(merge_identical_releases) => patch({ merge_identical_releases })} />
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
      <SecretField
        id="search-tmdb-key"
        label={t("settings.search.tmdb_key.label")}
        copyLabel={t("settings.search.tmdb_key.copy")}
        hint={t("settings.search.tmdb_key.hint")}
        noAutofill
        value={s.tmdb_api_key}
        saving={secrets.saving}
        locked={locked("search.tmdb_api_key")}
        onChange={(tmdb_api_key) => patch({ tmdb_api_key })}
      />
      <Toggle
        id="search-availability-read"
        label={<>{t("settings.search.availability_read.label")} <Locked locked={locked("search.availability_read")} /></>}
        hint={t("settings.search.availability_read.hint")}
        checked={s.availability_read}
        disabled={locked("search.availability_read")}
        onChange={(on) => patch({ availability_read: on })}
      />
      <Toggle
        id="search-availability-report"
        label={<>{t("settings.search.availability_report.label")} <Locked locked={locked("search.availability_report")} /></>}
        hint={t("settings.search.availability_report.hint")}
        checked={s.availability_report}
        disabled={locked("search.availability_report")}
        onChange={(on) => patch({ availability_report: on })}
      />
      <SecretField
        id="search-availability-key"
        label={t("settings.search.availability_key.label")}
        copyLabel={t("settings.search.availability_key.copy")}
        hint={t("settings.search.availability_key.hint")}
        noAutofill
        value={s.availability_api_key}
        saving={secrets.saving}
        locked={locked("search.availability_api_key")}
        onChange={(availability_api_key) => patch({ availability_api_key })}
      />
      {!s.availability_api_key && !locked("search.availability_api_key") && <CreateAvailabilityKey />}
      <Field
        id="search-availability-url"
        label={<>{t("settings.search.availability_url.label")} <Locked locked={locked("search.availability_url")} /></>}
        hint={t("settings.search.availability_url.hint")}
      >
        <Input
          id="search-availability-url"
          className="font-mono"
          disabled={locked("search.availability_url")}
          value={s.availability_url}
          onChange={(e) => patch({ availability_url: e.target.value })}
        />
      </Field>
      <Field
        id="search-result-cache"
        label={<>{t("settings.search.result_cache.label")} <Locked locked={locked("search.result_cache_seconds")} /></>}
        hint={t("settings.search.result_cache.hint")}
      >
        <NumberInput
          id="search-result-cache"
          min={0}
          max={300}
          className="font-mono"
          disabled={locked("search.result_cache_seconds")}
          value={s.result_cache_seconds}
          onChange={(value) => patch({ result_cache_seconds: value })}
        />
      </Field>
    </PanelFrame>
  );
}

/** Preflight settings (`preflight.*`): background verification of candidates. */
export function PreflightSettings({ title, description }: SectionProps) {
  const { t } = useTranslation();
  const { draft, patch: patchDraft, locked, advanced } = usePanel();
  const p = draft.preflight;
  const patch = (next: Partial<typeof p>) => patchDraft("preflight", next);
  const num =
    (key: "maxAttempts" | "ttlSeconds" | "indexerMaxWaitSeconds" | "parallelChecks" | "streamWaitMs" | "streamDeadlineMs") =>
    (value: number) =>
      patch({ [key]: value } as Partial<typeof p>);
  return (
    <SettingsSection title={title} description={description}>
      <SettingsPanel>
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
      <Field id="preflight-max-attempts" label={<>{t("settings.preflight.max_attempts.label")} <Locked locked={locked("preflight.maxAttempts")} /></>} hint={t("settings.preflight.max_attempts.hint_v2")}>
        <NumberInput id="preflight-max-attempts" min={1} max={50} className="font-mono" disabled={locked("preflight.maxAttempts")} value={p.maxAttempts} onChange={num("maxAttempts")} />
      </Field>
      <Field id="preflight-parallel-checks" label={<>{t("settings.preflight.parallel_checks.label")} <Locked locked={locked("preflight.parallelChecks")} /></>} hint={t("settings.preflight.parallel_checks.hint")}>
        <NumberInput id="preflight-parallel-checks" min={1} max={10} className="font-mono" disabled={locked("preflight.parallelChecks")} value={p.parallelChecks} onChange={num("parallelChecks")} />
      </Field>
      </SettingsPanel>
      <AdvancedSettings summary={t("settings.preflight.advanced")} {...advanced("preflight.")}>
        <SettingsPanel>
      <Field id="preflight-ttl" label={<>{t("settings.preflight.ttl.label")} <Locked locked={locked("preflight.ttlSeconds")} /></>} hint={t("settings.preflight.ttl.hint")}>
        <NumberInput id="preflight-ttl" min={10} max={1800} className="font-mono" disabled={locked("preflight.ttlSeconds")} value={p.ttlSeconds} onChange={num("ttlSeconds")} />
      </Field>
      <Field id="preflight-indexer-wait" label={<>{t("settings.preflight.indexer_wait.label")} <Locked locked={locked("preflight.indexerMaxWaitSeconds")} /></>} hint={t("settings.preflight.indexer_wait.hint")}>
        <NumberInput id="preflight-indexer-wait" min={0} max={120} className="font-mono" disabled={locked("preflight.indexerMaxWaitSeconds")} value={p.indexerMaxWaitSeconds} onChange={num("indexerMaxWaitSeconds")} />
      </Field>
      <Field id="preflight-stream-wait" label={<>{t("settings.preflight.stream_wait.label")} <Locked locked={locked("preflight.streamWaitMs")} /></>} hint={t("settings.preflight.stream_wait.hint")}>
        <NumberInput id="preflight-stream-wait" min={0} max={5000} className="font-mono" disabled={locked("preflight.streamWaitMs")} value={p.streamWaitMs} onChange={num("streamWaitMs")} />
      </Field>
      <Field id="preflight-stream-deadline" label={<>{t("settings.preflight.stream_deadline.label")} <Locked locked={locked("preflight.streamDeadlineMs")} /></>} hint={t("settings.preflight.stream_deadline.hint")}>
        <NumberInput id="preflight-stream-deadline" min={1000} max={5500} className="font-mono" disabled={locked("preflight.streamDeadlineMs")} value={p.streamDeadlineMs} onChange={num("streamDeadlineMs")} />
      </Field>
        </SettingsPanel>
      </AdvancedSettings>
    </SettingsSection>
  );
}

/** Playback settings (`play.*`): candidate selection, verification and failover. */
export function PlaySettings({ title, description }: SectionProps) {
  const { t } = useTranslation();
  const { draft, patch: patchDraft, locked, advanced } = usePanel();
  const p = draft.play;
  const patch = (next: Partial<typeof p>) => patchDraft("play", next);
  const num =
    (key: "verifySampleCount" | "totalBudgetSeconds" | "archiveInspectTimeoutSeconds" | "archiveInspectTimeoutSecondsPerGb" | "nzbFetchTimeoutSeconds" | "hedgeDelaySeconds" | "maxCandidates" | "maxConnectionsPerStream" | "maxAttempts" | "stallNegativeMarkingMinutes" | "candidateNegativeCacheMinutes" | "resolutionCacheTtlHours" | "libraryFailoverPerHour") =>
    (value: number) =>
      patch({ [key]: value } as Partial<typeof p>);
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
      <NumberInput id={id} min={min} max={max} className="font-mono" disabled={locked(path)} value={value} onChange={num(key)} />
    </Field>
  );
  return (
    <SettingsSection title={title} description={description}>
      <SettingsPanel>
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
        "play-max-connections",
        "play.maxConnectionsPerStream",
        t("settings.play.max_connections_per_stream.label"),
        t("settings.play.max_connections_per_stream.hint"),
        "maxConnectionsPerStream",
        0,
        1000,
        p.maxConnectionsPerStream,
      )}
      <Toggle id="play-prefer-subtitles" label={<>{t("settings.play.subtitles.label")} <Locked locked={locked("play.preferSubtitles")} /></>} hint={t("settings.play.subtitles.hint")} checked={p.preferSubtitles} disabled={locked("play.preferSubtitles")} onChange={(on) => patch({ preferSubtitles: on })} />
      <Toggle id="play-watchdog" label={<>{t("settings.play.watchdog.label")} <Locked locked={locked("play.watchdogEnabled")} /></>} hint={t("settings.play.watchdog.hint")} checked={p.watchdogEnabled} disabled={locked("play.watchdogEnabled")} onChange={(on) => patch({ watchdogEnabled: on })} />
      <Toggle id="play-next-episode" label={<>{t("settings.play.next_episode.label")} <Locked locked={locked("play.prepareNextEpisode")} /></>} hint={t("settings.play.next_episode.hint")} checked={p.prepareNextEpisode} disabled={locked("play.prepareNextEpisode")} onChange={(on) => patch({ prepareNextEpisode: on })} />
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
      </SettingsPanel>
      <AdvancedSettings summary={t("settings.play.advanced")} {...advanced("play.")}>
        <Field
          id="play-binge-group"
          label={<>{t("settings.play.binge_group.label")} <Locked locked={locked("play.bingeGroup")} /></>}
          hint={t("settings.play.binge_group.hint")}
        >
          <Select value={p.bingeGroup} onValueChange={(v) => patch({ bingeGroup: v })} disabled={locked("play.bingeGroup")}>
            <SelectTrigger id="play-binge-group"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value="resolution">{t("settings.play.binge_group.resolution")}</SelectItem>
              <SelectItem value="release_group">{t("settings.play.binge_group.release_group")}</SelectItem>
              <SelectItem value="indexer">{t("settings.play.binge_group.indexer")}</SelectItem>
            </SelectContent>
          </Select>
        </Field>
        <SettingsPanel>
      {numField(
        "play-verify-samples",
        "play.verifySampleCount",
        t("settings.play.samples.label"),
        t("settings.play.samples.hint_v2"),
        "verifySampleCount",
        1,
        10,
        p.verifySampleCount,
      )}
      {numField(
        "play-budget",
        "play.totalBudgetSeconds",
        t("settings.play.budget.label"),
        t("settings.play.budget.hint_v2"),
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
        "play-max-candidates",
        "play.maxCandidates",
        t("settings.play.max_candidates.label"),
        t("settings.play.max_candidates.hint_v2"),
        "maxCandidates",
        1,
        10,
        p.maxCandidates,
      )}
      {numField(
        "play-max-attempts",
        "play.maxAttempts",
        t("settings.play.max_attempts.label"),
        t("settings.play.max_attempts.hint_v2"),
        "maxAttempts",
        1,
        200,
        p.maxAttempts,
      )}
      {numField(
        "play-library-failover",
        "play.libraryFailoverPerHour",
        t("settings.play.library_failover.label"),
        t("settings.play.library_failover.hint"),
        "libraryFailoverPerHour",
        0,
        60,
        p.libraryFailoverPerHour,
      )}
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
        t("settings.play.stall_marking_lifetime.hint_v2"),
        "stallNegativeMarkingMinutes",
        1,
        1440,
        p.stallNegativeMarkingMinutes,
      )}
      {numField(
        "play-neg-cache",
        "play.candidateNegativeCacheMinutes",
        t("settings.play.negative_cache.label"),
        t("settings.play.negative_cache.hint_v2"),
        "candidateNegativeCacheMinutes",
        1,
        1440,
        p.candidateNegativeCacheMinutes,
      )}
      {numField(
        "play-res-cache",
        "play.resolutionCacheTtlHours",
        t("settings.play.resolution_cache.label"),
        t("settings.play.resolution_cache.hint_v2"),
        "resolutionCacheTtlHours",
        1,
        720,
        p.resolutionCacheTtlHours,
      )}
        </SettingsPanel>
      </AdvancedSettings>
    </SettingsSection>
  );
}

/** Stall failover settings (`grab.*`): what happens when a chosen candidate stalls during playback. */
export function GrabSettings({ title, description }: SectionProps) {
  const { t } = useTranslation();
  const { draft, patch: patchDraft, locked } = usePanel();
  const g = draft.grab;
  const patch = (next: Partial<typeof g>) => patchDraft("grab", next);
  const num = (key: "stallFailoverWindowSeconds" | "stallFailoverCeilingSeconds") => (value: number) =>
    patch({ [key]: value } as Partial<typeof g>);
  return (
    <PanelFrame title={title} description={description}>
      <Toggle
        id="grab-stall-failover"
        label={<>{t("settings.grab.stall_failover.label")} <Locked locked={locked("grab.stallFailoverEnabled")} /></>}
        hint={t("settings.grab.stall_failover.hint")}
        checked={g.stallFailoverEnabled}
        disabled={locked("grab.stallFailoverEnabled")}
        onChange={(on) => patch({ stallFailoverEnabled: on })}
      />
      <Field id="grab-window" label={<>{t("settings.grab.window.label")} <Locked locked={locked("grab.stallFailoverWindowSeconds")} /></>} hint={t("settings.grab.window.hint")}>
        <NumberInput id="grab-window" min={2} max={60} className="font-mono" disabled={locked("grab.stallFailoverWindowSeconds")} value={g.stallFailoverWindowSeconds} onChange={num("stallFailoverWindowSeconds")} />
      </Field>
      <Field id="grab-ceiling" label={<>{t("settings.grab.ceiling.label")} <Locked locked={locked("grab.stallFailoverCeilingSeconds")} /></>} hint={t("settings.grab.ceiling.hint")}>
        <NumberInput id="grab-ceiling" min={5} max={120} className="font-mono" disabled={locked("grab.stallFailoverCeilingSeconds")} value={g.stallFailoverCeilingSeconds} onChange={num("stallFailoverCeilingSeconds")} />
      </Field>
    </PanelFrame>
  );
}
