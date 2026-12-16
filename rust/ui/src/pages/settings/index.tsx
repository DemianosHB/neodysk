import { type FormEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { BASE_PATH, appOrigin } from "../../base";
import { useTranslation } from "react-i18next";
import { CircleAlert, Loader2 } from "lucide-react";
import { Navigate, useBlocker, useParams } from "react-router";
import { toast } from "sonner";
import { HttpError, type Schemas } from "../../api/client";
import { useAuth } from "../../auth";
import { type Settings as Doc, useSaveSettings, useSettings } from "../../settings";
import { PreviewDialog, previewKind, type PreviewRequest } from "../../library";
import { DatabasePanel } from "../../database";
import { AddonAccess } from "../addon-access";
import { IndexersPanel, ProfilesPanel, ProwlarrPanel, WatchtowerSettings } from "../fork-settings";
import { GrabSettings, PlaySettings, PreflightSettings, RepairSettings, SearchSettings } from "../v1-behavior-settings";
import { WardenPanel } from "../warden";
import { NotificationsPanel } from "../notifications";
import { Button } from "@/components/ui/button";
import { DiscardDialog, Failure, InfoTip, Loading, Locked, PageHeader } from "../../ui";
import { ArrInstances } from "../arr";
import { Providers } from "../providers";
import { AccessSettings } from "./access";
import { BackupsSettings, ExperimentsSettings, MaintenanceSettings } from "./maintenance";
import { WebdavSettings } from "./webdav";
import { RestartBanner } from "./restart-banner";
import { HealthSettings } from "./health";
import { CategoryNav } from "./nav";
import { type SettingsForm, SettingsFormProvider, useStatus } from "./form";
import { LibrarySettings } from "./library";
import { at, categories, categoryDescriptions, categoryDiscards, categoryTitles, rebase, refusedMessages, same } from "./model";
import { RecommendationsLink } from "./recommendations-link";
import { TlsSettings } from "./tls";
import { DownloadClientSettings } from "./download-client";
import { MountSettings, PerformanceSection } from "./mount";
import { NetworkSettings } from "./network";
import { NntpSettings } from "./nntp";
import { ImportsSettings } from "./imports";

export function Settings() {
  const { t } = useTranslation();
  const { category: slug } = useParams();
  const category = categories.find((c) => c.slug === slug);
  const settings = useSettings();
  const save = useSaveSettings();
  const auth = useAuth();
  const status = useStatus(slug === "mount" || slug === "access");
  const [draft, setDraft] = useState<Doc | null>(null);
  const [preview, setPreview] = useState<PreviewRequest | null>(null);
  const [refused, setRefused] = useState<PreviewRequest | null>(null);
  // The server document the draft started from, so updates from elsewhere keep the user's edits.
  const base = useRef<Doc | null>(null);
  // The draft the last save sent, so a field error goes once the user edits that field.
  const submitted = useRef<Doc | null>(null);
  useEffect(() => {
    if (!settings.data) return;
    const next = settings.data.settings;
    // React may run the updater after this effect returns, so it must not read the ref.
    const prev = base.current;
    setDraft((d) => (d && prev ? (rebase(d, prev, next) as Doc) : next));
    base.current = next;
  }, [settings.data]);
  const dirty = !!draft && !!settings.data && !same(draft, settings.data.settings);
  const blocker = useBlocker(({ currentLocation, nextLocation }) => dirty && currentLocation.pathname !== nextLocation.pathname);
  useEffect(() => {
    if (!dirty) return;
    const warn = (e: BeforeUnloadEvent) => e.preventDefault();
    addEventListener("beforeunload", warn);
    return () => removeEventListener("beforeunload", warn);
  }, [dirty]);

  if (slug === "admin-api" || slug === "authentication") return <Navigate to="/settings/access" replace />;
  if (slug === "support") return <Navigate to="/system" replace />;
  if (!category) return <Navigate to={`/settings/${categories[0].slug}`} replace />;
  if (settings.isPending) return <Loading />;
  if (settings.isError) return <Failure error={settings.error} />;
  if (!draft) return <Loading />;

  const view = settings.data;
  const locked = (path: string) => view.locked.some((l) => l === path || path.startsWith(`${l}.`) || l.startsWith(`${path}.`));
  const patch = <K extends keyof Doc>(key: K, value: Partial<Doc[K]>) =>
    setDraft((d) => (d ? { ...d, [key]: { ...d[key], ...value } } : d));
  // The server may rewrite what it stores (secrets come back masked), so the saved document replaces the draft.
  const reset = (doc: Doc) => {
    setDraft(doc);
    setRefused(null);
  };
  const saved = view.settings;
  // The hosts of the enabled indexers: always on the NZB-fetch allowlist, never typed by hand.
  const indexerHosts = [
    ...new Set(
      draft.indexers.indexers
        .filter((indexer) => indexer.enabled)
        .flatMap((indexer) => (URL.canParse(indexer.url) ? [new URL(indexer.url).hostname.toLowerCase()] : [])),
    ),
  ].filter((host) => host !== "");
  const ssoSaved = saved.auth.oidc.issuer !== "";
  const proven = auth.data?.method === "sso" && auth.data.sso_current;
  // What the SSO proof covers: not the display name, and the public URL only while it supplies the redirect URI.
  const proofFields = ({ display_name: _, ...rest }: Schemas["Oidc"]) => rest;
  const ssoEdited =
    !same(proofFields(draft.auth.oidc), proofFields(saved.auth.oidc)) ||
    (!saved.auth.oidc.redirect_uri && draft.network.public_url !== saved.network.public_url);
  // Only saved-on → off needs proof; with password sign-in already off, SSO stays editable.
  const passwordOff =
    (saved.auth.local_login || !ssoSaved) && !(draft.auth.local_login || draft.auth.oidc.issuer.trim() === "");
  const passwordOffRefusal = !passwordOff
    ? undefined
    : ssoEdited
      ? t("settings.access.local_login.refused_edited")
      : !proven
        ? t("settings.access.local_login.refused_unproven")
        : undefined;
  // Setting SSO up keeps password sign-in on until an SSO sign-in has worked.
  const oidc = (v: Partial<Schemas["Oidc"]>) =>
    patch("auth", { oidc: { ...draft.auth.oidc, ...v }, ...(!ssoSaved && { local_login: true }) });
  const callback = `${draft.network.public_url || appOrigin()}${draft.network.public_url ? BASE_PATH : ""}/auth/oidc/callback`;
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (passwordOffRefusal) {
      toast.error(passwordOffRefusal);
      return;
    }
    submitted.current = draft;
    save.mutate(draft, {
      onSuccess: (view) => {
        reset(view.settings);
        toast.success(t("settings.save.done"));
      },
    });
  };
  /** A setting's label. `tip.about` labels the tip button: "About library folders". */
  const label = (text: string, path: string, tip?: { about: string; text: ReactNode }) => (
    <>
      {text}
      {tip && <InfoTip label={tip.about}>{tip.text}</InfoTip>}
      <Locked locked={locked(path)} />
    </>
  );
  /** Whether the last save failed on this field, edited since or not. */
  const rejected = (path: string) => save.error instanceof HttpError && save.error.path === path;
  /**
   * The save error, on the field it is about, until that field or a field in `also`
   * changes. `also` lists the other fields the server check reads.
   */
  const invalid = (path: string, ...also: string[]) =>
    save.error instanceof HttpError &&
    save.error.path === path &&
    [path, ...also].every((p) => same(at(draft, p), at(submitted.current, p)))
      ? save.error.message
      : undefined;
  /** `invalid()` for a field on this page: the server writes the message, so it is marked as English. */
  const fieldError = (path: string, ...also: string[]) => {
    const message = invalid(path, ...also);
    return message && <span lang="en">{message}</span>;
  };
  const address = new URL(URL.canParse(saved.network.public_url) ? saved.network.public_url : location.origin);
  const addressHint = saved.network.public_url ? t("settings.address.public_url") : t("settings.address.browser");
  /** Changes that convert library files go through a preview of the saved settings. */
  const previewChange = (req: PreviewRequest) => {
    if (dirty) setRefused(req);
    else setPreview(req);
  };

  const form: SettingsForm = {
    category, draft, saved, view, locked, patch, label, rejected, invalid, fieldError, previewChange, address, addressHint,
    status, auth, indexerHosts, ssoSaved, proven, ssoEdited, passwordOff, passwordOffRefusal, oidc, callback, save, reset, submit, setDraft,
  };

  return (
    <>
      <PageHeader
        title={t("settings.title")}
        description={t("settings.description")}
        tab={[t(categoryTitles[category.slug]), t("settings.title")]}
      >
        <RecommendationsLink />
      </PageHeader>
      <RestartBanner required={view.restart_required} />
      <div className="grid gap-6 md:grid-cols-[12rem_1fr] md:gap-10">
        <CategoryNav current={category} />
        <div className="min-w-0">
          {category.slug === "providers" && <Providers title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />}
          {category.slug === "arr" && <ArrInstances title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />}
          {category.slug === "database" && <DatabasePanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />}
          {category.slug === "watchtower" && (
            <WatchtowerSettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          {category.slug === "indexers" && (
            <IndexersPanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          {category.slug === "profiles" && (
            <div className="flex flex-col gap-6">
              <ProfilesPanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
              <AddonAccess />
            </div>
          )}
          {category.slug === "prowlarr" && (
            <ProwlarrPanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          {category.slug === "warden" && (
            <WardenPanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          {category.slug === "notifications" && (
            <NotificationsPanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          {category.slug === "repair" && (
            <RepairSettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          {category.slug === "search" && (
            <SearchSettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          {category.slug === "preflight" && (
            <PreflightSettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          {category.slug === "play" && (
            <PlaySettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          {category.slug === "grab" && (
            <GrabSettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          <SettingsFormProvider value={form}>
          <form id="settings" onSubmit={submit}>
            {category.slug === "download-client" && <DownloadClientSettings />}
            {category.slug === "library" && <LibrarySettings />}
            {category.slug === "imports" && <ImportsSettings />}
            {category.slug === "health" && <HealthSettings />}
            {category.slug === "backups" && <BackupsSettings />}
            {category.slug === "maintenance" && <MaintenanceSettings />}
            {category.slug === "experiments" && <ExperimentsSettings />}
            {category.slug === "webdav" && <WebdavSettings />}
            {category.slug === "mount" && <MountSettings />}
            {category.slug === "performance" && <PerformanceSection />}
            {category.slug === "access" && <AccessSettings />}
            {category.slug === "network" && <NetworkSettings />}
            {category.slug === "nntp" && <NntpSettings />}
            {category.slug === "tls" && <TlsSettings />}
          </form>
          </SettingsFormProvider>
        </div>
      </div>
      <PreviewDialog request={preview} onClose={() => setPreview(null)} />
      <DiscardDialog
        open={blocker.state === "blocked"}
        description={t(categoryDiscards[category.slug])}
        onKeep={() => blocker.reset?.()}
        onDiscard={() => {
          reset(view.settings);
          save.reset();
          blocker.proceed?.();
        }}
      />

      {(dirty || save.isError) && (
        <div className="bg-background/90 sticky bottom-0 -mx-4 mt-8 flex items-center justify-end gap-2 border-t px-4 py-3 backdrop-blur lg:-mx-8 lg:px-8">
          {save.isError || (refused && dirty) ? (
            <p role="alert" className="text-destructive mr-auto flex items-start gap-2">
              <CircleAlert className="mt-0.5 size-4 shrink-0" />
              {save.isError ? (
                // The server writes this reason, so it stays English on a translated page.
                <span lang="en">{save.error.message}</span>
              ) : (
                t(refusedMessages[previewKind(refused!)])
              )}
            </p>
          ) : (
            <span className="text-muted-foreground mr-auto">{t("settings.save.unsaved")}</span>
          )}
          <Button
            type="button"
            variant="outline"
            disabled={!dirty || save.isPending}
            onClick={() => {
              reset(view.settings);
              save.reset();
            }}
          >
            {t("settings.save.discard")}
          </Button>
          <Button form="settings" disabled={!dirty || save.isPending}>
            {save.isPending && <Loader2 className="animate-spin" />}
            {save.isPending ? t("settings.save.saving") : t("settings.save.save")}
          </Button>
        </div>
      )}
    </>
  );
}