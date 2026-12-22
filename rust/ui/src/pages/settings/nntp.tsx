import { useTranslation } from "react-i18next";
import { NntpTokens } from "../nntp-tokens";
import { NumberInput } from "@/components/number-input";
import { Field, SettingsPanel, Toggle } from "../../ui";
import { Section } from "./nav";
import { useSettingsForm } from "./form";

export function NntpSettings() {
  const { t } = useTranslation();
  const { category, draft, fieldError, label, locked, patch } = useSettingsForm();
  return (
    <>
      <Section category={category}>
        <SettingsPanel>
          <Toggle
            id="nntp-enabled"
            label={label(t("settings.nntp_listener.enabled"), "nntp_listener.enabled")}
            hint={t("settings.nntp_listener.enabled_hint")}
            disabled={locked("nntp_listener.enabled")}
            checked={draft.nntp_listener.enabled}
            onChange={(on) => patch("nntp_listener", { enabled: on })}
          />
          <Field
            id="nntp-port"
            label={label(t("settings.nntp_listener.port"), "nntp_listener.port")}
            hint={t("settings.nntp_listener.port_hint")}
            error={fieldError("nntp_listener.port")}
          >
            <NumberInput
              id="nntp-port"
              min={1}
              max={65535}
              className="font-mono"
              disabled={locked("nntp_listener.port")}
              value={draft.nntp_listener.port}
              onChange={(value) => patch("nntp_listener", { port: value })}
            />
          </Field>
          <Field
            id="nntp-tls-port"
            label={label(t("settings.nntp_listener.tls_port"), "nntp_listener.tls_port")}
            hint={t("settings.nntp_listener.tls_port_hint")}
            error={fieldError("nntp_listener.tls_port")}
          >
            <NumberInput
              id="nntp-tls-port"
              min={0}
              max={65535}
              className="font-mono"
              disabled={locked("nntp_listener.tls_port")}
              value={draft.nntp_listener.tls_port}
              onChange={(value) => patch("nntp_listener", { tls_port: value })}
            />
          </Field>
          <Toggle
            id="nntp-plaintext"
            label={label(t("settings.nntp_listener.plaintext"), "nntp_listener.allow_plaintext")}
            hint={t("settings.nntp_listener.plaintext_hint")}
            disabled={locked("nntp_listener.allow_plaintext")}
            checked={draft.nntp_listener.allow_plaintext}
            onChange={(on) => patch("nntp_listener", { allow_plaintext: on })}
          />
          <Field
            id="nntp-max"
            label={label(t("settings.nntp_listener.max_connections"), "nntp_listener.max_connections")}
            hint={t("settings.nntp_listener.max_connections_hint")}
            error={fieldError("nntp_listener.max_connections")}
          >
            <NumberInput
              id="nntp-max"
              min={1}
              max={1000}
              className="font-mono"
              disabled={locked("nntp_listener.max_connections")}
              value={draft.nntp_listener.max_connections}
              onChange={(value) => patch("nntp_listener", { max_connections: value })}
            />
          </Field>
          <Field
            id="nntp-idle"
            label={label(t("settings.nntp_listener.idle"), "nntp_listener.idle_timeout_seconds")}
            hint={t("settings.nntp_listener.idle_hint")}
            error={fieldError("nntp_listener.idle_timeout_seconds")}
          >
            <NumberInput
              id="nntp-idle"
              min={5}
              max={3600}
              className="font-mono"
              disabled={locked("nntp_listener.idle_timeout_seconds")}
              value={draft.nntp_listener.idle_timeout_seconds}
              onChange={(value) => patch("nntp_listener", { idle_timeout_seconds: value })}
            />
          </Field>
        </SettingsPanel>
      </Section>
      <NntpTokens />
    </>
  );
}
