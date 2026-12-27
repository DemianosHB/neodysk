import { useTranslation } from "react-i18next";
import { NumberInput } from "@/components/number-input";
import { MASK } from "../../settings";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { TagInput } from "@/components/ui/tag-input";
import { Field, SettingsPanel } from "../../ui";
import { Section } from "./nav";
import { CopyField, SecretField } from "../../components/secret-field";
import { useSettingsForm } from "./form";

export function DownloadClientSettings() {
  const { t } = useTranslation();
  const { address, addressHint, category, draft, fieldError, label, locked, patch, saved } = useSettingsForm();
  return (
    <Section category={category}>
      <SettingsPanel title={t("settings.sab.arr_connection")}>
        <CopyField
          id="sab-host"
          label={t("settings.sab.host")}
          copyLabel={t("settings.sab.copy_host")}
          value={address.hostname}
          hint={addressHint}
        />
        <CopyField
          id="sab-port"
          label={t("settings.sab.port")}
          copyLabel={t("settings.sab.copy_port")}
          value={address.port || (address.protocol === "https:" ? "443" : "80")}
        />
        <Field id="sab-ssl" layout="row" label={t("settings.sab.ssl")}>
          <Input id="sab-ssl" readOnly value={address.protocol === "https:" ? t("settings.sab.ssl_yes") : t("settings.sab.ssl_no")} />
        </Field>
        <CopyField
          id="sab-url-base"
          label={t("settings.sab.url_base")}
          copyLabel={t("settings.sab.copy_url_base")}
          value={address.pathname.replace(/\/+$/, "")}
          // The missing-value mark is the same in every language. i18next-instrument-ignore-next-line
          placeholder="–"
          hint={address.pathname.replace(/\/+$/, "") ? undefined : t("settings.sab.url_base_empty")}
        />
        <SecretField
          id="sab-key"
          label={t("settings.sab.api_key")}
          copyLabel={t("settings.sab.api_key_copy")}
          value={draft.sab.api_key}
          locked={locked("sab.api_key")}
          generate
          reveal={{ path: "sab.api_key", label: t("settings.sab.api_key_reveal") }}
          hint={t("settings.sab.api_key_hint")}
          onChange={(api_key) => patch("sab", { api_key })}
        />
      </SettingsPanel>
      <SettingsPanel title={t("settings.sab.streaming_access")}>
        <SecretField
          id="sab-unread-key"
          label={t("settings.sab.unread_key")}
          copyLabel={t("settings.sab.unread_key_copy")}
          value={draft.sab.unread_api_key}
          locked={locked("sab.unread_api_key")}
          generate
          reveal={{ path: "sab.unread_api_key", label: t("settings.sab.unread_key_reveal") }}
          hint={t("settings.sab.unread_key_use")}
          tip={{ about: t("settings.sab.unread_key_about"), text: t("settings.sab.unread_key_tip") }}
          error={fieldError("sab.unread_api_key", "sab.api_key")}
          action={
            draft.sab.unread_api_key === MASK && (
              <Button type="button" variant="outline" onClick={() => patch("sab", { unread_api_key: "" })}>
                {t("settings.sab.clear_key")}
              </Button>
            )
          }
          onChange={(unread_api_key) => patch("sab", { unread_api_key })}
        />
      </SettingsPanel>
      <SettingsPanel title={t("settings.sab.categories_scope")}>
        <Field
          id="categories"
          label={label(t("settings.sab.categories"), "sab.categories")}
          hint={t("settings.sab.categories_hint")}
        >
          <TagInput
            id="categories"
            disabled={locked("sab.categories")}
            value={draft.sab.categories}
            onChange={(categories) => patch("sab", { categories })}
          />
        </Field>
        <Field
          id="manual-category"
          layout="row"
          label={label(t("settings.sab.default_category"), "sab.manual_category")}
          hint={t("settings.sab.default_category_any_hint")}
          error={fieldError("sab.manual_category")}
        >
          <Select
            disabled={locked("sab.manual_category")}
            value={draft.sab.manual_category}
            onValueChange={(manual_category) => patch("sab", { manual_category })}
          >
            <SelectTrigger id="manual-category" className="w-full">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {[...new Set([saved.sab.manual_category, ...draft.sab.categories])].map((c) => (
                <SelectItem key={c} value={c}>
                  {c}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Field>
      </SettingsPanel>
      <SettingsPanel title={t("settings.sab_fallback.title")}>
        <p className="text-muted-foreground text-sm">{t("settings.sab_fallback.intro")}</p>
        <Field
          id="fallback-url"
          label={label(t("settings.sab_fallback.url"), "sab_fallback.url")}
          hint={t("settings.sab_fallback.url_hint")}
          error={fieldError("sab_fallback.url")}
        >
          <Input
            id="fallback-url"
            placeholder={t("settings.sab_fallback.url_placeholder")}
            disabled={locked("sab_fallback.url")}
            value={draft.sab_fallback.url}
            onChange={(e) => patch("sab_fallback", { url: e.target.value })}
          />
        </Field>
        <SecretField
          id="fallback-api-key"
          label={t("settings.sab_fallback.api_key")}
          copyLabel={t("settings.sab_fallback.api_key_copy")}
          value={draft.sab_fallback.api_key}
          locked={locked("sab_fallback.api_key")}
          noAutofill
          error={fieldError("sab_fallback.api_key")}
          onChange={(api_key) => patch("sab_fallback", { api_key })}
        />
        <Field
          id="fallback-categories"
          label={label(t("settings.sab_fallback.categories"), "sab_fallback.categories")}
          hint={t("settings.sab_fallback.categories_hint")}
          error={fieldError("sab_fallback.categories")}
        >
          <TagInput
            id="fallback-categories"
            disabled={locked("sab_fallback.categories")}
            value={draft.sab_fallback.categories}
            onChange={(categories) => patch("sab_fallback", { categories })}
          />
        </Field>
        <Field
          id="fallback-remote-dir"
          label={label(t("settings.sab_fallback.remote_dir"), "sab_fallback.completed_dir_remote")}
          hint={t("settings.sab_fallback.remote_dir_hint")}
          error={fieldError("sab_fallback.completed_dir_remote")}
        >
          <Input
            id="fallback-remote-dir"
            className="font-mono"
            disabled={locked("sab_fallback.completed_dir_remote")}
            value={draft.sab_fallback.completed_dir_remote}
            onChange={(e) => patch("sab_fallback", { completed_dir_remote: e.target.value })}
          />
        </Field>
        <Field
          id="fallback-local-dir"
          label={label(t("settings.sab_fallback.local_dir"), "sab_fallback.completed_dir_local")}
          hint={t("settings.sab_fallback.local_dir_hint")}
          error={fieldError("sab_fallback.completed_dir_local")}
        >
          <Input
            id="fallback-local-dir"
            className="font-mono"
            disabled={locked("sab_fallback.completed_dir_local")}
            value={draft.sab_fallback.completed_dir_local}
            onChange={(e) => patch("sab_fallback", { completed_dir_local: e.target.value })}
          />
        </Field>
        <Field
          id="fallback-poll"
          layout="row"
          label={label(t("settings.sab_fallback.poll"), "sab_fallback.poll_interval_s")}
          hint={t("settings.sab_fallback.poll_hint")}
          error={fieldError("sab_fallback.poll_interval_s")}
        >
          <NumberInput
            id="fallback-poll"
            className="w-28 tabular-nums"
            min={10}
            max={300}
            disabled={locked("sab_fallback.poll_interval_s")}
            value={draft.sab_fallback.poll_interval_s}
            onChange={(next) => patch("sab_fallback", { poll_interval_s: next })}
          />
        </Field>
      </SettingsPanel>
    </Section>
  );
}
