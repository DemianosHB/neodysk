// Watchtower behaviour (`watchtower.*`), part of the settings form. Sizes and times are stored in bytes and
// seconds and typed in larger units.

import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { AdvancedSettings, Field, SettingsPanel, SettingsSection, Toggle } from "../ui";
import { useSettingsForm } from "./settings/form";
import type { ForkSettings } from "../api/fork";
import { NumberInput, UnitInput } from "@/components/number-input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

type Wt = ForkSettings["watchtower"];
type NumberKey = { [K in keyof Wt]: Wt[K] extends number ? K : never }[keyof Wt];
type ChoiceKey = "ranking" | "seriesScope" | "seriesCapKeep";
type SwitchKey = "seasonBundles" | "seasonBundleFallback" | "autoThroughput" | "verboseLogging";

const MB = 1_000_000;
const GB = 1_000_000_000;
const MINUTE = 60;
/** The empty profile token: a select item cannot hold an empty value. */
const FIRST_PROFILE = "__first__";

/** Limits are in the unit the field is typed in; they follow the server's clamps. */
interface NumberField {
  key: NumberKey;
  id: string;
  label: string;
  hint: string;
  min: number;
  max?: number;
  unit?: number;
}

export function WatchtowerSettings({ title, description }: { title: string; description: string }) {
  const { t } = useTranslation();
  const { draft, patch } = useSettingsForm();
  const w = draft.watchtower;
  const set = (next: Partial<Wt>) => patch("watchtower", next);
  const profiles = draft.profiles.profiles;
  const stale = w.profileToken !== "" && !profiles.some((p) => p.token === w.profileToken);
  const [advanced, setAdvanced] = useState(false);
  const advancedRef = useRef<HTMLDivElement>(null);

  const quality: NumberField[] = [
    { key: "sizeFloorBytes", id: "wt-floor", label: t("settings.watchtower.floor_mb.label"), hint: t("settings.watchtower.floor_mb.hint"), min: 0, unit: MB },
    { key: "sizeCeilingBytes", id: "wt-ceiling", label: t("settings.watchtower.ceiling_gb.label"), hint: t("settings.watchtower.ceiling_gb.hint"), min: 0, unit: GB },
    { key: "minGrabs", id: "wt-grabs", label: t("settings.watchtower.min_grabs"), hint: t("settings.watchtower.min_grabs_hint"), min: 0 },
  ];

  const series: NumberField[] = [
    { key: "seriesRecentCount", id: "wt-recent", label: t("settings.watchtower.recent_per_series"), hint: t("settings.watchtower.recent_hint"), min: 1, max: 100 },
    { key: "seriesMaxEpisodes", id: "wt-maxep", label: t("settings.watchtower.max_per_series"), hint: t("settings.watchtower.max_hint"), min: 0, max: 1000 },
  ];

  const advancedFields: NumberField[] = [
    { key: "shortlistDepth", id: "wt-depth", label: t("settings.watchtower.backups.label"), hint: t("settings.watchtower.backups.hint"), min: 1, max: 5 },
    { key: "grabCapPerResolve", id: "wt-grabcap", label: t("settings.watchtower.downloads_per_search.label"), hint: t("settings.watchtower.downloads_per_search.hint"), min: 1, max: 10 },
    { key: "verifySampleCount", id: "wt-sample", label: t("settings.watchtower.verify_samples"), hint: t("settings.watchtower.verify_samples_hint"), min: 1, max: 20 },
    { key: "verifyTimeoutSeconds", id: "wt-vtimeout", label: t("settings.watchtower.verify_timeout"), hint: t("settings.watchtower.verify_timeout_hint"), min: 2, max: 120 },
    { key: "dailyResolveBudget", id: "wt-budget", label: t("settings.watchtower.daily_searches.label"), hint: t("settings.watchtower.daily_searches.hint"), min: 0 },
    { key: "syncIntervalSeconds", id: "wt-sync", label: t("settings.watchtower.sync_minutes.label"), hint: t("settings.watchtower.sync_minutes.hint"), min: 1, max: 1440, unit: MINUTE },
    { key: "keepfreshBaseSeconds", id: "wt-keep-base", label: t("settings.watchtower.recheck_first.label"), hint: t("settings.watchtower.recheck_first.hint"), min: 1, max: 1440, unit: MINUTE },
    { key: "keepfreshMaxSeconds", id: "wt-keep-max", label: t("settings.watchtower.recheck_longest.label"), hint: t("settings.watchtower.recheck_longest.hint"), min: 1, unit: MINUTE },
    { key: "unavailableRetrySeconds", id: "wt-retry", label: t("settings.watchtower.retry_minutes.label"), hint: t("settings.watchtower.retry_minutes.hint"), min: 10, max: 10_080, unit: MINUTE },
  ];

  const numbers = (fields: NumberField[]) =>
    fields.map((f) => (
      <Field key={f.key} id={f.id} label={f.label} hint={f.hint} layout="row">
        {f.unit ? (
          <UnitInput id={f.id} unit={f.unit} min={f.min} max={f.max} value={w[f.key]} onChange={(v) => set({ [f.key]: v })} />
        ) : (
          <NumberInput id={f.id} min={f.min} max={f.max} value={w[f.key]} onChange={(v) => set({ [f.key]: v })} />
        )}
      </Field>
    ));

  const choice = (key: ChoiceKey, id: string, label: string, hint: string, options: [string, string][]) => (
    <Field id={id} label={label} hint={hint} layout="row">
      <Select value={w[key]} onValueChange={(v) => set({ [key]: v })}>
        <SelectTrigger id={id} className="w-full">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {options.map(([value, text]) => (
            <SelectItem key={value} value={value}>
              {text}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
    </Field>
  );

  const toggle = (key: SwitchKey, id: string, label: string, hint: string) => (
    <Toggle id={id} label={label} hint={hint} checked={w[key]} onChange={(on) => set({ [key]: on })} />
  );

  return (
    <SettingsSection title={title} description={description}>
      <div className="space-y-6">
        <SettingsPanel>
          <Toggle id="wt-enabled" label={t("settings.watchtower.enabled")} hint={t("settings.watchtower.enabled_hint")} checked={w.enabled} onChange={(enabled) => set({ enabled })} />
        </SettingsPanel>
        <SettingsPanel title={t("settings.watchtower.group.profile")}>
          <Field
            id="wt-profile"
            label={t("settings.watchtower.search_profile.label")}
            hint={t("settings.watchtower.search_profile.hint")}
            error={stale ? t("settings.watchtower.search_profile.missing") : undefined}
            layout="row"
          >
            <Select value={w.profileToken || FIRST_PROFILE} onValueChange={(v) => set({ profileToken: v === FIRST_PROFILE ? "" : v })}>
              <SelectTrigger id="wt-profile" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value={FIRST_PROFILE}>{t("settings.watchtower.search_profile.first")}</SelectItem>
                {profiles.map((p) => (
                  <SelectItem key={p.token} value={p.token}>
                    {p.name || p.token}
                  </SelectItem>
                ))}
                {stale && <SelectItem value={w.profileToken}>{t("settings.watchtower.search_profile.deleted")}</SelectItem>}
              </SelectContent>
            </Select>
          </Field>
        </SettingsPanel>
        <SettingsPanel title={t("settings.watchtower.group.quality")}>
          {choice("ranking", "wt-ranking", t("settings.watchtower.ranking.label"), t("settings.watchtower.ranking.hint"), [
            ["watchdog", t("settings.watchtower.ranking.watchdog")],
            ["largest", t("settings.watchtower.ranking.largest")],
          ])}
          {numbers(quality)}
        </SettingsPanel>
        <SettingsPanel title={t("settings.watchtower.group.series")}>
          {choice("seriesScope", "wt-scope", t("settings.watchtower.scope.label"), t("settings.watchtower.scope.hint"), [
            ["latest-season", t("watchtower.scope.latest_season")],
            ["first-season", t("watchtower.scope.first_season")],
            ["all-aired", t("settings.watchtower.scope.all_aired")],
            ["recent", t("watchtower.scope.recent")],
            ["off", t("watchtower.scope.off")],
          ])}
          {numbers(series)}
          {choice("seriesCapKeep", "wt-capkeep", t("settings.watchtower.cap_keep.label"), t("settings.watchtower.cap_keep.hint"), [
            ["newest", t("settings.watchtower.cap_keep.newest")],
            ["oldest", t("settings.watchtower.cap_keep.oldest")],
          ])}
          {toggle("seasonBundles", "wt-bundles", t("settings.watchtower.season_bundles"), t("settings.watchtower.season_bundles_hint"))}
          {toggle("seasonBundleFallback", "wt-fallback", t("settings.watchtower.episode_fallback.label"), t("settings.watchtower.episode_fallback.hint"))}
        </SettingsPanel>
        <AdvancedSettings
          summary={t("settings.watchtower.advanced")}
          open={advanced}
          // A field that would refuse the save stays in view.
          onOpenChange={(open) => setAdvanced(open || !!advancedRef.current?.querySelector(":invalid"))}
        >
          <div ref={advancedRef}>
            <SettingsPanel>
              {numbers(advancedFields)}
              {toggle("autoThroughput", "wt-throughput", t("settings.watchtower.auto_throughput"), t("settings.watchtower.auto_throughput_hint"))}
              {toggle("verboseLogging", "wt-logging", t("settings.watchtower.verbose_logging"), t("settings.watchtower.verbose_logging_hint"))}
            </SettingsPanel>
          </div>
        </AdvancedSettings>
      </div>
    </SettingsSection>
  );
}
