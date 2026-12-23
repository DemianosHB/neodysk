import { Trans, useTranslation } from "react-i18next";
import { Input } from "@/components/ui/input";
import { Field, OptionCards, SettingsPanel, TextList, Toggle } from "../../ui";
import { Section } from "./nav";
import { PreviewedInput } from "../../components/secret-field";
import { useSettingsForm } from "./form";

export function NetworkSettings() {
  const { t } = useTranslation();
  const { category, draft, fieldError, indexerHosts, label, locked, patch, previewChange, saved } = useSettingsForm();
  return (
    <Section category={category}>
      <SettingsPanel>
        <Field
          id="public-url"
          label={label(t("settings.network.public_url"), "network.public_url", {
            about: t("settings.network.public_url_about"),
            text: t("settings.network.public_url_tip"),
          })}
          hint={t("settings.network.public_url_hint")}
          error={fieldError("network.public_url")}
        >
          {saved.imports.strategy !== "symlinks" ? (
            <PreviewedInput
              id="public-url"
              saved={saved.network.public_url}
              locked={locked("network.public_url")}
              // An example address. i18next-instrument-ignore-next-line
              placeholder="https://neodysk.example.com"
              onPreview={(public_url) => previewChange({ public_url })}
            />
          ) : (
            <Input
              id="public-url"
              type="url"
              className="font-mono"
              // An example address. i18next-instrument-ignore-next-line
              placeholder="https://neodysk.example.com"
              pattern="https?://.+"
              disabled={locked("network.public_url")}
              value={draft.network.public_url}
              onChange={(e) => patch("network", { public_url: e.target.value })}
            />
          )}
        </Field>
        <Field
          id="url-base"
          label={label(t("settings.network.url_base"), "network.url_base", {
            about: t("settings.network.url_base_about"),
            text: t("settings.network.url_base_tip"),
          })}
          hint={t("settings.network.url_base_hint")}
          error={fieldError("network.url_base")}
        >
          <Input
            id="url-base"
            className="font-mono"
            // An example path. i18next-instrument-ignore-next-line
            placeholder="/neodysk/"
            pattern="/([A-Za-z0-9._~\-]+/)*"
            disabled={locked("network.url_base")}
            value={draft.network.url_base}
            onChange={(e) => patch("network", { url_base: e.target.value })}
          />
        </Field>
        <div id="trusted-proxies">
          <Field
            label={label(t("settings.network.proxies"), "network.trusted_proxies", {
              about: t("settings.network.proxies_about"),
              text: t("settings.network.proxies_tip"),
            })}
            hint={<Trans i18nKey="settings.network.proxies_hint" components={{ code: <code /> }} />}
            error={fieldError("network.trusted_proxies")}
          >
            <TextList
              value={draft.network.trusted_proxies}
              locked={locked("network.trusted_proxies")}
              onChange={(trusted_proxies) => patch("network", { trusted_proxies })}
              item={(n) => t("settings.network.proxies_item", { index: n })}
              remove={(n) => t("settings.network.proxies_remove", { index: n })}
              add={t("settings.network.proxies_add")}
              // An address range is the same in every language. i18next-instrument-ignore-next-line
              placeholder="172.18.0.0/16"
              empty={t("settings.network.proxies_empty")}
            />
          </Field>
        </div>
        <Field
          id="proxy-socks5"
          label={label(t("settings.network.socks5"), "proxy.socks5", {
            about: t("settings.network.socks5_about"),
            text: t("settings.network.socks5_tip"),
          })}
          hint={t("settings.network.socks5_hint")}
          error={fieldError("proxy.socks5")}
        >
          <Input
            id="proxy-socks5"
            className="font-mono"
            // An example address, the same in every language. i18next-instrument-ignore-next-line
            placeholder="socks5://gluetun:1080"
            disabled={locked("proxy.socks5")}
            value={draft.proxy.socks5}
            onChange={(e) => patch("proxy", { socks5: e.target.value })}
          />
        </Field>
        <Field
          id="proxy-socks5-bypass"
          label={label(t("settings.network.socks5_bypass"), "proxy.socks5_bypass", {
            about: t("settings.network.socks5_bypass_about"),
            text: t("settings.network.socks5_bypass_tip"),
          })}
          hint={t("settings.network.socks5_bypass_hint")}
          error={fieldError("proxy.socks5_bypass")}
        >
          <Input
            id="proxy-socks5-bypass"
            className="font-mono"
            // Example hosts, the same in every language. i18next-instrument-ignore-next-line
            placeholder="umbrel.internal, news.eweka.nl, .lan, 192.168.0.0/16"
            disabled={locked("proxy.socks5_bypass")}
            value={draft.proxy.socks5_bypass}
            onChange={(e) => patch("proxy", { socks5_bypass: e.target.value })}
          />
        </Field>
        <Toggle
          id="fetch-allow-private"
          label={label(t("settings.network.fetch_allow_private"), "network.fetch_allow_private", {
            about: t("settings.network.fetch_allow_private_about"),
            text: t("settings.network.fetch_allow_private_tip_v2"),
          })}
          hint={t("settings.network.fetch_allow_private_hint_v2")}
          disabled={locked("network.fetch_allow_private")}
          checked={draft.network.fetch_allow_private}
          onChange={(on) => patch("network", { fetch_allow_private: on })}
        />
        <div id="security-headers">
          <Field
            label={label(t("settings.network.security_headers.label"), "network.security_headers")}
            hint={t("settings.network.security_headers.hint")}
            error={fieldError("network.security_headers")}
          >
            <OptionCards
              label={t("settings.network.security_headers.label")}
              value={draft.network.security_headers}
              disabled={locked("network.security_headers")}
              onChange={(security_headers) => patch("network", { security_headers })}
              options={[
                {
                  value: "off",
                  title: t("settings.network.security_headers.off"),
                  description: t("settings.network.security_headers.off_description"),
                },
                {
                  value: "baseline",
                  title: t("settings.network.security_headers.baseline"),
                  description: t("settings.network.security_headers.baseline_description"),
                },
                {
                  value: "strict",
                  title: t("settings.network.security_headers.strict"),
                  description: t("settings.network.security_headers.strict_description"),
                },
              ]}
            />
          </Field>
        </div>
        <Toggle
          id="fetch-allowlist"
          label={label(t("settings.network.fetch_allowlist"), "network.fetch_allowlist_enabled", {
            about: t("settings.network.fetch_allowlist_about"),
            text: t("settings.network.fetch_allowlist_tip_v2"),
          })}
          hint={t("settings.network.fetch_allowlist_hint")}
          disabled={locked("network.fetch_allowlist_enabled")}
          checked={draft.network.fetch_allowlist_enabled}
          onChange={(on) => patch("network", { fetch_allowlist_enabled: on })}
        />
        <Field
          label={label(t("settings.network.fetch_allow_hosts"), "network.fetch_allow_hosts", {
            about: t("settings.network.fetch_allow_hosts_about"),
            text: t("settings.network.fetch_allow_hosts_tip"),
          })}
          hint={t("settings.network.fetch_allow_hosts_hint")}
          error={fieldError("network.fetch_allow_hosts")}
        >
          <div className="space-y-2">
            <TextList
              value={draft.network.fetch_allow_hosts}
              locked={locked("network.fetch_allow_hosts")}
              onChange={(fetch_allow_hosts) => patch("network", { fetch_allow_hosts })}
              item={(n) => t("settings.network.fetch_allow_hosts_item", { index: n })}
              remove={(n) => t("settings.network.fetch_allow_hosts_remove", { index: n })}
              add={t("settings.network.fetch_allow_hosts_add")}
              // An example host name is the same in every language. i18next-instrument-ignore-next-line
              placeholder="indexer.example.com"
              empty={t("settings.network.fetch_allow_hosts_empty")}
            />
            {indexerHosts.length > 0 && (
              <p className="text-muted-foreground text-xs">
                {t("settings.network.fetch_allow_hosts_indexers", { hosts: indexerHosts.join(", ") })}
              </p>
            )}
          </div>
        </Field>
      </SettingsPanel>
    </Section>
  );
}
