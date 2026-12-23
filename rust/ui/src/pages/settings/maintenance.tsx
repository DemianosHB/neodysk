import { useTranslation } from "react-i18next";
import { TriangleAlert } from "lucide-react";
import { BackupsPanel } from "../../backups";
import { MaintenancePanel } from "../../maintenance";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Locked, SettingsPanel, Toggle } from "../../ui";
import { categoryDescriptions, categoryTitles, same } from "./model";
import { Section } from "./nav";
import { useSettingsForm } from "./form";

export function BackupsSettings() {
  const { t } = useTranslation();
  const { category, draft, locked, setDraft } = useSettingsForm();
  return (
    <BackupsPanel
      title={t(categoryTitles[category.slug])}
      description={t(categoryDescriptions[category.slug])}
      value={draft.maintenance}
      locked={locked}
      onChange={(maintenance) => setDraft((d) => (d ? { ...d, maintenance } : d))}
    />
  );
}

export function MaintenanceSettings() {
  const { category, draft, invalid, locked, save, saved, setDraft } = useSettingsForm();
  return (
    <Section category={category}>
      <MaintenancePanel
        value={draft.maintenance}
        locked={locked}
        invalid={invalid}
        // While a save runs, what the server holds is not known, so the jobs wait then too.
        unreadScopeDirty={
          save.isPending ||
          draft.maintenance.unread_days !== saved.maintenance.unread_days ||
          !same(draft.maintenance.unread_categories, saved.maintenance.unread_categories)
        }
        recoveryBudgetDirty={save.isPending || draft.maintenance.recovery_download_mb !== saved.maintenance.recovery_download_mb}
        onChange={(maintenance) => setDraft((d) => (d ? { ...d, maintenance } : d))}
      />
    </Section>
  );
}

export function ExperimentsSettings() {
  const { t } = useTranslation();
  const { category, draft, locked, setDraft, view } = useSettingsForm();
  return (
    <Section category={category}>
      <Alert>
        <TriangleAlert className="text-warning-text" />
        <AlertDescription>{t("settings.experiments.unfinished_warning")}</AlertDescription>
      </Alert>
      <SettingsPanel>
        {view.experiments.map((e) => {
          const forced = view.env_experiments.includes(e.name);
          return (
            <Toggle
              key={e.name}
              id={`experiment-${e.name}`}
              label={
                <>
                  {/* Experiment titles and descriptions come from the server. */}
                  <span lang="en">{e.title}</span>
                  <Locked locked={forced || locked("experiments")} />
                </>
              }
              hint={<span lang="en">{e.description}</span>}
              disabled={forced || locked("experiments")}
              checked={forced || draft.experiments.includes(e.name)}
              onChange={(on) =>
                setDraft((d) =>
                  d
                    ? {
                        ...d,
                        // Catalog order, so switching one off and on again leaves nothing to save.
                        experiments: view.experiments
                          .map((x) => x.name)
                          .filter((n) => (n === e.name ? on : d.experiments.includes(n))),
                      }
                    : d,
                )
              }
            />
          );
        })}
      </SettingsPanel>
    </Section>
  );
}
