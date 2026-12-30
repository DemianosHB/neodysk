import { Trans, useTranslation } from "react-i18next";
import { AdvancedSettings, Field, SettingsPanel, Status, Toggle } from "../../ui";
import { useTuning } from "./advanced";
import { PerformanceSettings } from "../performance";
import { Section } from "./nav";
import { PreviewedInput } from "../../components/secret-field";
import { useSettingsForm } from "./form";

export function MountSettings() {
  const { t } = useTranslation();
  const { category, draft, fieldError, label, locked, patch, previewChange, saved, status } = useSettingsForm();
  const advanced = useTuning({ "mount-epoch-times": "mount.epoch_times" });
  return (
    <Section category={category}>
      <SettingsPanel>
        {status && (
          <div className="space-y-0.5">
            <Status tone={!status.mount.enabled ? "muted" : status.mount.mounted ? "success" : "warning"}>
              <span className="font-medium">
                {!status.mount.enabled
                  ? t("settings.mount.status_off")
                  : status.mount.mounted
                    ? t("settings.mount.status_mounted")
                    : t("settings.mount.status_unmounted")}
              </span>
            </Status>
            {status.mount.reason && (
              <p lang="en" className="text-muted-foreground text-xs">
                {status.mount.reason}
              </p>
            )}
          </div>
        )}
        <Toggle
          id="mount-fuse"
          label={label(t("settings.mount.fuse"), "mount.fuse")}
          hint={t("settings.mount.fuse_hint")}
          disabled={locked("mount.fuse")}
          checked={draft.mount.fuse}
          onChange={(fuse) => patch("mount", { fuse })}
        />
        <Field
          id="mount-dir"
          label={label(t("settings.mount.dir"), "mount.dir")}
          hint={t("settings.mount.dir_hint")}
          error={fieldError("mount.dir")}
        >
          <PreviewedInput
            id="mount-dir"
            saved={saved.mount.dir}
            locked={locked("mount.dir")}
            onPreview={(mount_dir) => previewChange({ mount_dir })}
          />
        </Field>
      </SettingsPanel>
      <AdvancedSettings {...advanced}>
        <SettingsPanel>
          <Toggle
            id="mount-epoch-times"
            label={label(t("settings.mount.epoch"), "mount.epoch_times")}
            hint={<Trans i18nKey="settings.mount.epoch_hint" components={{ code: <code /> }} />}
            disabled={locked("mount.epoch_times")}
            checked={draft.mount.epoch_times}
            onChange={(epoch_times) => patch("mount", { epoch_times })}
          />
        </SettingsPanel>
      </AdvancedSettings>
    </Section>
  );
}

export function PerformanceSection() {
  const { category, draft, invalid, locked, patch, setDraft } = useSettingsForm();
  return (
    <Section category={category}>
      <PerformanceSettings
        value={draft.performance}
        locked={locked}
        invalid={invalid}
        onChange={(performance) => setDraft((d) => (d ? { ...d, performance } : d))}
        limit={draft.network.download_limit_mb_per_s ?? null}
        onLimit={(download_limit_mb_per_s) => patch("network", { download_limit_mb_per_s })}
        connections={draft.network.max_connections ?? null}
        onConnections={(max_connections) => patch("network", { max_connections })}
      />
    </Section>
  );
}
