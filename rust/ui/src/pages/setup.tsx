// The first-run wizard (#582): provider, indexer, performance preset, addon URL.
// Every step saves on its own, so a half-done wizard is not lost; skipping is remembered
// per browser and never shown again.

import { copyWithToast } from "../copy";
import { useEffect, useRef, useState, type FormEvent } from "react";
import { appOrigin } from "../base";
import { useTranslation } from "react-i18next";
import { useNavigate } from "react-router";
import { ArrowLeft, Check, Copy, Loader2, Plug, SkipForward, TriangleAlert } from "lucide-react";
import type { Schemas } from "../api/client";
import { api, body } from "../api/client";
import type { MessageKey } from "../i18n";
import { useCatalog, usePatchSettings, useSettings, uuid } from "../settings";
import {
  addonUrls,
  indexerFormErrors,
  indexerFromForm,
  newProfileToken,
  OPEN_STEPS,
  performanceWithPreset,
  PRESETS,
  profileFromName,
  providerForm,
  providerFormErrors,
  providerFromForm,
  providerWithProfile,
  SKIPPED_KEY,
  skipStep,
  withIndexer,
  withProfile,
  withProvider,
  withStep,
  type IndexerForm,
  type Preset,
  type ProviderForm,
  type StepState,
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
import { Field, Loading, OptionCards, Panel, Status, TechnicalDetail, Toggle, useTitle } from "../ui";
import { INDEXER_OUTCOMES } from "./indexers";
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
const PROVIDER_IDS: Partial<Record<keyof ProviderForm, string>> = {
  name: "setup-provider-name",
  hostname: "setup-provider-host",
  port: "setup-provider-port",
  maxConnections: "setup-provider-connections",
  username: "setup-provider-user",
  password: "setup-provider-pass",
};
const INDEXER_IDS: Record<keyof IndexerForm, string> = {
  name: "setup-indexer-name",
  url: "setup-indexer-url",
  apiKey: "setup-indexer-key",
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
  const [steps, setSteps] = useState<StepState[]>(OPEN_STEPS);
  // One id and one token per wizard visit: a retried save replaces instead of adding.
  const [providerId] = useState(() => uuid());
  const [profileToken] = useState(newProfileToken);
  const [provider, setProvider] = useState<ProviderForm>(providerForm);
  const [indexer, setIndexer] = useState<IndexerForm>({ name: "", url: "", apiKey: "" });
  const [savedIndexer, setSavedIndexer] = useState<{ name: string; url: string }>();
  const [preset, setPreset] = useState<Preset>("balanced");
  const [profileName, setProfileName] = useState("");
  // Errors wait until a field was filled in and left, or its step was submitted. A field
  // only passed through stays quiet: an error appearing on blur would move the button
  // under the pointer and swallow the click.
  const [edited, setEdited] = useState<ReadonlySet<string>>(new Set());
  const [touched, setTouched] = useState<ReadonlySet<string>>(new Set());
  const [tried, setTried] = useState<ReadonlySet<Step>>(new Set());
  // The test result belongs to the login it checked: editing a field drops it.
  const signature = [
    provider.name.trim(),
    provider.hostname.trim(),
    provider.port,
    provider.tls,
    provider.username.trim(),
    provider.password,
  ].join("\u0000");
  const [checked, setChecked] = useState<{ state: Checked; for: string; error?: string; detail?: string | null }>({
    state: "idle",
    for: "",
  });
  const indexerSignature = [indexer.name, indexer.url, indexer.apiKey].join("\u0000");
  const [indexerCheck, setIndexerCheck] = useState<{
    for: string;
    running?: boolean;
    result?: Schemas["IndexerTest"];
    error?: string;
  }>({ for: "" });
  // Counts edits and step changes, so a slow check cannot save what has changed since.
  const generation = useRef(0);
  const form = useRef<HTMLFormElement>(null);
  const wantsFocus = useRef(false);

  // The next step starts at its first control, so Enter carries on from there.
  useEffect(() => {
    if (!wantsFocus.current || save.isPending) return;
    wantsFocus.current = false;
    form.current
      ?.querySelector<HTMLElement>(
        'input:not([disabled]), [role="combobox"], [role="radio"][aria-checked="true"], button[type="submit"]',
      )
      ?.focus();
  }, [step, save.isPending]);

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

  const goto = (next: Step) => {
    generation.current += 1;
    wantsFocus.current = true;
    save.reset();
    setStep(next);
  };
  const later = (next: Step) => {
    setSteps((all) => skipStep(all, step));
    goto(next);
  };
  const editProvider = (next: ProviderForm) => {
    generation.current += 1;
    setProvider(next);
  };

  /** Saves and reports whether it worked; the failure itself shows above the step. */
  const patch = async (changes: Record<string, unknown>) => {
    try {
      await save.mutateAsync({ changes, revision: view.revision });
      return true;
    } catch {
      return false;
    }
  };

  const testProvider = async () => {
    setChecked({ state: "running", for: signature });
    try {
      const check = (await body(
        api.POST("/api/v1/providers/check", { body: providerFromForm(provider, providerId) }),
      )) as Schemas["ProviderCheck"];
      const ok = !check.error;
      setChecked({
        state: ok ? "ok" : "failed",
        for: signature,
        error: check.error ?? undefined,
        detail: check.detail,
      });
      return ok;
    } catch (error) {
      setChecked({
        state: "failed",
        for: signature,
        error: error instanceof Error ? error.message : String(error),
      });
      return false;
    }
  };
  // A result for another login is not this login's result.
  const tested = checked.for === signature ? checked.state : "idle";

  const providerMissing = providerFormErrors(provider);
  const indexerMissing = indexerFormErrors(indexer);
  const fieldError = (id: string, missing: boolean) =>
    missing && (touched.has(id) || tried.has(step)) ? t("setup.required") : undefined;
  const providerError = (field: keyof ProviderForm) =>
    fieldError(PROVIDER_IDS[field] ?? "", providerMissing.includes(field));
  const indexerError = (field: keyof IndexerForm) =>
    fieldError(INDEXER_IDS[field], indexerMissing.includes(field));
  // Both events bubble, so each step's form watches all its fields.
  const watch = {
    onInput: (event: FormEvent) => {
      const { id } = event.target as HTMLElement;
      setEdited((all) => new Set(all).add(id));
    },
    onBlur: (event: FormEvent) => {
      const { id } = event.target as HTMLElement;
      if (edited.has(id)) setTouched((all) => new Set(all).add(id));
    },
  };
  /** Marks the step's fields and puts the cursor in the first missing one. */
  const blocked = (first: string | undefined) => {
    if (!first) return false;
    setTried((all) => new Set(all).add(step));
    document.getElementById(first)?.focus();
    return true;
  };
  const providerBlocked = () => blocked(PROVIDER_IDS[providerMissing[0] as keyof ProviderForm]);

  const saveProvider = async (state: StepState) => {
    // A retried save replaces this wizard's provider instead of adding it twice, and a
    // changed password after a lost response is stored rather than skipped.
    const next = withProvider(
      view.settings.providers,
      providerId,
      providerFromForm(provider, providerId),
    );
    if (!(await patch({ providers: next }))) return;
    setSteps((all) => withStep(all, 0, state));
    goto(1);
  };

  const submitProvider = async () => {
    if (providerBlocked() || tested === "running") return;
    if (tested === "failed") return saveProvider("warning");
    if (tested !== "ok") {
      const before = generation.current;
      if (!(await testProvider()) || generation.current !== before) return;
    }
    await saveProvider("done");
  };

  const testIndexer = async () => {
    if (blocked(indexerMissing[0] && INDEXER_IDS[indexerMissing[0]])) return;
    setIndexerCheck({ for: indexerSignature, running: true });
    try {
      const result = (await body(
        api.POST("/api/v1/indexers/test", { body: indexerFromForm(indexer) as Schemas["ConnectionDetails"] }),
      )) as Schemas["IndexerTest"];
      setIndexerCheck({ for: indexerSignature, result });
    } catch (error) {
      setIndexerCheck({
        for: indexerSignature,
        error: error instanceof Error ? error.message : String(error),
      });
    }
  };
  const indexerTest = indexerCheck.for === indexerSignature ? indexerCheck : null;

  const submitIndexer = async () => {
    if (blocked(indexerMissing[0] && INDEXER_IDS[indexerMissing[0]])) return;
    const entry = indexerFromForm(indexer);
    const indexers = withIndexer(view.settings.indexers.indexers, entry, savedIndexer);
    if (!(await patch({ indexers: { ...view.settings.indexers, indexers } }))) return;
    setSavedIndexer(entry);
    const failed = indexerTest?.error || (indexerTest?.result && indexerTest.result.outcome !== "ok");
    setSteps((all) => withStep(all, 1, failed ? "warning" : "done"));
    goto(2);
  };

  const submitPreset = async () => {
    if (!(await patch({ performance: performanceWithPreset(view.settings.performance, preset) }))) return;
    setSteps((all) => withStep(all, 2, "done"));
    goto(3);
  };

  const submitProfile = async () => {
    const profile = profileFromName(profileName, profileToken);
    if (profileName.trim() === "") return void blocked("setup-profile-name");
    if (!(await patch({ profiles: { profiles: withProfile(view.settings.profiles.profiles, profile) } }))) return;
    setSteps((all) => withStep(all, 3, "done"));
    wantsFocus.current = true;
  };

  const onSubmit = (event: FormEvent, submit: () => unknown) => {
    event.preventDefault();
    if (!save.isPending) void submit();
  };

  const stateLabel = {
    done: t("setup.state.done"),
    warning: t("setup.state.warning"),
    skipped: t("setup.state.skipped"),
  };

  const back = step > 0 && (
    <Button type="button" variant="ghost" onClick={() => goto((step - 1) as Step)}>
      <ArrowLeft /> {t("setup.back")}
    </Button>
  );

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
        {SLUGS.map((slug, index) => {
          const state = steps[index] ?? "open";
          const current = index === step;
          const look = cn(
            "flex items-center gap-1 rounded-md border px-2 py-1",
            state === "open" && "text-muted-foreground",
            state === "done" && "border-success text-success",
            state === "warning" && "border-warning text-warning",
            state === "skipped" && "text-muted-foreground border-dashed",
            current && "border-primary text-primary",
          );
          const content = (
            <>
              {state === "done" && <Check aria-hidden className="size-3" />}
              {state === "warning" && <TriangleAlert aria-hidden className="size-3" />}
              {state === "skipped" && <SkipForward aria-hidden className="size-3" />}
              {t(STEP_LABELS[slug])}
              {state !== "open" && <span className="sr-only">, {stateLabel[state]}</span>}
            </>
          );
          return (
            <li key={slug} aria-current={current ? "step" : undefined}>
              {current || state === "open" ? (
                <span className={look}>{content}</span>
              ) : (
                <button
                  type="button"
                  className={cn(look, "hover:bg-accent min-h-7 cursor-pointer")}
                  onClick={() => goto(index as Step)}
                >
                  {content}
                </button>
              )}
            </li>
          );
        })}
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

      {save.isError && <Status tone="destructive" wrap>{save.error.message}</Status>}


      {step === 0 && (
        <Panel className="p-4">
          <form ref={form} noValidate {...watch} className="flex flex-col gap-3" onSubmit={(event) => onSubmit(event, submitProvider)}>
            <p className="text-muted-foreground text-sm">{t("setup.provider.intro")}</p>
            <Field
              id="setup-provider-catalog"
              label={t("setup.provider.catalog")}
              hint={t("setup.provider.catalog_hint")}
            >
              <Select
                value={provider.profile ?? CUSTOM}
                onValueChange={(value) =>
                  editProvider(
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
              error={providerError("name")}
            >
              <Input
                id="setup-provider-name"
                disabled={save.isPending}
                value={provider.name}
                onChange={(e) => editProvider({ ...provider, name: e.target.value })}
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
              error={providerError("hostname")}
            >
              <Input
                id="setup-provider-host"
                disabled={save.isPending || provider.profile !== null}
                value={provider.hostname}
                onChange={(e) => editProvider({ ...provider, hostname: e.target.value })}
              />
            </Field>
            <div className="flex flex-wrap gap-3">
              <Field
                id="setup-provider-port"
                label={t("setup.provider.port")}
                error={providerError("port")}
              >
                <Input
                  id="setup-provider-port"
                  disabled={save.isPending || provider.profile !== null}
                  type="number"
                  className="w-28"
                  value={provider.port}
                  onChange={(e) => editProvider({ ...provider, port: Number(e.target.value) })}
                />
              </Field>
              <Field
                id="setup-provider-connections"
                label={t("setup.provider.connections")}
                hint={t("setup.provider.connections_hint")}
                error={providerError("maxConnections")}
              >
                <Input
                  id="setup-provider-connections"
                  disabled={save.isPending}
                  type="number"
                  className="w-28"
                  value={provider.maxConnections}
                  onChange={(e) =>
                    editProvider({ ...provider, maxConnections: Number(e.target.value) })
                  }
                />
              </Field>
            </div>
            <Field
              id="setup-provider-user"
              label={t("setup.provider.username")}
              error={providerError("username")}
            >
              <Input
                id="setup-provider-user"
                disabled={save.isPending}
                autoComplete="off"
                value={provider.username}
                onChange={(e) => editProvider({ ...provider, username: e.target.value })}
              />
            </Field>
            <Field
              id="setup-provider-pass"
              label={t("setup.provider.password")}
              error={providerError("password")}
            >
              <Input
                id="setup-provider-pass"
                disabled={save.isPending}
                type="password"
                autoComplete="off"
                value={provider.password}
                onChange={(e) => editProvider({ ...provider, password: e.target.value })}
              />
            </Field>
            <Toggle
              id="setup-provider-tls"
              label={t("setup.provider.tls")}
              hint={t("setup.provider.tls_hint")}
              checked={provider.tls}
              disabled={save.isPending}
              onChange={(tls) => editProvider({ ...provider, tls })}
            />
            {tested === "failed" && (
              <div className="flex flex-col gap-1">
                <Status tone="destructive" wrap>{checked.error ?? t("setup.provider.check_failed")}</Status>
                <TechnicalDetail text={checked.detail} />
              </div>
            )}
            {tested === "ok" && <Status tone="success">{t("setup.provider.check_ok")}</Status>}
            <div className="flex flex-wrap items-center gap-2">
              <Button
                type="button"
                variant="secondary"
                disabled={tested === "running"}
                onClick={() => {
                  if (!providerBlocked()) void testProvider();
                }}
              >
                {tested === "running" ? <Loader2 className="animate-spin" /> : <Plug />}{" "}
                {t("setup.provider.test")}
              </Button>
              <Button type="submit" disabled={save.isPending || tested === "running"}>
                {tested === "failed" ? t("setup.save_anyway") : t("setup.next")}
              </Button>
              <Button type="button" variant="ghost" onClick={() => later(1)}>
                {t("setup.later")}
              </Button>
            </div>
          </form>
        </Panel>
      )}

      {step === 1 && (
        <Panel className="p-4">
          <form ref={form} noValidate {...watch} className="flex flex-col gap-3" onSubmit={(event) => onSubmit(event, submitIndexer)}>
            <p className="text-muted-foreground text-sm">{t("setup.indexer.intro")}</p>
            <Field id="setup-indexer-name" label={t("setup.indexer.name")} error={indexerError("name")}>
              <Input
                id="setup-indexer-name"
                disabled={save.isPending}
                value={indexer.name}
                onChange={(e) => setIndexer({ ...indexer, name: e.target.value })}
              />
            </Field>
            <Field
              id="setup-indexer-url"
              label={t("setup.indexer.url")}
              hint={t("setup.indexer.url_hint")}
              error={indexerError("url")}
            >
              <Input
                id="setup-indexer-url"
                disabled={save.isPending}
                value={indexer.url}
                onChange={(e) => setIndexer({ ...indexer, url: e.target.value })}
              />
            </Field>
            <Field id="setup-indexer-key" label={t("setup.indexer.api_key")} error={indexerError("apiKey")}>
              <Input
                id="setup-indexer-key"
                disabled={save.isPending}
                type="password"
                autoComplete="off"
                value={indexer.apiKey}
                onChange={(e) => setIndexer({ ...indexer, apiKey: e.target.value })}
              />
            </Field>
            {indexerTest?.result && (
              <div className="flex flex-col gap-1">
                <Status tone={indexerTest.result.outcome === "ok" ? "success" : "destructive"} wrap>
                  {t(INDEXER_OUTCOMES[indexerTest.result.outcome])}
                </Status>
                <TechnicalDetail text={indexerTest.result.detail} />
              </div>
            )}
            {indexerTest?.error && <Status tone="destructive" wrap>{indexerTest.error}</Status>}
            <div className="flex flex-wrap items-center gap-2">
              {back}
              <Button
                type="button"
                variant="secondary"
                disabled={indexerTest?.running}
                onClick={() => void testIndexer()}
              >
                {indexerTest?.running ? <Loader2 className="animate-spin" /> : <Plug />}{" "}
                {t("settings.indexers.test.action")}
              </Button>
              <Button type="submit" disabled={save.isPending}>
                {t("setup.indexer.add")}
              </Button>
              <Button type="button" variant="ghost" disabled={save.isPending} onClick={() => later(2)}>
                {t("setup.later")}
              </Button>
            </div>
          </form>
        </Panel>
      )}

      {step === 2 && (
        <Panel className="p-4">
          <form
            ref={form}
            noValidate
            {...watch}
            className="flex flex-col gap-3"
            onSubmit={(event) => onSubmit(event, submitPreset)}
            // The radio group swallows Enter; here it means "go on".
            onKeyDownCapture={(event) => {
              if (event.key === "Enter" && (event.target as HTMLElement).getAttribute("role") === "radio") {
                event.preventDefault();
                event.currentTarget.requestSubmit();
              }
            }}
          >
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
              {back}
              <Button type="submit" disabled={save.isPending}>
                {t("setup.next")}
              </Button>
              <Button type="button" variant="ghost" onClick={() => later(3)}>
                {t("setup.later")}
              </Button>
            </div>
          </form>
        </Panel>
      )}

      {step === 3 && (
        <Panel className="p-4">
          <form
            ref={form}
            noValidate
            {...watch}
            className="flex flex-col gap-3"
            onSubmit={(event) => onSubmit(event, urls.length === 0 ? submitProfile : () => finish())}
          >
            <p className="text-muted-foreground text-sm">{t("setup.addon.intro")}</p>
            {urls.length === 0 ? (
              <div className="flex flex-col gap-2">
                <Status tone="warning">{t("setup.addon.no_profile")}</Status>
                <div className="flex flex-wrap items-end gap-2">
                  <Field
                    id="setup-profile-name"
                    label={t("setup.addon.profile_name")}
                    error={fieldError("setup-profile-name", profileName.trim() === "")}
                  >
                    <Input
                      id="setup-profile-name"
                      disabled={save.isPending}
                      className="w-56"
                      placeholder={t("setup.addon.profile_placeholder")}
                      value={profileName}
                      onChange={(e) => setProfileName(e.target.value)}
                    />
                  </Field>
                  <Button type="submit" disabled={save.isPending}>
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
                      type="button"
                      variant="ghost"
                      size="sm"
                      onClick={() => void copyWithToast(entry.url, t("setup.addon.copied"))}
                    >
                      <Copy /> {t("setup.addon.copy")}
                    </Button>
                    <span className="text-muted-foreground text-xs">{entry.name}</span>
                  </li>
                ))}
              </ul>
            )}
            <div className="flex flex-wrap items-center gap-2">
              {back}
              {urls.length === 0 ? (
                <Button key="finish-early" type="button" variant="secondary" onClick={() => finish()}>
                  {t("setup.finish")}
                </Button>
              ) : (
                <Button key="finish" type="submit">
                  {t("setup.finish")}
                </Button>
              )}
              <Button type="button" variant="ghost" onClick={() => finish("/settings/profiles")}>
                {t("setup.addon.profiles")}
              </Button>
            </div>
          </form>
        </Panel>
      )}
    </div>
  );
}
