// The first-run wizard (#582): provider, optional indexer, performance preset, addon URL.
// Every step saves on its own, so a half-done wizard is not lost; skipping is remembered
// per browser and never shown again.

import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Navigate, useNavigate } from "react-router";
import { Check, Copy, Loader2, Plug, SkipForward } from "lucide-react";
import type { Schemas } from "../api/client";
import { api, body } from "../api/client";
import { copyText, usePatchSettings, useSettings } from "../settings";
import {
  addonUrls,
  indexerFormError,
  indexerFromForm,
  isFirstRun,
  PRESETS,
  providerForm,
  providerFormError,
  providerFromForm,
  SKIPPED_KEY,
  type IndexerForm,
  type Preset,
  type ProviderForm,
} from "../setup";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { choiceCard, Field, Loading, Panel, Status, Toggle, useTitle } from "../ui";
import { cn } from "@/lib/utils";

type Step = 0 | 1 | 2 | 3;

export function Setup() {
  useTitle("setup.tab");
  const { t } = useTranslation();
  const navigate = useNavigate();
  const settings = useSettings();
  const save = usePatchSettings();
  const [step, setStep] = useState<Step>(0);
  const [provider, setProvider] = useState<ProviderForm>(providerForm);
  const [indexer, setIndexer] = useState<IndexerForm>({ name: "", url: "", apiKey: "" });
  const [preset, setPreset] = useState<Preset>("balanced");
  const [checked, setChecked] = useState<"idle" | "running" | "ok" | "failed">("idle");
  const [checkError, setCheckError] = useState<string | null>(null);

  if (settings.isPending) return <Loading />;
  if (settings.isError) return <Status tone="destructive">{settings.error.message}</Status>;
  const view = settings.data;
  // A restored install is done before it starts; a browser that skipped stays skipped.
  if (step === 0 && (!isFirstRun(view.settings) || localStorage.getItem(SKIPPED_KEY) === "1")) {
    return <Navigate to="/overview" replace />;
  }

  const finish = (to = "/overview") => {
    localStorage.setItem(SKIPPED_KEY, "1");
    void navigate(to);
  };

  const patch = (changes: Record<string, unknown>) =>
    save.mutateAsync({ changes, revision: view.revision });

  const testProvider = async () => {
    setChecked("running");
    setCheckError(null);
    try {
      const check = (await body(
        api.POST("/api/v1/providers/check", {
          body: providerFromForm(provider, crypto.randomUUID()),
        }),
      )) as Schemas["ProviderCheck"];
      if (check.error) {
        setChecked("failed");
        setCheckError(check.error);
        return;
      }
      setChecked("ok");
    } catch (error) {
      setChecked("failed");
      setCheckError(error instanceof Error ? error.message : String(error));
    }
  };

  const saveProvider = async () => {
    await patch({
      providers: [...view.settings.providers, providerFromForm(provider, crypto.randomUUID())],
    });
    setStep(1);
  };

  const saveIndexer = async (add: boolean) => {
    if (add) {
      await patch({
        indexers: {
          ...view.settings.indexers,
          indexers: [...view.settings.indexers.indexers, indexerFromForm(indexer)],
        },
      });
    }
    setStep(2);
  };

  const savePreset = async () => {
    await patch({ performance: { ...view.settings.performance, preset } });
    setStep(3);
  };

  const formError = providerFormError(provider);
  const urls = addonUrls(location.origin, view.settings);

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
        {(
          ["provider", "indexer", "performance", "addon"] as const
        ).map((slug, index) => (
          <li
            key={slug}
            className={cn(
              "rounded-md border px-2 py-1",
              index === step ? "border-primary text-primary" : "text-muted-foreground",
              index < step && "border-success text-success",
            )}
          >

      {step === 0 && (
        <Panel>
          <div className="flex flex-col gap-3">
            <p className="text-muted-foreground text-sm">{t("setup.provider.intro")}</p>
            <Field
              id="setup-provider-name"
              label={t("setup.provider.name")}
              error={formError === "name" ? t("setup.required") : undefined}
            >
              <Input
                id="setup-provider-name"
                value={provider.name}
                onChange={(e) => setProvider({ ...provider, name: e.target.value })}
              />
            </Field>
            <Field
              id="setup-provider-host"
              label={t("setup.provider.hostname")}
              hint={t("setup.provider.hostname_hint")}
              error={formError === "hostname" ? t("setup.required") : undefined}
            >
              <Input
                id="setup-provider-host"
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
              onChange={(tls) => setProvider({ ...provider, tls })}
            />
            {checked === "failed" && (
              <Status tone="destructive">{checkError ?? t("setup.provider.check_failed")}</Status>
            )}
            {checked === "ok" && <Status tone="success">{t("setup.provider.check_ok")}</Status>}
            <div className="flex flex-wrap items-center gap-2">
              <Button
                variant="secondary"
                disabled={formError !== null || checked === "running"}
                onClick={() => void testProvider()}
              >
                {checked === "running" ? <Loader2 className="animate-spin" /> : <Plug />}{" "}
                {t("setup.provider.test")}
              </Button>
              <Button disabled={formError !== null || save.isPending} onClick={() => void saveProvider()}>
                {t("setup.next")}
              </Button>
              <Button variant="ghost" onClick={() => setStep(1)}>
                {t("setup.later")}
              </Button>
            </div>
            {save.isError && <Status tone="destructive">{save.error.message}</Status>}
          </div>
        </Panel>
      )}

            {index < step && <Check className="mr-1 inline size-3" />}
            {t(`setup.steps.${slug}`)}
          </li>
        ))}
      </ol>

      {step === 1 && (
        <Panel>
          <div className="flex flex-col gap-3">
            <p className="text-muted-foreground text-sm">{t("setup.indexer.intro")}</p>
            <Field id="setup-indexer-name" label={t("setup.indexer.name")}>
              <Input
                id="setup-indexer-name"
                value={indexer.name}
                onChange={(e) => setIndexer({ ...indexer, name: e.target.value })}
              />
            </Field>
            <Field id="setup-indexer-url" label={t("setup.indexer.url")} hint={t("setup.indexer.url_hint")}>
              <Input
                id="setup-indexer-url"
                value={indexer.url}
                onChange={(e) => setIndexer({ ...indexer, url: e.target.value })}
              />
            </Field>
            <Field id="setup-indexer-key" label={t("setup.indexer.api_key")}>
              <Input
                id="setup-indexer-key"
                type="password"
                autoComplete="off"
                value={indexer.apiKey}
                onChange={(e) => setIndexer({ ...indexer, apiKey: e.target.value })}
              />
            </Field>
            {indexerFormError(indexer) && <Status tone="warning">{t("setup.indexer.partial")}</Status>}
            <div className="flex flex-wrap items-center gap-2">
              <Button disabled={indexerFormError(indexer) || save.isPending} onClick={() => void saveIndexer(true)}>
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
            <div className="grid gap-2 sm:grid-cols-3">
              {PRESETS.map((option) => (
                <Card key={option} className={cn(choiceCard, preset === option && "border-primary")}>
                  <CardContent className="p-3">
                    <button type="button" className="text-left" onClick={() => setPreset(option)}>
                      <span className="block font-medium">{t(`setup.performance.${option}`)}</span>
                      <span className="text-muted-foreground block text-xs">
                        {t(`setup.performance.${option}_hint`)}
                      </span>
                    </button>
                  </CardContent>
                </Card>
              ))}
            </div>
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
              <Status tone="warning">{t("setup.addon.no_profile")}</Status>
            ) : (
              <ul className="flex flex-col gap-2">
                {urls.map((entry) => (
                  <li key={entry.url} className="flex flex-wrap items-center gap-2">
                    <code className="bg-muted max-w-full truncate rounded px-2 py-1 text-xs">
                      {entry.url}
                    </code>
                    <Button variant="ghost" size="sm" onClick={() => void copyText(entry.url)}>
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

