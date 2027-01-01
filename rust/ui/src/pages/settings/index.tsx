import { type FormEvent, type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";
import { BASE_PATH, appOrigin } from "../../base";
import { Trans, useTranslation } from "react-i18next";
import { CircleAlert, Loader2 } from "lucide-react";
import { Link, Navigate, useBlocker, useParams } from "react-router";
import { toast } from "sonner";
import { HttpError, type Schemas } from "../../api/client";
import { useAuth } from "../../auth";
import { useQueryClient } from "@tanstack/react-query";
import { bucketGate, bucketVisibility } from "../../par2-bucket";
import { bucketOffMessage, tested, useBucketCheck, useBucketEstimate } from "../par2-bucket";
import { type Settings as Doc, type SettingsView, useSaveSettings, useSettings } from "../../settings";
import { PreviewDialog, previewKind, type PreviewRequest } from "../../library";
import { DatabasePanel } from "../../database";
import { AddonAccess } from "../addon-access";
import { ProfilesPanel, ProwlarrPanel } from "../fork-settings";
import { WatchtowerSettings } from "../watchtower-settings";
import { IndexersPanel } from "../indexers";
import { GrabSettings, PlaySettings, PreflightSettings, RepairSettings, SearchSettings } from "../v1-behavior-settings";
import { WardenPanel } from "../warden";
import { NotificationsPanel } from "../notifications";
import { Button } from "@/components/ui/button";
import { focusSectionTitle } from "@/components/ui/return-focus";
import { ConfirmDialog, DiscardDialog, Failure, InfoTip, Loading, Locked, NotRefreshed, PageHeader, ReadFailure } from "../../ui";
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
import { at, categories, categoryDescriptions, categoryDiscards, categoryTitles, inlineLink, rebase, refusedMessages, same } from "./model";
import { RecommendationsLink } from "./recommendations-link";
import { TlsSettings } from "./tls";
import { useSettingTarget } from "./use-setting-target";
import { DownloadClientSettings } from "./download-client";
import { MountSettings, PerformanceSection } from "./mount";
import { NetworkSettings } from "./network";
import { NntpSettings } from "./nntp";
import { ImportsSettings } from "./imports";

/** Keeps a focused control above the save bar: the browser scrolls as if the page ended where the bar starts. */
const reserveSaveBar = (bar: HTMLDivElement | null) => {
  if (!bar) return;
  const page = document.documentElement;
  let height = innerHeight;
  const reserve = () => {
    const before = height;
    height = innerHeight;
    page.style.scrollPaddingBottom = `${bar.offsetHeight}px`;
    // The bar also appears over a field that is being edited. A control below the window is one the user scrolled away from.
    const focused = document.activeElement;
    if (!focused || bar.contains(focused) || !bar.closest("main")?.contains(focused)) return;
    const { top, bottom } = focused.getBoundingClientRect();
    if (top < before && bottom > bar.getBoundingClientRect().top) focused.scrollIntoView({ block: "nearest" });
  };
  // Its height changes with the message in it and with the width of the page.
  const observer = new ResizeObserver(reserve);
  observer.observe(bar);
  addEventListener("resize", reserve);
  return () => {
    observer.disconnect();
    removeEventListener("resize", reserve);
    page.style.scrollPaddingBottom = "";
  };
};

export function Settings() {
  const { t } = useTranslation();
  const { category: slug } = useParams();
  const category = categories.find((c) => c.slug === slug);
  const settings = useSettings();
  const save = useSaveSettings();
  const client = useQueryClient();
  const bucketCheck = useBucketCheck();
  const bucketTest = useRef<HTMLButtonElement>(null);
  const saveButton = useRef<HTMLButtonElement>(null);
  const [shortenHistory, setShortenHistory] = useState(false);
  const [bucketOff, setBucketOff] = useState(false);
  const bucketEstimate = useBucketEstimate(slug === "health" && !!settings.data && bucketVisibility(settings.data) === "settings");
  const auth = useAuth();
  const statusRead = useStatus(slug === "mount" || slug === "access");
  const status = statusRead.data;
  const [draft, setDraft] = useState<Doc | null>(null);
  const [preview, setPreview] = useState<PreviewRequest | null>(null);
  const [refused, setRefused] = useState<PreviewRequest | null>(null);
  // Remounts category inputs, whose unfinished text is not in the draft.
  const [discards, setDiscards] = useState(0);
  // Stored secrets whose Clear button was used, kept with the draft across conditional fields.
  const [cleared] = useState(() => new Set<string>());
  // Text in a category input that is not a chip yet, so the draft does not have it.
  const [unfinished, setUnfinished] = useState(false);
  // The server document the draft started from, so updates from elsewhere keep the user's edits.
  const base = useRef<Doc | null>(null);
  // The revision of `base`: a save is refused when the server has moved on since.
  const baseRevision = useRef("");
  // The draft the last save sent, so a field error goes once the user edits that field.
  const submitted = useRef<Doc | null>(null);
  // Every draft sent since `base` was read, until the page has taken in how those saves ended.
  const inFlight = useRef<Doc[]>([]);
  // Set after a failed save whose settings could not be read again: when the page last read them. Until it reads
  // them, it cannot tell whether that save was stored.
  const [unread, setUnread] = useState<number | null>(null);
  // Discard is reading the settings.
  const [discarding, setDiscarding] = useState(false);
  // The draft on the page now, so a finished save knows whether edits followed it.
  const latest = useRef(draft);
  useLayoutEffect(() => {
    latest.current = draft;
  }, [draft]);
  const saving = save.isPending;
  const { data: loaded, dataUpdatedAt: loadedAt } = settings;
  useEffect(() => {
    // Server data waits while a save runs: only its end tells what the draft is based on.
    if (!loaded || saving || (unread !== null && loadedAt <= unread)) return;
    const next = loaded.settings;
    // React may run the updater after this effect returns, so it must not read the refs.
    const prev = base.current;
    const seen = [prev, ...inFlight.current];
    // An edit made after a save was sent stays, even one back to the old value.
    setDraft((d) => (d && prev ? (rebase(d, seen, next) as Doc) : next));
    base.current = next;
    baseRevision.current = loaded.revision;
    inFlight.current = [];
    setUnread(null);
  }, [loaded, loadedAt, saving, unread]);
  // While a save runs or its end is unknown, even the old value may be a change from what the server holds.
  const unsettled = saving || unread !== null;
  const dirty = !!draft && !!loaded && (unsettled || !same(draft, loaded.settings));
  const leaving = dirty || unfinished;
  // The page stays mounted when the category changes; what belongs to the category left behind goes.
  const { reset: forgetSave } = save;
  const { reset: forgetCheck } = bucketCheck;
  useEffect(() => {
    forgetSave();
    forgetCheck();
    setRefused(null);
    setPreview(null);
    setBucketOff(false);
    setUnfinished(false);
    cleared.clear();
  }, [slug, forgetSave, forgetCheck, cleared]);
  const blocker = useBlocker(({ currentLocation, nextLocation }) => leaving && currentLocation.pathname !== nextLocation.pathname);
  useEffect(() => {
    if (!leaving) return;
    const warn = (e: BeforeUnloadEvent) => e.preventDefault();
    addEventListener("beforeunload", warn);
    return () => removeEventListener("beforeunload", warn);
  }, [leaving]);

  useSettingTarget(!!draft);
  if (slug === "admin-api" || slug === "authentication") return <Navigate to="/settings/access" replace />;
  if (slug === "support") return <Navigate to="/system" replace />;
  if (!category) return <Navigate to={`/settings/${categories[0].slug}`} replace />;
  // A failed re-read keeps the page: its form may hold unsaved edits.
  if (!settings.data) return settings.isError ? <Failure error={settings.error} /> : <Loading />;
  if (!draft) return <Loading />;

  const view = settings.data;
  const locked = (path: string) => view.locked.some((l) => l === path || path.startsWith(`${l}.`) || l.startsWith(`${path}.`));
  const patch = <K extends keyof Doc>(key: K, value: Partial<Doc[K]>) =>
    setDraft((d) => (d ? { ...d, [key]: { ...d[key], ...value } } : d));
  const reset = (doc: Doc) => {
    setDraft(doc);
    setDiscards((n) => n + 1);
    setUnfinished(false);
    cleared.clear();
    inFlight.current = [];
    setUnread(null);
    setRefused(null);
    save.reset();
  };
  /** Goes back to the settings the server holds. Edits stay while the page cannot read those. */
  const discard = async () => {
    if (unread === null) {
      reset(view.settings);
      focusSectionTitle();
      return;
    }
    const clicked = latest.current;
    setDiscarding(true);
    const read = await settings.refetch();
    setDiscarding(false);
    if (read.isSuccess) {
      reset(read.data.settings);
      focusSectionTitle();
      // What was typed while the read ran was not part of what the user discarded.
      setDraft((d) => (d ? (rebase(latest.current, [clicked], read.data.settings) as Doc) : d));
    }
    // The save bar stays, and the usual corner would cover its buttons.
    else if (read.error) toast.error(read.error.message, { position: "top-right" });
  };
  /** Drops the edits on the way to another category. */
  const leave = () => {
    if (unread === null) return reset(view.settings);
    // What the server holds stays unknown until a read succeeds, so the draft goes back to what it started from.
    setDraft(base.current);
    setUnfinished(false);
    cleared.clear();
    inFlight.current = [];
    setRefused(null);
    save.reset();
    void client.invalidateQueries({ queryKey: ["settings"] });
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
  const bucket = bucketGate(view.settings.par2_bucket, view.revision, draft.par2_bucket, tested(bucketCheck));
  const stale = (error: Error | null) => error instanceof HttpError && error.status === 409;
  const send = () => {
    submitted.current = draft;
    inFlight.current.push(draft);
    save.mutate({ settings: draft, revision: baseRevision.current }, {
      onSuccess: () => {
        // What was sent is saved, so the effect above replaces it with the server's version (secrets come back
        // masked) and keeps the edits made since.
        base.current = draft;
        inFlight.current = [];
        setUnread(null);
        setRefused(null);
        // The save moved the revision, so an earlier test no longer counts.
        bucketCheck.reset();
        void client.invalidateQueries({ queryKey: ["par2"] });
        void client.invalidateQueries({ queryKey: ["par2-jobs"] });
        // The save bar goes away unless edits followed; the page must not jump to its top on every save.
        if (document.activeElement === saveButton.current && same(latest.current, draft)) focusSectionTitle({ preventScroll: true });
        // The save bar stays for those edits, and the usual corner would cover its buttons.
        toast.success(t("settings.save.done"), same(latest.current, draft) ? undefined : { position: "top-right" });
      },
      onError: (error) => {
        void client.invalidateQueries({ queryKey: ["par2"] });
        // The save hook has read the settings again by now, unless that failed too.
        const read = client.getQueryState<SettingsView>(["settings"]);
        if (!read?.data || read.isInvalidated) {
          setUnread(read?.dataUpdatedAt ?? 0);
          return;
        }
        // Refused, but the server holds this draft: an earlier save whose answer got lost had stored it.
        if (stale(error) && same(latest.current, read.data.settings)) {
          save.reset();
          toast.success(t("settings.save.done"));
        }
      },
    });
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!dirty || save.isPending || discarding) return;
    if (passwordOffRefusal) {
      toast.error(passwordOffRefusal);
      return;
    }
    // The save bar says why; the test button is where the user fixes it.
    if (bucket.blocked) {
      bucketTest.current?.scrollIntoView({ block: "center" });
      bucketTest.current?.focus({ preventScroll: true });
      return;
    }
    // A shorter period forgets history at the next cleanup, so it is confirmed first.
    const days = draft.queue.history_retention_days;
    const before = view.settings.queue.history_retention_days;
    if (days != null && (before == null || days < before)) {
      setShortenHistory(true);
      return;
    }
    // Eviction can change this count while the page is open. Always confirm.
    if (bucket.turningOff) {
      void bucketEstimate.refetch();
      setBucketOff(true);
      return;
    }
    send();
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
  const addressHint = saved.network.public_url ? (
    <Trans i18nKey="settings.address.public_url_link" components={{ settings_link: <Link to="/settings/network" className={inlineLink} /> }} />
  ) : (
    t("settings.address.browser")
  );
  /** Changes that convert library files go through a preview of the saved settings. */
  const previewChange = (req: PreviewRequest) => {
    if (dirty) setRefused(req);
    else setPreview(req);
  };

  const form: SettingsForm = {
    category, draft, saved, view, locked, patch, label, rejected, invalid, fieldError, previewChange, address, addressHint,
    secrets: { revision: view.revision, cleared, saving }, discards, setUnfinished,
    status, auth, indexerHosts, ssoSaved, proven, ssoEdited, passwordOff, passwordOffRefusal, oidc, callback, save, reset, submit, setDraft,
    bucket, bucketCheck, bucketTest, dirty, unsettled,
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
      <NotRefreshed query={settings} className="mb-6" />
      {(slug === "mount" || slug === "access") && <ReadFailure query={statusRead} className="mb-6" />}
      <RestartBanner required={view.restart_required} />
      <div className="grid gap-6 md:grid-cols-[12rem_1fr] md:gap-10">
        <CategoryNav current={category} />
        <div className="min-w-0">
          {category.slug === "providers" && <Providers title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />}
          {category.slug === "arr" && <ArrInstances title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />}
          {category.slug === "database" && <DatabasePanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />}
          {category.slug === "indexers" && (
            <IndexersPanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          {category.slug === "profiles" && (
            <div className="flex flex-col gap-6">
              <ProfilesPanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
              <AddonAccess />
            </div>
          )}
          {category.slug === "notifications" && (
            <NotificationsPanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          <SettingsFormProvider value={form}>
          {category.slug === "warden" && (
            <WardenPanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
          )}
          <form id="settings" onSubmit={submit}>
            {category.slug === "play" && (
              <PlaySettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
            )}
            {category.slug === "preflight" && (
              <PreflightSettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
            )}
            {category.slug === "grab" && (
              <GrabSettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
            )}
            {category.slug === "repair" && (
              <RepairSettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
            )}
            {category.slug === "watchtower" && (
              <WatchtowerSettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
            )}
            {category.slug === "prowlarr" && (
              <ProwlarrPanel title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
            )}
            {category.slug === "search" && (
              <SearchSettings title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])} />
            )}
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
      <ConfirmDialog
        open={shortenHistory}
        onOpenChange={setShortenHistory}
        title={t("settings.imports.shorten_title")}
        message={t("settings.imports.shorten_message", { count: draft.queue.history_retention_days ?? 30 })}
        confirm={t("settings.imports.shorten_confirm")}
        onConfirm={send}
      />
      <ConfirmDialog
        open={bucketOff}
        onOpenChange={setBucketOff}
        variant="default"
        title={t("settings.par2_bucket.off.title")}
        message={
          bucketEstimate.isFetching || bucketEstimate.isError
            ? t("settings.par2_bucket.off.unknown")
            : (bucketOffMessage(t, bucketEstimate.data, false) ?? t("settings.par2_bucket.off.unknown"))
        }
        confirm={t("settings.par2_bucket.off.confirm")}
        onConfirm={send}
      />
      <DiscardDialog
        open={blocker.state === "blocked"}
        description={t(categoryDiscards[category.slug])}
        onKeep={() => blocker.reset?.()}
        onDiscard={() => {
          leave();
          blocker.proceed?.();
        }}
      />

      {(dirty || save.isError) && (
        <div ref={reserveSaveBar} className="bg-background/90 sticky bottom-0 -mx-4 mt-8 flex items-center justify-end gap-2 border-t px-4 py-3 backdrop-blur lg:-mx-8 lg:px-8">
          {save.isError || (refused && dirty) ? (
            <p role="alert" className="text-destructive mr-auto flex items-start gap-2">
              <CircleAlert className="mt-0.5 size-4 shrink-0" />
              {stale(save.error) ? (
                t("settings.save.stale")
              ) : save.isError ? (
                // The server writes this reason, so it stays English on a translated page.
                <span lang="en">{save.error.message}</span>
              ) : (
                t(refusedMessages[previewKind(refused!)])
              )}
            </p>
          ) : (
            <span className="text-muted-foreground mr-auto">
              {bucket.blocked ? t("settings.par2_bucket.test.needed") : t("settings.save.unsaved")}
            </span>
          )}
          <Button
            type="button"
            variant="outline"
            // With nothing left to discard it dismisses the error.
            disabled={save.isPending || discarding || !(dirty || save.isError)}
            onClick={() => void discard()}
          >
            {t("settings.save.discard")}
          </Button>
          <Button
            ref={saveButton}
            form="settings"
            // Not disabled: focus would leave the button during a save and after one that failed.
            aria-disabled={!dirty || save.isPending || discarding}
            className="aria-disabled:opacity-50"
          >
            {save.isPending && <Loader2 className="animate-spin" />}
            {save.isPending ? t("settings.save.saving") : t("settings.save.save")}
          </Button>
        </div>
      )}
    </>
  );
}