// The first-run wizard (#582): provider, indexer, performance preset, addon URL.
// Every step saves on its own, so a half-done wizard is not lost; skipping is remembered
// per browser and never shown again.

import { useState } from "react";
import { appOrigin } from "../base";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router";
import { Check, Copy, Loader2, Plug, SkipForward } from "lucide-react";
import { toast } from "sonner";
import type { Schemas } from "../api/client";
import { api, body } from "../api/client";
import type { MessageKey } from "../i18n";
import { copyText, useCatalog, usePatchSettings, useSettings, uuid } from "../settings";
import {
  addonUrls,
  indexerFormError,
  indexerFromForm,
  newProfileToken,
  performanceWithPreset,
  PRESETS,
  profileFromName,
  providerForm,
  providerFormError,
  providerFromForm,
  providerWithProfile,
  SKIPPED_KEY,
  withIndexer,
  withProvider,
  type IndexerForm,
  type Preset,
  type ProviderForm,
} from "../setup";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Field, Loading, OptionCards, Panel, Status, Toggle, useTitle } from "../ui";
import { cn } from "@/lib/utils";

type Step = 0 | 1 | 2 | 3;
const SLUGS = ["provider", "indexer", "performance", "addon"] as const;
/** Select values cannot be empty; this one stands in for "not a catalog profile". */
const CUSTOM = "custom";
const STEP_LABELS: Record<(typeof SLUGS)[number], MessageKey> = {
  provider: "setup.steps.provider",
  indexer: "setup.steps.indexer",
  performance: "setup.steps.performance",
  addon: "setup.steps.addon",
};
const PRESET_LABELS: Record<Preset, MessageKey> = {
  max_playback: "setup.performance.max_playback",
  balanced: "setup.performance.balanced",
  low_resources: "setup.performance.low_resources",
};
const PRESET_HINTS: Record<Preset, MessageKey> = {
  max_playback: "setup.performance.max_playback_hint",
  balanced: "setup.performance.balanced_hint",
  low_resources: "setup.performance.low_resources_hint",
};
/** The wiki page that explains each step; the wizard doubles as onboarding. */
const STEP_DOCS: Record<(typeof SLUGS)[number], string> = {
  provider: "https://github.com/DemianosHB/neodysk/wiki/Configuration",
  indexer: "https://github.com/DemianosHB/neodysk/wiki/Search-and-Profiles",
  performance: "https://github.com/DemianosHB/neodysk/wiki/Settings-Reference#performance",
  addon: "https://github.com/DemianosHB/neodysk/wiki/Streaming-Only",
};
type Checked = "idle" | "running" | "ok" | "failed";

