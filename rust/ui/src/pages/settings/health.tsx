import { Trans, useTranslation } from "react-i18next";
import { Link } from "react-router";
import { pct } from "../../format";
import { type Settings as Doc } from "../../settings";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Slider } from "@/components/ui/slider";
import { AdvancedSettings, Field, SettingsPanel, Toggle } from "../../ui";
import { useTuning } from "./advanced";
import { bucketVisibility } from "../../par2-bucket";
import { BucketSettings } from "../par2-bucket";
import { CategoryHealthRules } from "./health-categories";
import { Section } from "./nav";
import { inlineLink } from "./model";
import { useSettingsForm } from "./form";

export function HealthSettings() {
  const { t } = useTranslation();
  const { bucket, bucketCheck, bucketTest, category, dirty, draft, fieldError, label, locked, patch, view } = useSettingsForm();
  const bucketView = bucketVisibility(view);
  const advanced = useTuning({
    "health-percent": "health.check_percent",
    "health-par2-repair": "health.par2_repair",
  });
  return (
    <Section category={category}>
      <SettingsPanel title={t("settings.health.checks")}>
        <Toggle
          id="health-enabled"
          label={label(t("settings.health.routine"), "health.enabled")}
          hint={t("settings.health.routine_hint")}
          disabled={locked("health.enabled")}
          checked={draft.health.enabled}
          onChange={(enabled) => patch("health", { enabled })}
        />
        <Toggle
          id="health-media"
          label={label(t("settings.health.media"), "health.media_probe", {
            about: t("settings.health.media_about"),
            text: t("settings.health.media_tip"),
          })}
          hint={t("settings.health.media_hint")}
          disabled={locked("health.media_probe")}
          checked={draft.health.media_probe}
          onChange={(media_probe) => patch("health", { media_probe })}
        />
      </SettingsPanel>
      <SettingsPanel title={t("settings.health.repair")}>
        <Toggle
          id="health-repair"
          label={label(t("settings.health.auto_repair"), "health.auto_repair")}
          hint={t("settings.health.auto_repair_hint")}
          disabled={locked("health.auto_repair")}
          checked={draft.health.auto_repair}
          onChange={(auto_repair) => patch("health", { auto_repair })}
        />
        {draft.health.auto_repair && (
          <Field
            id="health-unowned"
            layout="row"
            label={label(t("settings.health.unowned"), "health.unowned_action")}
            hint={t("settings.health.unowned_hint")}
          >
            <Select
              disabled={locked("health.unowned_action")}
              value={draft.health.unowned_action}
              onValueChange={(v) => patch("health", { unowned_action: v as Doc["health"]["unowned_action"] })}
            >
              <SelectTrigger id="health-unowned" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="delete">{t("settings.health.unowned_delete")}</SelectItem>
                <SelectItem value="action_needed">{t("settings.health.unowned_keep")}</SelectItem>
              </SelectContent>
            </Select>
          </Field>
        )}
        <Toggle
          id="health-tolerance"
          label={label(t("settings.health.tolerance"), "health.degraded_tolerance")}
          hint={t("settings.health.tolerance_hint")}
          disabled={locked("health.degraded_tolerance")}
          checked={draft.health.degraded_tolerance}
          onChange={(degraded_tolerance) => patch("health", { degraded_tolerance })}
        />
      </SettingsPanel>
      <SettingsPanel title={t("settings.health.categories.title")}>
        <div id="health-categories" className="p-4">
          <CategoryHealthRules
            categories={draft.sab.categories}
            rules={draft.health.categories}
            disabled={locked("health.categories")}
            onChange={(categories) => patch("health", { categories })}
          />
        </div>
      </SettingsPanel>
      <AdvancedSettings summary={t("settings.health.advanced")} {...advanced}>
        <SettingsPanel>
          <Field
            id="health-percent"
            layout="row"
            label={
              <span className="flex w-full flex-wrap items-center justify-between gap-2">
                {label(t("settings.health.sample"), "health.check_percent")}
                <span className="font-mono tabular-nums">
                  {draft.health.check_percent === 100 ? t("settings.every_segment") : pct(draft.health.check_percent)}
                </span>
              </span>
            }
            hint={t("settings.health.sample_hint")}
            error={fieldError("health.check_percent")}
          >
            <Slider
              id="health-percent"
              aria-label={t("settings.health.sample")}
              aria-valuetext={draft.health.check_percent === 100 ? t("settings.every_segment") : pct(draft.health.check_percent)}
              min={5}
              max={100}
              step={5}
              disabled={locked("health.check_percent")}
              value={[draft.health.check_percent]}
              onValueChange={([check_percent]) => patch("health", { check_percent })}
            />
          </Field>
          <Toggle
            id="health-par2-repair"
            label={label(t("settings.health.par2_repair"), "health.par2_repair")}
            hint={
              <>
                {t("settings.health.par2_repair_hint")}
                {bucketView === "link" && (
                  <span className="mt-1 block">
                    <Trans
                      i18nKey="settings.health.par2_storage"
                      components={{ settings_link: <Link className={inlineLink} to="/settings/experiments" /> }}
                    />
                  </span>
                )}
              </>
            }
            disabled={locked("health.par2_repair")}
            checked={draft.health.par2_repair}
            onChange={(par2_repair) => patch("health", { par2_repair })}
          />
        </SettingsPanel>
      </AdvancedSettings>
      {bucketView === "settings" && (
        <BucketSettings
          view={view}
          draft={draft.par2_bucket}
          repairOn={draft.health.par2_repair}
          gate={bucket}
          check={bucketCheck}
          locked={locked}
          dirty={dirty}
          saveError={(path) => fieldError(path)}
          testRef={bucketTest}
          onChange={(value) => patch("par2_bucket", value)}
        />
      )}
    </Section>
  );
}
