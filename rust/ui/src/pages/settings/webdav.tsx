import { useTranslation } from "react-i18next";
import { NumberInput } from "@/components/number-input";
import { MASK } from "../../settings";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Field, SettingsPanel, Toggle } from "../../ui";
import { Section } from "./nav";
import { CopyField, SecretField } from "../../components/secret-field";
import { useSettingsForm } from "./form";

export function WebdavSettings() {
  const { t } = useTranslation();
  const { address, addressHint, category, draft, fieldError, label, locked, patch, rejected } = useSettingsForm();
  return (
    <Section category={category}>
      <SettingsPanel title={t("settings.webdav.connection")}>
        <CopyField
          id="dav-address"
          label={t("settings.webdav.address")}
          copyLabel={t("settings.webdav.address_copy")}
          value={address.href}
          hint={addressHint}
        />
        <Field id="dav-user" layout="row" label={label(t("settings.webdav.user"), "webdav.user")} error={fieldError("webdav.user")}>
          <Input
            id="dav-user"
            required
            autoComplete="off"
            disabled={locked("webdav.user")}
            value={draft.webdav.user}
            onChange={(e) => patch("webdav", { user: e.target.value })}
          />
        </Field>
        <SecretField
          id="dav-password"
          label={t("settings.webdav.password")}
          copyLabel={t("settings.webdav.password_copy")}
          value={draft.webdav.password}
          locked={locked("webdav.password")}
          onChange={(password) => patch("webdav", { password })}
        />
      </SettingsPanel>
      <SettingsPanel title={t("settings.webdav.read_only.panel")}>
        <Field
          id="dav-ro-user"
          layout="row"
          label={label(t("settings.webdav.user"), "webdav.read_only_user")}
          hint={t("settings.webdav.read_only.user_hint")}
          error={fieldError("webdav.read_only_user")}
        >
          <Input
            id="dav-ro-user"
            autoComplete="off"
            disabled={locked("webdav.read_only_user")}
            value={draft.webdav.read_only_user}
            onChange={(e) => patch("webdav", { read_only_user: e.target.value })}
          />
        </Field>
        <SecretField
          id="dav-ro-password"
          label={t("settings.webdav.password")}
          copyLabel={t("settings.webdav.password_copy")}
          value={draft.webdav.read_only_password}
          locked={locked("webdav.read_only_password")}
          noAutofill
          error={fieldError("webdav.read_only_password")}
          onChange={(read_only_password) => patch("webdav", { read_only_password })}
        />
      </SettingsPanel>
      <SettingsPanel title={t("settings.webdav.links")}>
        <SecretField
          id="dav-download-key"
          label={t("settings.webdav.download_key")}
          copyLabel={t("settings.webdav.download_key_copy")}
          value={draft.webdav.download_key}
          locked={locked("webdav.download_key")}
          generate
          reveal={{ path: "webdav.download_key", label: t("settings.webdav.download_key_reveal") }}
          hint={t("settings.webdav.download_key_hint")}
          onChange={(download_key) => patch("webdav", { download_key })}
        />
      </SettingsPanel>
      <SettingsPanel title={t("settings.webdav.playback")}>
        <Field
          id="dav-idle-timeout"
          layout="row"
          label={label(t("settings.webdav.idle_timeout"), "webdav.idle_timeout_seconds", {
            about: t("settings.webdav.idle_timeout_about"),
            text: t("settings.webdav.idle_timeout_tip"),
          })}
          hint={t("settings.webdav.idle_timeout_hint")}
          error={fieldError("webdav.idle_timeout_seconds")}
        >
          <NumberInput
            id="dav-idle-timeout"
            className="w-28 tabular-nums"
            min={0}
            max={600}
            disabled={locked("webdav.idle_timeout_seconds")}
            value={draft.webdav.idle_timeout_seconds}
            onChange={(next) => patch("webdav", { idle_timeout_seconds: next })}
          />
        </Field>
      </SettingsPanel>
      <SettingsPanel title={t("settings.webdav.rclone")}>
        <Toggle
          id="rclone-rc-enabled"
          label={label(t("settings.webdav.rclone_notify"), "rclone_rc.enabled")}
          hint={t("settings.webdav.rclone_notify_hint")}
          disabled={locked("rclone_rc.enabled")}
          checked={draft.rclone_rc.enabled}
          onChange={(enabled) => patch("rclone_rc", { enabled })}
        />
        {/* Saving checks the URL even when off, so a rejected one stays editable. */}
        {(draft.rclone_rc.enabled || rejected("rclone_rc.url")) && (
          <Field id="rclone-rc-url" label={label(t("settings.webdav.rc_url"), "rclone_rc.url")} error={fieldError("rclone_rc.url")}>
            <Input
              id="rclone-rc-url"
              type="url"
              required={draft.rclone_rc.enabled}
              autoComplete="off"
              // An example address. i18next-instrument-ignore-next-line
              placeholder="https://rclone.example:5572/"
              disabled={locked("rclone_rc.url")}
              value={draft.rclone_rc.url}
              onChange={(e) => patch("rclone_rc", { url: e.target.value })}
            />
          </Field>
        )}
        {draft.rclone_rc.enabled && (
          <>
            <Field id="rclone-rc-fs" layout="row" label={label(t("settings.webdav.rc_fs"), "rclone_rc.fs")} error={fieldError("rclone_rc.fs")}>
              <Input
                id="rclone-rc-fs"
                autoComplete="off"
                // An example rclone remote name. i18next-instrument-ignore-next-line
                placeholder="library:"
                disabled={locked("rclone_rc.fs")}
                value={draft.rclone_rc.fs}
                onChange={(e) => patch("rclone_rc", { fs: e.target.value })}
              />
            </Field>
            <Field id="rclone-rc-user" layout="row" label={label(t("settings.webdav.rc_user"), "rclone_rc.user")} error={fieldError("rclone_rc.user")}>
              <Input
                id="rclone-rc-user"
                autoComplete="off"
                disabled={locked("rclone_rc.user")}
                value={draft.rclone_rc.user}
                onChange={(e) => patch("rclone_rc", { user: e.target.value })}
              />
            </Field>
            <SecretField
              id="rclone-rc-password"
              label={t("settings.webdav.rc_password")}
              copyLabel={t("settings.webdav.rc_password_copy")}
              value={draft.rclone_rc.password}
              locked={locked("rclone_rc.password")}
              noAutofill
              error={fieldError("rclone_rc.password")}
              action={
                draft.rclone_rc.password === MASK && (
                  <Button type="button" variant="outline" onClick={() => patch("rclone_rc", { password: "" })}>
                    {t("settings.webdav.clear_password")}
                  </Button>
                )
              }
              onChange={(password) => patch("rclone_rc", { password })}
            />
          </>
        )}
      </SettingsPanel>
    </Section>
  );
}
