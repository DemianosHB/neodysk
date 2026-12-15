import { useTranslation } from "react-i18next";
import { TlsCertificate } from "../tls-certificate";
import { Input } from "@/components/ui/input";
import { Field, SettingsPanel, TextList, Toggle } from "../../ui";
import { Section } from "./nav";
import { useSettingsForm } from "./form";

export function TlsSettings() {
  const { t } = useTranslation();
  const { category, draft, fieldError, label, locked, patch } = useSettingsForm();
  return (
    <Section category={category}>
      <SettingsPanel>
        <Toggle
          id="tls-https"
          label={label(t("settings.tls.https"), "tls.https_enabled", {
            about: t("settings.tls.https_about"),
            text: t("settings.tls.https_tip"),
          })}
          hint={t("settings.tls.https_hint")}
          disabled={locked("tls.https_enabled")}
          checked={draft.tls.https_enabled}
          onChange={(on) => patch("tls", { https_enabled: on })}
        />
        <Field
          id="tls-port"
          label={label(t("settings.tls.port"), "tls.https_port")}
          hint={t("settings.tls.port_hint")}
          error={fieldError("tls.https_port")}
        >
          <Input
            id="tls-port"
            type="number"
            min={1}
            max={65535}
            className="font-mono"
            disabled={locked("tls.https_port")}
            value={draft.tls.https_port}
            onChange={(e) => patch("tls", { https_port: Math.min(65535, Math.max(1, Math.trunc(Number(e.target.value)) || 1)) })}
          />
        </Field>
        <Field
          id="tls-cert"
          label={label(t("settings.tls.cert_file"), "tls.cert_file")}
          hint={t("settings.tls.cert_file_hint")}
          error={fieldError("tls.cert_file")}
        >
          <Input
            id="tls-cert"
            className="font-mono"
            // A file path is the same in every language. i18next-instrument-ignore-next-line
            placeholder="/config/certs/fullchain.pem"
            disabled={locked("tls.cert_file")}
            value={draft.tls.cert_file}
            onChange={(e) => patch("tls", { cert_file: e.target.value })}
          />
        </Field>
        <Field
          id="tls-key"
          label={label(t("settings.tls.key_file"), "tls.key_file")}
          hint={t("settings.tls.key_file_hint")}
          error={fieldError("tls.key_file")}
        >
          <Input
            id="tls-key"
            className="font-mono"
            // A file path is the same in every language. i18next-instrument-ignore-next-line
            placeholder="/config/certs/privkey.pem"
            disabled={locked("tls.key_file")}
            value={draft.tls.key_file}
            onChange={(e) => patch("tls", { key_file: e.target.value })}
          />
        </Field>
        <Field
          label={label(t("settings.tls.names"), "tls.names")}
          hint={t("settings.tls.names_hint")}
          error={fieldError("tls.names")}
        >
          <TextList
            value={draft.tls.names}
            locked={locked("tls.names")}
            onChange={(names) => patch("tls", { names })}
            item={(n) => t("settings.tls.names_item", { index: n })}
            remove={(n) => t("settings.tls.names_remove", { index: n })}
            add={t("settings.tls.names_add")}
            // An example host name is the same in every language. i18next-instrument-ignore-next-line
            placeholder="neodysk.example.com"
            empty={t("settings.tls.names_empty")}
          />
        </Field>
      </SettingsPanel>
      <TlsCertificate />
    </Section>
  );
}