export function Setup() {
  const { t } = useTranslation();
  useTitle(t("setup.tab"));
  const navigate = useNavigate();
  const settings = useSettings();
  const catalog = useCatalog();
  const save = usePatchSettings();
  const [step, setStep] = useState<Step>(0);
  // One id per wizard visit: a retried save after a lost response updates nothing twice.
  const [providerId] = useState(() => uuid());
  const [provider, setProvider] = useState<ProviderForm>(providerForm);
  const [indexer, setIndexer] = useState<IndexerForm>({ name: "", url: "", apiKey: "" });
  const [preset, setPreset] = useState<Preset>("balanced");
  const [profileName, setProfileName] = useState("");
  // The test result belongs to the login it checked: editing a field drops it.
  const signature = [
    provider.name.trim(),
    provider.hostname.trim(),
    provider.port,
    provider.tls,
    provider.username.trim(),
    provider.password,
  ].join("\u0000");
  const [checked, setChecked] = useState<{ state: Checked; for: string }>({ state: "idle", for: "" });
  const [checkError, setCheckError] = useState<string | null>(null);

  if (settings.isPending) return <Loading />;
  if (settings.isError) return <Status tone="destructive">{settings.error.message}</Status>;
  const view = settings.data;

  const finish = (to = "/overview") => {
    try {
      localStorage.setItem(SKIPPED_KEY, "1");
    } catch {
      // A full or blocked storage must not keep the user inside the wizard.
    }
    void navigate(to);
  };

  const patch = (changes: Record<string, unknown>) =>
    save.mutateAsync({ changes, revision: view.revision });

  const testProvider = async () => {
    setChecked({ state: "running", for: signature });
    setCheckError(null);
    try {
      const check = (await body(
        api.POST("/api/v1/providers/check", { body: providerFromForm(provider, providerId) }),
      )) as Schemas["ProviderCheck"];
      if (check.error) {
        setChecked({ state: "failed", for: signature });
        setCheckError(check.error);
        return;
      }
      setChecked({ state: "ok", for: signature });
    } catch (error) {
      setChecked({ state: "failed", for: signature });
      setCheckError(error instanceof Error ? error.message : String(error));
    }
  };
  // A result for another login is not this login's result.
  const tested = checked.for === signature ? checked.state : "idle";

  const saveProvider = async () => {
    // A retried save replaces this wizard's provider instead of adding it twice, and a
    // changed password after a lost response is stored rather than skipped.
    const next = withProvider(
      view.settings.providers,
      providerId,
      providerFromForm(provider, providerId),
    );
    await patch({ providers: next });
    setStep(1);
  };

  const saveIndexer = async (add: boolean) => {
    const empty =
      indexer.name.trim() === "" && indexer.url.trim() === "" && indexer.apiKey.trim() === "";
    if (add && !empty) {
      await patch({
        indexers: {
          ...view.settings.indexers,
          indexers: withIndexer(view.settings.indexers.indexers, indexerFromForm(indexer)),
        },
      });
    }
    setStep(2);
  };

  const savePreset = async () => {
    await patch({ performance: performanceWithPreset(view.settings.performance, preset) });
    setStep(3);
  };

  const saveProfile = async () => {
    await patch({
      profiles: {
        profiles: [
          ...view.settings.profiles.profiles,
          profileFromName(profileName, newProfileToken()),
        ],
      },
    });
  };

  const formError = providerFormError(provider);
  const urls = addonUrls(appOrigin(), view.settings);

  return (
    <div className="mx-auto flex min-h-screen w-full max-w-3xl flex-col gap-6 px-4 py-10">
      <header className="flex items-start justify-between gap-4">
        <div>
          <h1 className="text-xl font-medium tracking-tight">{t("setup.title")}</h1>
          <p className="text-muted-foreground mt-1 text-sm">
            {t("setup.step", { current: step + 1, total: 4 })}
          </p>
        </div>
        <Button variant="ghost" onClick={() => finish()}>
          <SkipForward /> {t("setup.skip")}
        </Button>
      </header>

      <ol className="flex flex-wrap gap-2 text-xs">
        {SLUGS.map((slug, index) => (
          <li
            key={slug}
            className={cn(
              "rounded-md border px-2 py-1",
              index === step ? "border-primary text-primary" : "text-muted-foreground",
              index < step && "border-success text-success",
            )}
          >
            {index < step && <Check className="mr-1 inline size-3" />}
            {t(STEP_LABELS[slug])}
          </li>
        ))}
      </ol>

      <p className="text-xs">
        {/* A new tab keeps the typed values in this form. */}
        <a
          className="text-primary underline"
          href={STEP_DOCS[SLUGS[step]]}
          target="_blank"
          rel="noreferrer"
        >
          {t("setup.docs")}
        </a>
      </p>

      {save.isError && <Status tone="destructive">{save.error.message}</Status>}


      {step === 0 && (
        <Panel>
          <div className="flex flex-col gap-3">
            <p className="text-muted-foreground text-sm">{t("setup.provider.intro")}</p>
            <Field
              id="setup-provider-catalog"
              label={t("setup.provider.catalog")}
              hint={t("setup.provider.catalog_hint")}
            >
              <Select
                value={provider.profile ?? CUSTOM}
                onValueChange={(value) =>
                  setProvider(
                    providerWithProfile(
                      provider,
                      catalog.data?.profiles.find((entry) => entry.id === value) ?? null,
                    ),
                  )
                }
              >
                <SelectTrigger id="setup-provider-catalog" className="w-full">
                  <SelectValue placeholder={t("setup.provider.catalog_placeholder")} />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={CUSTOM}>{t("setup.provider.custom")}</SelectItem>
                  {(catalog.data?.profiles ?? []).map((entry) => (
                    <SelectItem key={entry.id} value={entry.id}>
                      {entry.name}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
            <Field
              id="setup-provider-name"
              label={t("setup.provider.name")}
              error={formError === "name" ? t("setup.required") : undefined}
            >
              <Input
                id="setup-provider-name"
                disabled={save.isPending}
                value={provider.name}
                onChange={(e) => setProvider({ ...provider, name: e.target.value })}
              />
            </Field>
            <Field
              id="setup-provider-host"
              label={t("setup.provider.hostname")}
              hint={
                provider.profile
                  ? t("setup.provider.hostname_from_catalog")
                  : t("setup.provider.hostname_hint")
              }
              error={formError === "hostname" ? t("setup.required") : undefined}
            >
              <Input
                id="setup-provider-host"
                disabled={save.isPending || provider.profile !== null}
                value={provider.hostname}
                onChange={(e) => setProvider({ ...provider, hostname: e.target.value })}
              />
            </Field>
            <div className="flex flex-wrap gap-3">
              <Field
                id="setup-provider-port"
                label={t("setup.provider.port")}
                error={formError === "port" ? t("setup.required") : undefined}
              >
                <Input
                  id="setup-provider-port"
                  disabled={save.isPending || provider.profile !== null}
                  type="number"
                  className="w-28"
                  value={provider.port}
                  onChange={(e) => setProvider({ ...provider, port: Number(e.target.value) })}
                />
              </Field>
              <Field
                id="setup-provider-connections"
                label={t("setup.provider.connections")}
                hint={t("setup.provider.connections_hint")}
                error={formError === "maxConnections" ? t("setup.required") : undefined}
              >
                <Input
                  id="setup-provider-connections"
                  disabled={save.isPending}
                  type="number"
                  className="w-28"
                  value={provider.maxConnections}
                  onChange={(e) =>
                    setProvider({ ...provider, maxConnections: Number(e.target.value) })
                  }
                />
              </Field>
            </div>
            <Field
              id="setup-provider-user"
              label={t("setup.provider.username")}
              error={formError === "username" ? t("setup.required") : undefined}
            >
              <Input
                id="setup-provider-user"
                disabled={save.isPending}
                autoComplete="off"
                value={provider.username}
                onChange={(e) => setProvider({ ...provider, username: e.target.value })}
              />
            </Field>
            <Field
              id="setup-provider-pass"
              label={t("setup.provider.password")}
              error={formError === "password" ? t("setup.required") : undefined}
            >
              <Input
                id="setup-provider-pass"
                disabled={save.isPending}
                type="password"
                autoComplete="off"
                value={provider.password}
                onChange={(e) => setProvider({ ...provider, password: e.target.value })}
              />
            </Field>
            <Toggle
              id="setup-provider-tls"
              label={t("setup.provider.tls")}
              hint={t("setup.provider.tls_hint")}
              checked={provider.tls}
              disabled={save.isPending}
              onChange={(tls) => setProvider({ ...provider, tls })}
            />
            {tested === "failed" && (
              <Status tone="destructive">{checkError ?? t("setup.provider.check_failed")}</Status>
            )}
            {tested === "ok" && <Status tone="success">{t("setup.provider.check_ok")}</Status>}
            <div className="flex flex-wrap items-center gap-2">
              <Button
                variant="secondary"
                disabled={formError !== null || tested === "running"}
                onClick={() => void testProvider()}
              >
                {tested === "running" ? <Loader2 className="animate-spin" /> : <Plug />}{" "}
                {t("setup.provider.test")}
              </Button>
              <Button disabled={formError !== null || save.isPending} onClick={() => void saveProvider()}>
                {t("setup.next")}
              </Button>
              <Button variant="ghost" onClick={() => setStep(1)}>
                {t("setup.later")}
              </Button>
            </div>
          </div>
        </Panel>
      )}

      {step === 1 && (
        <Panel>
          <div className="flex flex-col gap-3">
            <p className="text-muted-foreground text-sm">{t("setup.indexer.intro")}</p>
            <Field id="setup-indexer-name" label={t("setup.indexer.name")}>
              <Input
                id="setup-indexer-name"
                disabled={save.isPending}
                value={indexer.name}
                onChange={(e) => setIndexer({ ...indexer, name: e.target.value })}
              />
            </Field>
            <Field id="setup-indexer-url" label={t("setup.indexer.url")} hint={t("setup.indexer.url_hint")}>
              <Input
                id="setup-indexer-url"
                disabled={save.isPending}
                value={indexer.url}
                onChange={(e) => setIndexer({ ...indexer, url: e.target.value })}
              />
            </Field>
            <Field id="setup-indexer-key" label={t("setup.indexer.api_key")}>
              <Input
                id="setup-indexer-key"
                disabled={save.isPending}
                type="password"
                autoComplete="off"
                value={indexer.apiKey}
                onChange={(e) => setIndexer({ ...indexer, apiKey: e.target.value })}
              />
            </Field>
            {indexerFormError(indexer) && <Status tone="warning">{t("setup.indexer.partial")}</Status>}
            <div className="flex flex-wrap items-center gap-2">
              <Button
                disabled={indexerFormError(indexer) || save.isPending}
                onClick={() => void saveIndexer(true)}
              >
                {t("setup.indexer.add")}
              </Button>
              <Button variant="secondary" disabled={save.isPending} onClick={() => void saveIndexer(false)}>
                {t("setup.later")}
              </Button>
            </div>
          </div>
        </Panel>
      )}

      {step === 2 && (
        <Panel>
          <div className="flex flex-col gap-3">
            <p className="text-muted-foreground text-sm">{t("setup.performance.intro")}</p>
            <OptionCards
              label={t("setup.performance.intro")}
              value={preset}
              disabled={save.isPending}
              options={PRESETS.map((option) => ({
                value: option,
                title: t(PRESET_LABELS[option]),
                description: t(PRESET_HINTS[option]),
              }))}
              onChange={setPreset}
            />
            <div className="flex flex-wrap items-center gap-2">
              <Button disabled={save.isPending} onClick={() => void savePreset()}>
                {t("setup.next")}
              </Button>
              <Button variant="ghost" onClick={() => setStep(3)}>
                {t("setup.later")}
              </Button>
            </div>
          </div>
        </Panel>
      )}


      {step === 3 && (
        <Panel>
          <div className="flex flex-col gap-3">
            <p className="text-muted-foreground text-sm">{t("setup.addon.intro")}</p>
            {urls.length === 0 ? (
              <div className="flex flex-col gap-2">
                <Status tone="warning">{t("setup.addon.no_profile")}</Status>
                <div className="flex flex-wrap items-end gap-2">
                  <Field id="setup-profile-name" label={t("setup.addon.profile_name")}>
                    <Input
                      id="setup-profile-name"
                      disabled={save.isPending}
                      className="w-56"
                      placeholder={t("setup.addon.profile_placeholder")}
                      value={profileName}
                      onChange={(e) => setProfileName(e.target.value)}
                    />
                  </Field>
                  <Button
                    disabled={profileName.trim() === "" || save.isPending}
                    onClick={() => void saveProfile()}
                  >
                    {t("setup.addon.create_profile")}
                  </Button>
                </div>
              </div>
            ) : (
              <ul className="flex flex-col gap-2">
                {urls.map((entry) => (
                  <li key={entry.url} className="flex flex-wrap items-center gap-2">
                    <code className="bg-muted max-w-full truncate rounded px-2 py-1 text-xs">
                      {entry.url}
                    </code>
                    <Button
                      variant="ghost"
                      size="sm"
                      onClick={() =>
                        void copyText(entry.url).then(
                          () => toast.success(t("setup.addon.copied")),
                          (error: unknown) =>
                            toast.error(error instanceof Error ? error.message : String(error)),
                        )
                      }
                    >
                      <Copy /> {t("setup.addon.copy")}
                    </Button>
                    <span className="text-muted-foreground text-xs">{entry.name}</span>
                  </li>
                ))}
              </ul>
            )}
            <div className="flex flex-wrap items-center gap-2">
              <Button onClick={() => finish()}>{t("setup.finish")}</Button>
              <Button variant="ghost" onClick={() => finish("/settings/profiles")}>
                {t("setup.addon.profiles")}
              </Button>
            </div>
          </div>
        </Panel>
      )}
    </div>
  );
}

