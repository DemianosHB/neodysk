import { useTranslation } from "react-i18next";
import { PLACEHOLDERS, SAMPLE, renderTemplate } from "../lib/label-template";
import { Field, FieldGroup } from "../ui";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";

/** The templates of one profile's stream labels, with a preview (#1382). */
export function ProfileLabelFields({ name, description, onChange }: { name: string; description: string; onChange: (patch: { streamNameTemplate?: string; streamDescriptionTemplate?: string }) => void }) {
  const { t } = useTranslation();
  const preview = [
    { label: t("settings.profiles.labels.name"), text: renderTemplate(name, SAMPLE) },
    { label: t("settings.profiles.labels.description"), text: renderTemplate(description, SAMPLE) },
  ];
  return (
    <FieldGroup title={t("settings.profiles.labels.title")}>
      <p className="text-muted-foreground text-sm">{t("settings.profiles.labels.hint")}</p>
      <p className="text-muted-foreground font-mono text-xs break-words">{PLACEHOLDERS.map((p) => `{${p}}`).join(" ")}</p>
      <Field id="prof-label-name" label={t("settings.profiles.labels.name")} hint={t("settings.profiles.labels.empty")}>
        <Input id="prof-label-name" maxLength={200} value={name} onChange={(e) => onChange({ streamNameTemplate: e.target.value })} />
      </Field>
      {name && !name.includes("{resolution}") && (
        <p role="status" className="text-sm text-amber-700 dark:text-amber-400">
          {t("settings.profiles.labels.no_resolution")}
        </p>
      )}
      <Field id="prof-label-description" label={t("settings.profiles.labels.description")} hint={t("settings.profiles.labels.empty")}>
        <Textarea id="prof-label-description" maxLength={2000} rows={4} value={description} onChange={(e) => onChange({ streamDescriptionTemplate: e.target.value })} />
      </Field>
      {(name || description) && (
        <div className="rounded-md border px-3 py-2 text-sm" aria-label={t("settings.profiles.labels.preview")} role="group">
          <p className="text-muted-foreground text-xs">{t("settings.profiles.labels.preview")}</p>
          {preview.map(
            ({ label, text }) =>
              text && (
                <p key={label} className="mt-2 whitespace-pre-wrap break-all">
                  {text}
                </p>
              ),
          )}
        </div>
      )}
    </FieldGroup>
  );
}
