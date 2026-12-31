import { Trans, useTranslation } from "react-i18next";
import { NumberInput } from "@/components/number-input";
import { TriangleAlert } from "lucide-react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { AdvancedSettings, Field, OptionCards, SettingsPanel, TextList, Toggle } from "../../ui";
import { advancedDefaults, changedFrom, settingsIndex, ssoDefaults } from "./settings-index";
import { Section } from "./nav";
import { SecretField } from "../../components/secret-field";
import { ApiReference } from "./api-reference";
import { Password } from "./password";
import { Passkeys } from "./passkeys";
import { TwoFactor } from "./two-factor";
import { IpBlocks } from "./ip-blocks";
import { UsersPanel } from "./users-panel";
import { useSettingsForm } from "./form";

export function AccessSettings() {
  const { t } = useTranslation();
  const { auth, callback, category, draft, fieldError, label, locked, oidc, passwordOffRefusal, patch, proven, rejected, saved, secrets, ssoSaved, status } = useSettingsForm();
  const advanced = (prefix: string, defaults: Readonly<Record<string, unknown>>) => {
    const paths = Object.keys(defaults).filter((path) => path.startsWith(prefix));
    return {
      refused: settingsIndex.find((s) => s.path && paths.includes(s.path) && rejected(s.path))?.anchor,
      anchors: settingsIndex.flatMap((s) => (s.path && s.anchor && paths.includes(s.path) ? [s.anchor] : [])),
      changed: changedFrom(defaults, draft, prefix),
      keepOpen: paths.some((path) => locked(path) || rejected(path)),
    };
  };
  return (
    <Section category={category}>
      <SettingsPanel title={t("settings.access.sign_in")}>
        <div id="auth-mode" className="space-y-3">
          <Label>{label(t("settings.access.mode.label"), "auth.mode")}</Label>
          <OptionCards
            label={t("settings.access.mode.label")}
            value={draft.auth.mode}
            disabled={locked("auth.mode")}
            onChange={(mode) => patch("auth", { mode })}
            options={[
              {
                value: "required",
                title: t("settings.access.mode.required"),
                description: t("settings.access.mode.required_description"),
              },
              {
                value: "local",
                title: t("settings.access.mode.local"),
                description: t("settings.access.mode.local_description"),
              },
              {
                value: "disabled",
                title: t("settings.access.mode.disabled"),
                description: t("settings.access.mode.disabled_description"),
              },
            ]}
          />
          {draft.auth.mode === "local" && (
            <Field
              label={t("settings.access.local_networks.label")}
              hint={<Trans i18nKey="settings.access.local_networks.hint" components={{ code: <code /> }} />}
              error={fieldError("auth.local_networks")}
            >
              <TextList
                value={draft.auth.local_networks}
                locked={locked("auth.local_networks")}
                onChange={(local_networks) => patch("auth", { local_networks })}
                item={(n) => t("settings.access.local_networks.item", { index: n })}
                remove={(n) => t("settings.access.local_networks.remove", { index: n })}
                add={t("settings.access.local_networks.add")}
                // An address range is the same in every language. i18next-instrument-ignore-next-line
                placeholder="192.168.1.0/24"
                empty={t("settings.access.local_networks.empty")}
              />
            </Field>
          )}
          {draft.auth.mode === "disabled" && (
            <Alert>
              <TriangleAlert className="text-warning-text" />
              <AlertDescription>{t("settings.access.mode.disabled_warning")}</AlertDescription>
            </Alert>
          )}
        </div>
        <Password />
        <TwoFactor />
        <Passkeys />
      </SettingsPanel>
      {auth.data?.role === "admin" && (
        <SettingsPanel title={t("settings.access.users.panel")}>
          <UsersPanel />
        </SettingsPanel>
      )}
      <SettingsPanel title={t("settings.access.ip_block.panel")}>
        <Toggle
          id="ip-block-enabled"
          label={label(t("settings.access.ip_block.enabled"), "auth.ip_block.enabled")}
          hint={t("settings.access.ip_block.enabled_hint")}
          disabled={locked("auth.ip_block.enabled")}
          checked={draft.auth.ip_block.enabled}
          onChange={(enabled) => patch("auth", { ip_block: { ...draft.auth.ip_block, enabled } })}
        />
        {draft.auth.ip_block.enabled && (
          <>
            {(
              [
                ["threshold", "ip-block-threshold", 1, 10000, t("settings.access.ip_block.threshold")],
                ["window_minutes", "ip-block-window", 1, 10080, t("settings.access.ip_block.window_minutes")],
                ["duration_minutes", "ip-block-duration", 0, 5256000, t("settings.access.ip_block.duration_minutes")],
              ] as const
            ).map(([key, id, min, max, text]) => (
              <Field
                key={key}
                id={id}
                layout="row"
                label={label(text, `auth.ip_block.${key}`)}
                hint={key === "duration_minutes" ? t("settings.access.ip_block.duration_hint") : undefined}
                error={fieldError(`auth.ip_block.${key}`)}
              >
                <NumberInput
                  id={id}
                  className="w-28"
                  min={min}
                  max={max}
                  disabled={locked(`auth.ip_block.${key}`)}
                  value={draft.auth.ip_block[key]}
                  onChange={(next) =>
                    patch("auth", { ip_block: { ...draft.auth.ip_block, [key]: next } })
                  }
                />
              </Field>
            ))}
          </>
        )}
        {auth.data?.role === "admin" && <IpBlocks />}
      </SettingsPanel>
      <SettingsPanel title={t("settings.access.login_alert.panel")}>
        <Toggle
          id="login-alert-enabled"
          label={label(t("settings.access.login_alert.enabled"), "auth.login_alert.enabled")}
          hint={t("settings.access.login_alert.enabled_hint")}
          disabled={locked("auth.login_alert.enabled")}
          checked={draft.auth.login_alert.enabled}
          onChange={(enabled) => patch("auth", { login_alert: { ...draft.auth.login_alert, enabled } })}
        />
        {draft.auth.login_alert.enabled && (
          <>
            <Toggle
              id="login-alert-known-ip-only"
              label={label(t("settings.access.login_alert.known_ip_only"), "auth.login_alert.known_ip_only")}
              hint={t("settings.access.login_alert.known_ip_only_hint")}
              disabled={locked("auth.login_alert.known_ip_only")}
              checked={draft.auth.login_alert.known_ip_only}
              onChange={(known_ip_only) =>
                patch("auth", { login_alert: { ...draft.auth.login_alert, known_ip_only } })
              }
            />
            <Toggle
              id="login-alert-admins-only"
              label={label(t("settings.access.login_alert.admins_only"), "auth.login_alert.admins_only")}
              hint={t("settings.access.login_alert.admins_only_hint")}
              disabled={locked("auth.login_alert.admins_only")}
              checked={draft.auth.login_alert.admins_only}
              onChange={(admins_only) =>
                patch("auth", { login_alert: { ...draft.auth.login_alert, admins_only } })
              }
            />
            <AdvancedSettings summary={t("settings.access.login_alert.advanced")} {...advanced("auth.login_alert.", advancedDefaults)} anchors={["login-alert-interval"]}>
            <Field
              id="login-alert-interval"
              layout="row"
              label={label(t("settings.access.login_alert.min_interval_seconds"), "auth.login_alert.min_interval_seconds")}
              hint={t("settings.access.login_alert.min_interval_hint")}
              error={fieldError("auth.login_alert.min_interval_seconds")}
            >
              <NumberInput
                id="login-alert-interval"
                className="w-28"
                min={0}
                max={86400}
                disabled={locked("auth.login_alert.min_interval_seconds")}
                value={draft.auth.login_alert.min_interval_seconds}
                onChange={(next) =>
                  patch("auth", {
                    login_alert: { ...draft.auth.login_alert, min_interval_seconds: next },
                  })
                }
              />
            </Field>
            </AdvancedSettings>
          </>
        )}
      </SettingsPanel>
      <SettingsPanel title={t("settings.access.sso.panel")}>
        <Field
          id="oidc-display-name"
          label={label(t("settings.access.sso.display_name"), "auth.oidc.display_name")}
          hint={t("settings.access.sso.display_name_hint")}
          error={fieldError("auth.oidc.display_name")}
        >
          <Input
            id="oidc-display-name"
            autoComplete="off"
            // The default display name, an abbreviation. i18next-instrument-ignore-next-line
            placeholder="SSO"
            disabled={locked("auth.oidc.display_name")}
            value={draft.auth.oidc.display_name}
            onChange={(e) => oidc({ display_name: e.target.value })}
          />
        </Field>
        <Field
          id="oidc-issuer"
          label={label(t("settings.access.sso.issuer"), "auth.oidc.issuer", {
            about: t("settings.access.sso.issuer_about"),
            text: t("settings.access.sso.issuer_tip"),
          })}
          hint={t("settings.access.sso.issuer_hint")}
          error={fieldError("auth.oidc.issuer")}
        >
          <Input
            id="oidc-issuer"
            type="url"
            className="font-mono"
            disabled={locked("auth.oidc.issuer")}
            value={draft.auth.oidc.issuer}
            onChange={(e) => oidc({ issuer: e.target.value })}
          />
        </Field>
        <Field id="oidc-client-id" label={label(t("settings.access.sso.client_id"), "auth.oidc.client_id")} error={fieldError("auth.oidc.client_id")}>
          <Input
            id="oidc-client-id"
            autoComplete="off"
            disabled={locked("auth.oidc.client_id")}
            value={draft.auth.oidc.client_id}
            onChange={(e) => oidc({ client_id: e.target.value })}
          />
        </Field>
        <SecretField
          {...secrets}
          id="oidc-client-secret"
          label={t("settings.access.sso.client_secret")}
          copyLabel={t("settings.access.sso.client_secret_copy")}
          value={draft.auth.oidc.client_secret}
          // Empty stays empty and the server refuses it while SSO is on: the old secret must not reach a new issuer.
          saved=""
          clear={t("settings.access.sso.client_secret_clear")}
          locked={locked("auth.oidc.client_secret")}
          noAutofill
          error={fieldError("auth.oidc.client_secret", "auth.oidc.issuer")}
          onChange={(client_secret) => oidc({ client_secret })}
        />
        <AdvancedSettings summary={t("settings.access.sso.advanced")} {...advanced("auth.oidc.", ssoDefaults)}>
        <Field
          id="oidc-redirect-uri"
          label={label(t("settings.access.sso.redirect_uri"), "auth.oidc.redirect_uri")}
          hint={
            <Trans i18nKey="settings.access.sso.redirect_uri_hint" values={{ callback }} components={{ code: <code /> }} />
          }
          error={fieldError("auth.oidc.redirect_uri")}
        >
          <Input
            id="oidc-redirect-uri"
            type="url"
            className="font-mono"
            placeholder={callback}
            disabled={locked("auth.oidc.redirect_uri")}
            value={draft.auth.oidc.redirect_uri}
            onChange={(e) => oidc({ redirect_uri: e.target.value })}
          />
        </Field>
        <Field id="oidc-scopes" label={label(t("settings.access.sso.scopes"), "auth.oidc.scopes")} error={fieldError("auth.oidc.scopes")}>
          <Input
            id="oidc-scopes"
            className="font-mono"
            // OpenID scope names. i18next-instrument-ignore-next-line
            placeholder="openid profile email"
            disabled={locked("auth.oidc.scopes")}
            value={draft.auth.oidc.scopes}
            onChange={(e) => oidc({ scopes: e.target.value })}
          />
        </Field>
        <Field
          id="oidc-username-claim"
          label={label(t("settings.access.sso.username_claim"), "auth.oidc.username_claim")}
          hint={t("settings.access.sso.username_claim_hint")}
          error={fieldError("auth.oidc.username_claim")}
        >
          <Input
            id="oidc-username-claim"
            className="font-mono"
            disabled={locked("auth.oidc.username_claim")}
            value={draft.auth.oidc.username_claim}
            onChange={(e) => oidc({ username_claim: e.target.value })}
          />
        </Field>
        <Field
          id="oidc-role-claim"
          label={label(t("settings.access.sso.role_claim"), "auth.oidc.role_claim")}
          hint={t("settings.access.sso.role_claim_hint")}
          error={fieldError("auth.oidc.role_claim")}
        >
          <Input
            id="oidc-role-claim"
            className="font-mono"
            // The conventional claim name, a technical value. i18next-instrument-ignore-next-line
            placeholder="roles"
            disabled={locked("auth.oidc.role_claim")}
            value={draft.auth.oidc.role_claim}
            onChange={(e) => oidc({ role_claim: e.target.value })}
          />
        </Field>
        <Field
          id="oidc-admin-role"
          label={label(t("settings.access.sso.admin_role"), "auth.oidc.admin_role")}
          hint={t("settings.access.sso.admin_role_hint")}
          error={fieldError("auth.oidc.admin_role")}
        >
          <Input
            id="oidc-admin-role"
            className="font-mono"
            disabled={locked("auth.oidc.admin_role")}
            value={draft.auth.oidc.admin_role}
            onChange={(e) => oidc({ admin_role: e.target.value })}
          />
        </Field>
        <Field
          id="oidc-user-role"
          label={label(t("settings.access.sso.user_role"), "auth.oidc.user_role")}
          hint={t("settings.access.sso.user_role_hint")}
          error={fieldError("auth.oidc.user_role")}
        >
          <Input
            id="oidc-user-role"
            className="font-mono"
            disabled={locked("auth.oidc.user_role")}
            value={draft.auth.oidc.user_role}
            onChange={(e) => oidc({ user_role: e.target.value })}
          />
        </Field>
        </AdvancedSettings>
        {auth.data?.account && (
          <div className="space-y-2">
            <Toggle
              id="local-login"
              label={label(t("settings.access.local_login.label"), "auth.local_login")}
              hint={
                !ssoSaved
                  ? t("settings.access.local_login.sso_off")
                  : saved.auth.local_login && draft.auth.local_login && !proven
                    ? t("settings.access.local_login.unproven")
                    : t("settings.access.local_login.off")
              }
              checked={draft.auth.local_login || !ssoSaved}
              disabled={
                locked("auth.local_login") || !ssoSaved || (saved.auth.local_login && draft.auth.local_login && !proven)
              }
              onChange={(local_login) => patch("auth", { local_login })}
            />
            {passwordOffRefusal && <p className="text-destructive text-xs">{passwordOffRefusal}</p>}
          </div>
        )}
      </SettingsPanel>
      <SettingsPanel title={t("settings.access.api.panel")}>
        <SecretField
          {...secrets}
          id="admin-key"
          label={t("settings.access.api.key")}
          copyLabel={t("settings.access.api.key_copy")}
          value={draft.auth.api_key}
          saved={saved.auth.api_key}
          locked={locked("auth.api_key")}
          generate
          reveal={{ path: "auth.api_key", label: t("settings.access.api.key_reveal"), hide: t("settings.access.api.key_hide") }}
          hint={t("settings.access.api.key_hint")}
          onChange={(api_key) => patch("auth", { api_key })}
        />
        <ApiReference browser={status?.api_docs} />
        <Toggle
          id="prometheus"
          label={label(t("settings.access.prometheus"), "metrics.prometheus")}
          hint={<Trans i18nKey="settings.access.prometheus_hint" components={{ code: <code /> }} />}
          disabled={locked("metrics.prometheus")}
          checked={draft.metrics.prometheus}
          onChange={(prometheus) => patch("metrics", { prometheus })}
        />
      </SettingsPanel>
    </Section>
  );
}
