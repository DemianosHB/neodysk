import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { appOrigin } from "../base";
import { Copy, Pencil, Plus, RefreshCw, Trash2, TriangleAlert } from "lucide-react";
import { useEffect, useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { toast } from "sonner";
import type { MessageKey } from "../i18n";
import { getProwlarrSync, syncProwlarrNow, type ForkDoc, type ForkIndexer, type ForkSettings } from "../api/fork";
import { ago } from "../format";
import { copyWithToast } from "../copy";
import { useSaveSettings, useSettings } from "../settings";
import { ConfirmButton, EditorSheet, Failure, Field, FieldGroup, Loading, SettingsSection } from "../ui";
import { useSettingsForm } from "./settings/form";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { NumberInput } from "@/components/number-input";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Checkbox } from "@/components/ui/checkbox";
import { TagInput } from "@/components/ui/tag-input";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

type Wt = ForkSettings["watchtower"];

/** A product name, the same in every language. */
const PROWLARR_BADGE = "prowlarr";

/** Watchtower behaviour settings (`watchtower.*`), part of the settings form. */
export function WatchtowerSettings({ title, description }: { title: string; description: string }) {
  const { t } = useTranslation();
  const { draft, patch: patchDraft } = useSettingsForm();
  const w = draft.watchtower;
  const patch = (next: Partial<Wt>) => patchDraft("watchtower", next);

  const num = (key: keyof Wt) => (value: number) =>
    patch({ [key]: value } as Partial<Wt>);

  return (
    <SettingsSection title={title} description={description}>
      <div className="flex flex-col gap-4">
        <label className="flex items-center gap-2 text-sm font-medium">
          <Switch checked={w.enabled} onCheckedChange={(on) => patch({ enabled: on })} />
          {t("settings.watchtower.enabled")}
        </label>
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
          <div className="flex flex-col gap-1">
            <Label htmlFor="wt-profile">{t("settings.watchtower.profile.label")}</Label>
            <Input id="wt-profile" value={w.profileToken} onChange={(e) => patch({ profileToken: e.target.value })} placeholder={t("settings.watchtower.profile.placeholder")} />
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="wt-ranking">{t("settings.watchtower.ranking.label")}</Label>
            <Select value={w.ranking} onValueChange={(v) => patch({ ranking: v })}>
              <SelectTrigger id="wt-ranking"><SelectValue /></SelectTrigger>
              <SelectContent>
                <SelectItem value="watchdog">{t("settings.watchtower.ranking.watchdog")}</SelectItem>
                <SelectItem value="largest">{t("settings.watchtower.ranking.largest")}</SelectItem>
              </SelectContent>
            </Select>
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="wt-scope">{t("settings.watchtower.scope.label")}</Label>
            <Select value={w.seriesScope} onValueChange={(v) => patch({ seriesScope: v })}>
              <SelectTrigger id="wt-scope"><SelectValue /></SelectTrigger>
              <SelectContent>
                <SelectItem value="latest-season">{t("watchtower.scope.latest_season")}</SelectItem>
                <SelectItem value="first-season">{t("watchtower.scope.first_season")}</SelectItem>
                <SelectItem value="all-aired">{t("settings.watchtower.scope.all_aired")}</SelectItem>
                <SelectItem value="recent">{t("watchtower.scope.recent")}</SelectItem>
                <SelectItem value="off">{t("watchtower.scope.off")}</SelectItem>
              </SelectContent>
            </Select>
          </div>
          <Num id="wt-floor" label={t("settings.watchtower.size_floor")} value={w.sizeFloorBytes} onChange={num("sizeFloorBytes")} />
          <Num id="wt-ceiling" label={t("settings.watchtower.size_ceiling")} value={w.sizeCeilingBytes} onChange={num("sizeCeilingBytes")} />
          <Num id="wt-grabs" label={t("settings.watchtower.min_grabs")} value={w.minGrabs} onChange={num("minGrabs")} />
          <Num id="wt-depth" label={t("settings.watchtower.shortlist_depth")} value={w.shortlistDepth} onChange={num("shortlistDepth")} />
          <Num id="wt-grabcap" label={t("settings.watchtower.grabs_per_resolve")} value={w.grabCapPerResolve} onChange={num("grabCapPerResolve")} />
          <Num id="wt-sample" label={t("settings.watchtower.verify_samples")} value={w.verifySampleCount} onChange={num("verifySampleCount")} />
          <Num id="wt-vtimeout" label={t("settings.watchtower.verify_timeout")} value={w.verifyTimeoutSeconds} onChange={num("verifyTimeoutSeconds")} />
          <Num id="wt-budget" label={t("settings.watchtower.daily_budget")} value={w.dailyResolveBudget} onChange={num("dailyResolveBudget")} />
          <Num id="wt-sync" label={t("settings.watchtower.sync_interval")} value={w.syncIntervalSeconds} onChange={num("syncIntervalSeconds")} />
          <Num id="wt-keep-base" label={t("settings.watchtower.keepfresh_base")} value={w.keepfreshBaseSeconds} onChange={num("keepfreshBaseSeconds")} />
          <Num id="wt-keep-max" label={t("settings.watchtower.keepfresh_max")} value={w.keepfreshMaxSeconds} onChange={num("keepfreshMaxSeconds")} />
          <Num id="wt-recent" label={t("settings.watchtower.recent_per_series")} value={w.seriesRecentCount} onChange={num("seriesRecentCount")} />
          <Num id="wt-maxep" label={t("settings.watchtower.max_per_series")} value={w.seriesMaxEpisodes} onChange={num("seriesMaxEpisodes")} />
          <Num id="wt-retry" label={t("settings.watchtower.unavailable_retry")} value={w.unavailableRetrySeconds} onChange={num("unavailableRetrySeconds")} />
          <div className="flex flex-col gap-1">
            <Label htmlFor="wt-capkeep">{t("settings.watchtower.cap_keep.label")}</Label>
            <Select value={w.seriesCapKeep} onValueChange={(v) => patch({ seriesCapKeep: v })}>
              <SelectTrigger id="wt-capkeep"><SelectValue /></SelectTrigger>
              <SelectContent>
                <SelectItem value="newest">{t("settings.watchtower.cap_keep.newest")}</SelectItem>
                <SelectItem value="oldest">{t("settings.watchtower.cap_keep.oldest")}</SelectItem>
              </SelectContent>
            </Select>
          </div>
        </div>
        <div className="flex flex-wrap gap-4">
          <label className="flex items-center gap-2 text-sm">
            <Switch checked={w.seasonBundles} onCheckedChange={(on) => patch({ seasonBundles: on })} />
            {t("settings.watchtower.season_bundles")}
          </label>
          <label className="flex items-center gap-2 text-sm">
            <Switch checked={w.seasonBundleFallback} onCheckedChange={(on) => patch({ seasonBundleFallback: on })} />
            {t("settings.watchtower.season_bundle_fallback")}
          </label>
          <label className="flex items-center gap-2 text-sm">
            <Switch checked={w.autoThroughput} onCheckedChange={(on) => patch({ autoThroughput: on })} />
            {t("settings.watchtower.auto_throughput")}
          </label>
          <label className="flex items-center gap-2 text-sm">
            <Switch checked={w.verboseLogging} onCheckedChange={(on) => patch({ verboseLogging: on })} />
            {t("settings.watchtower.verbose_logging")}
          </label>
        </div>
      </div>
    </SettingsSection>
  );
}

function Num({ id, label, value, onChange }: { id: string; label: string; value: number; onChange: (value: number) => void }) {
  return (
    <div className="flex flex-col gap-1">
      <Label htmlFor={id}>{label}</Label>
      <NumberInput id={id} min={0} className="w-full" value={value} onChange={onChange} />
    </div>
  );
}

/** Indexer list (`indexers.*`), edited through the settings document. */
export function IndexersPanel({ title, description }: { title: string; description: string }) {
  const { t } = useTranslation();
  const settings = useSettings();
  const save = useSaveSettings();
  const [name, setName] = useState("");
  const [url, setUrl] = useState("");
  const [apiKey, setApiKey] = useState("");

  if (settings.isPending) return <SettingsSection title={title} description={description}><Loading /></SettingsSection>;
  if (settings.isError) return <SettingsSection title={title} description={description}><Failure error={settings.error as Error} /></SettingsSection>;
  const view = settings.data;
  const cfg = view.settings.indexers;
  const indexers = cfg.indexers;
  // An indexer that skips TLS verification and has an API key sends that key over a
  // connection open to man-in-the-middle — a documented accepted risk (SECURITY.md).
  const insecureWithKey = indexers.filter((ix) => ix.skipTlsVerification === true && ix.apiKey.trim() !== "");

  const patchList = (next: ForkIndexer[]) =>
    save.mutate({ ...view.settings, indexers: { ...cfg, indexers: next as typeof cfg.indexers } }, { onError: (e) => toast.error((e as Error).message) });

  const add = () => {
    if (!name.trim() || !url.trim()) return;
    patchList([...indexers, { name: name.trim(), url: url.trim(), apiKey, enabled: true } as ForkIndexer]);
    setName("");
    setUrl("");
    setApiKey("");
  };

  return (
    <SettingsSection title={title} description={description}>
      <div className="flex flex-col gap-3">
        {insecureWithKey.length > 0 && (
          <Alert>
            <TriangleAlert className="text-warning-text" />
            <AlertTitle>{t("settings.indexers.tls.title", { count: insecureWithKey.length })}</AlertTitle>
            <AlertDescription>
              <p>
                <Trans
                  i18nKey="settings.indexers.tls.body"
                  count={insecureWithKey.length}
                  values={{ names: insecureWithKey.map((ix) => ix.name).join(", ") }}
                  components={{
                    code: <code />,
                    link: (
                      <a
                        href="https://github.com/DemianosHB/neodysk/blob/rust/SECURITY.md#accepted-risks"
                        target="_blank"
                        rel="noreferrer"
                      />
                    ),
                  }}
                />
              </p>
            </AlertDescription>
          </Alert>
        )}
        <div className="rounded-lg border">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead className="w-10">{t("settings.indexers.column.on")}</TableHead>
                <TableHead>{t("settings.indexers.column.name")}</TableHead>
                <TableHead className="hidden md:table-cell">{t("settings.indexers.column.url")}</TableHead>
                <TableHead className="hidden sm:table-cell">{t("settings.indexers.column.api_key")}</TableHead>
                <TableHead className="w-12"></TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {indexers.map((ix, i) => (
                <TableRow key={`${ix.name}-${i}`}>
                  <TableCell>
                    <Switch
                      checked={ix.enabled}
                      aria-label={t("settings.indexers.enable", { name: ix.name })}
                      onCheckedChange={(on) => patchList(indexers.map((x, j) => (j === i ? { ...x, enabled: on } : x)))}
                    />
                  </TableCell>
                  <TableCell className="max-w-40 truncate font-medium" title={ix.name}>
                    {ix.name}
                    {ix.prowlarrIndexerId != null && <Badge variant="outline" className="ml-1.5">
                        {PROWLARR_BADGE}
                      </Badge>}
                    {ix.skipTlsVerification === true && ix.apiKey.trim() !== "" && (
                      <span title={t("settings.indexers.tls.flag")}>
                        <TriangleAlert className="ml-1.5 inline size-4 text-warning-text" />
                      </span>
                    )}
                  </TableCell>
                  <TableCell className="hidden max-w-64 truncate md:table-cell" title={ix.url}>{ix.url}</TableCell>
                  <TableCell className="hidden max-w-32 truncate sm:table-cell">{ix.apiKey ? "••••" : "—"}</TableCell>
                  <TableCell>
                    <ConfirmButton
                      size="icon-sm"
                      icon={<Trash2 />}
                      label={
                        ix.prowlarrIndexerId != null
                          ? t("settings.indexers.managed")
                          : t("settings.indexers.remove", { name: ix.name })
                      }
                      disabled={ix.prowlarrIndexerId != null}
                      title={t("settings.indexers.delete.title", { name: ix.name })}
                      message={t("settings.indexers.delete.message")}
                      confirm={t("settings.indexers.delete.confirm")}
                      onConfirm={() => patchList(indexers.filter((_, j) => j !== i))}
                    />
                  </TableCell>
                </TableRow>
              ))}
              {indexers.length === 0 && (
                <TableRow>
                  <TableCell colSpan={5} className="text-muted-foreground py-6 text-center">
                    {t("settings.indexers.empty")}
                  </TableCell>
                </TableRow>
              )}
            </TableBody>
          </Table>
        </div>
        <form
          className="flex flex-wrap items-end gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            add();
          }}
        >
          <div className="flex min-w-28 flex-col gap-1">
            <Label htmlFor="ix-name">{t("settings.indexers.field.name")}</Label>
            <Input
              id="ix-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t("settings.indexers.placeholder.name")}
            />
          </div>
          <div className="flex min-w-40 flex-1 flex-col gap-1">
            <Label htmlFor="ix-url">{t("settings.indexers.field.url")}</Label>
            <Input id="ix-url" value={url} onChange={(e) => setUrl(e.target.value)} placeholder="https://indexer/api" className="min-w-0" />
          </div>
          <div className="flex min-w-32 flex-1 flex-col gap-1">
            <Label htmlFor="ix-key">{t("settings.indexers.field.api_key")}</Label>
            <Input id="ix-key" value={apiKey} onChange={(e) => setApiKey(e.target.value)} placeholder={t("settings.indexers.placeholder.key")}
              className="min-w-0"
            />
          </div>
          <Button type="submit" disabled={!name.trim() || !url.trim()}>
            <Plus /> {t("settings.indexers.add")}
          </Button>
        </form>
      </div>
    </SettingsSection>
  );
}

type Profile = ForkDoc["profiles"]["profiles"][number];

/** Ported serde enum values from crates/search/src/sorter.rs and crates/search/src/profile.rs. */
type QualitySortMode = "Off" | "Resolution" | "ResolutionAndSource";
type FallbackMode = "Off" | "Title" | "Broad";

const QUALITY_SORT_MODES: { value: QualitySortMode; label: MessageKey }[] = [
  { value: "Off", label: "settings.profiles.quality_sort.off" },
  { value: "Resolution", label: "settings.profiles.quality_sort.resolution" },
  { value: "ResolutionAndSource", label: "settings.profiles.quality_sort.resolution_source" },
];

const FALLBACK_MODES: { value: FallbackMode; label: MessageKey }[] = [
  { value: "Off", label: "settings.profiles.fallback.off" },
  { value: "Title", label: "settings.profiles.fallback.title" },
  { value: "Broad", label: "settings.profiles.fallback.broad" },
];

const fallbackField: Record<"movie" | "tv", MessageKey> = {
  movie: "settings.profiles.field.fallback_movie",
  tv: "settings.profiles.field.fallback_tv",
};

const fallbackThreshold: Record<"movie" | "tv", MessageKey> = {
  movie: "settings.profiles.threshold_movie",
  tv: "settings.profiles.threshold_tv",
};

/** Edits one search profile (profiles.*), saved with the whole settings document. */
function ProfileSheet({
  profile,
  indexers,
  saving,
  onSave,
  onClose,
}: {
  profile: Profile;
  indexers: { name: string; enabled: boolean }[];
  saving: boolean;
  onSave: (next: Profile) => void;
  onClose: () => void;
}) {
  const [draft, setDraft] = useState<Profile>(profile);
  useEffect(() => {
    setDraft(profile);
  }, [profile]);
  const { t } = useTranslation();
  const dirty = JSON.stringify(draft) !== JSON.stringify(profile);
  const set = (patch: Partial<Profile>) => setDraft((d) => ({ ...d, ...patch }));

  const toggleIndexer = (name: string, on: boolean) => {
    const rest = draft.indexerNames.filter((n) => n !== name);
    set({ indexerNames: on ? [...rest, name] : rest });
  };

  const fallback = (kind: "movie" | "tv") => {
    const mode = (kind === "movie" ? draft.movieFallback : draft.tvFallback) as FallbackMode;
    const threshold = kind === "movie" ? draft.movieFallbackMinResults : draft.tvFallbackMinResults;
    return (
      <Field
        id={"prof-" + kind + "-fallback"}
        label={t(fallbackField[kind])}
        hint={
          mode === "Off"
            ? t("settings.profiles.fallback.hint_off")
            : t("settings.profiles.fallback.hint_on")
        }
      >
        <div className="flex flex-wrap items-center gap-2">
          <Select value={mode} onValueChange={(v) => set(kind === "movie" ? { movieFallback: v } : { tvFallback: v })}>
            <SelectTrigger id={"prof-" + kind + "-fallback"} className="w-full sm:w-72">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {FALLBACK_MODES.map((m) => (
                <SelectItem key={m.value} value={m.value}>
                  {t(m.label)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
          {mode !== "Off" && (
            <Input
              inputMode="numeric"
              className="w-20"
              value={String(threshold)}
              aria-label={t(fallbackThreshold[kind])}
              onChange={(e) =>
                set(
                  kind === "movie"
                    ? { movieFallbackMinResults: Math.max(1, Number(e.target.value) || 1) }
                    : { tvFallbackMinResults: Math.max(1, Number(e.target.value) || 1) },
                )
              }
            />
          )}
        </div>
      </Field>
    );
  };

  return (
    <EditorSheet
      open
      title={
        profile.name === "" ? t("settings.profiles.edit_unnamed") : t("settings.profiles.edit", { name: profile.name })
      }
      description={t("settings.profiles.sheet.description")}
      dirty={dirty}
      saving={saving}
      submit={t("common.save_changes")}
      onSubmit={() => onSave({ ...draft, preferredAudioLanguages: draft.preferredAudioLanguages?.length ? draft.preferredAudioLanguages : null })}
      onClose={onClose}
    >
      <FieldGroup title={t("settings.profiles.group.basics")}>
        <Field id="prof-edit-name" label={t("settings.profiles.field.name")}>
          <Input id="prof-edit-name" value={draft.name} onChange={(e) => set({ name: e.target.value })} />
        </Field>
        <Field
          id="prof-edit-indexers"
          label={t("settings.profiles.field.indexers")}
          hint={t("settings.profiles.field.indexers_hint")}
        >
          {indexers.length === 0 ? (
            <p className="text-muted-foreground text-sm">{t("settings.profiles.no_indexers")}</p>
          ) : (
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              {indexers.map((ix) => (
                <label key={ix.name} className="flex items-center gap-2 text-sm">
                  <Checkbox checked={draft.indexerNames.includes(ix.name)} onCheckedChange={(on) => toggleIndexer(ix.name, on === true)} aria-label={t("settings.profiles.indexer", { name: ix.name })} />
                  {ix.name}
                  {!ix.enabled && (
                    <span className="text-muted-foreground text-xs">{t("settings.profiles.indexer_disabled")}</span>
                  )}
                </label>
              ))}
            </div>
          )}
        </Field>
      </FieldGroup>
      <FieldGroup title={t("settings.profiles.group.ordering")}>
        <Field
          id="prof-edit-sort"
          label={t("settings.profiles.field.quality_sort")}
          hint={t("settings.profiles.field.quality_sort_hint")}
        >
          <Select value={draft.qualitySort} onValueChange={(v) => set({ qualitySort: v })}>
            <SelectTrigger id="prof-edit-sort">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {QUALITY_SORT_MODES.map((m) => (
                <SelectItem key={m.value} value={m.value}>
                  {t(m.label)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </Field>
        <Field
          id="prof-edit-audio"
          label={t("settings.profiles.field.audio")}
          hint={t("settings.profiles.field.audio_hint")}
        >
          <TagInput id="prof-edit-audio" value={draft.preferredAudioLanguages ?? []} disabled={false} onChange={(v) => set({ preferredAudioLanguages: v.length ? v : null })} />
        </Field>
      </FieldGroup>
      <FieldGroup title={t("settings.profiles.group.fallback")}>
        {fallback("movie")}
        {fallback("tv")}
      </FieldGroup>
      <FieldGroup title={t("settings.profiles.group.addon")}>
        <Field
          id="prof-edit-addon-configure"
          label={t("settings.profiles.field.require_addon_configuration")}
          hint={t("settings.profiles.field.require_addon_configuration_hint")}
        >
          <Switch
            id="prof-edit-addon-configure"
            checked={draft.requireAddonConfiguration}
            onCheckedChange={(on) => set({ requireAddonConfiguration: on })}
          />
        </Field>
      </FieldGroup>
    </EditorSheet>
  );
}

/** Search profiles (profiles.*) with their addon URLs. */
export function ProfilesPanel({ title, description }: { title: string; description: string }) {
  const { t } = useTranslation();
  const settings = useSettings();
  const save = useSaveSettings();
  const [name, setName] = useState("");
  const [editing, setEditing] = useState<Profile | null>(null);

  if (settings.isPending) return <SettingsSection title={title} description={description}><Loading /></SettingsSection>;
  if (settings.isError) return <SettingsSection title={title} description={description}><Failure error={settings.error as Error} /></SettingsSection>;
  const view = settings.data;
  const cfg = view.settings.profiles;
  const profiles = cfg.profiles;

  const patchList = (next: Profile[]) =>
    save.mutate({ ...view.settings, profiles: { profiles: next as typeof cfg.profiles } }, { onError: (e) => toast.error((e as Error).message) });

  /** What stops working with profile `p`, the `i`th in the list. */
  const removalEffects = (p: Profile, i: number) => {
    const { watchtower, watchlists } = view.settings;
    const chosen = watchtower.profileToken.trim();
    // An empty choice means the first profile (`resolve_profile_token`).
    const watched = chosen === p.token || (watchtower.enabled && chosen === "" && i === 0);
    const lists = watchlists
      .filter((w) => [w.profile_token, w.profile_token_4k, ...w.seerr_user_profiles.map((u) => u.profile_token)].includes(p.token))
      .map((w) => w.name);
    return (
      <>
        <span className="block">{t("settings.profiles.delete.addons")}</span>
        {watched && <span className="mt-2 block">{t("settings.profiles.delete.watchtower")}</span>}
        {lists.length > 0 && <span className="mt-2 block">{t("settings.profiles.delete.watchlists", { names: lists.join(", ") })}</span>}
      </>
    );
  };

  const add = () => {
    if (!name.trim()) return;
    // randomUUID needs a secure context; LAN IPs are not one, so build the token by hand.
    const token = Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => b.toString(16).padStart(2, "0")).join("");
    patchList([
      ...profiles,
      {
        token,
        name: name.trim(),
        indexerNames: [],
        enabledAdapters: null,
        qualitySort: "Off",
        preferredAudioLanguages: null,
        movieFallback: "Off",
        tvFallback: "Off",
        movieFallbackMinResults: 3,
        tvFallbackMinResults: 3,
        requireAddonConfiguration: false,
      },
    ]);
    setName("");
  };

  return (
    <SettingsSection title={title} description={description}>
      <div className="flex flex-col gap-3">
        <div className="rounded-lg border">
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{t("settings.profiles.column.name")}</TableHead>
                <TableHead className="hidden sm:table-cell">{t("settings.profiles.column.token")}</TableHead>
                <TableHead className="hidden lg:table-cell">{t("settings.profiles.column.indexers")}</TableHead>
                <TableHead className="hidden md:table-cell">{t("settings.profiles.column.addon_url")}</TableHead>
                <TableHead className="w-24"></TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {profiles.map((p, i) => (
                <TableRow key={p.token || i}>
                  <TableCell className="max-w-40 truncate font-medium" title={p.name}>{p.name}</TableCell>
                  <TableCell className="hidden sm:table-cell">
                    <code className="text-xs">{p.token}</code>
                  </TableCell>
                  <TableCell className="hidden max-w-40 truncate lg:table-cell" title={p.indexerNames.join(", ")}>
                    {p.indexerNames.length ? p.indexerNames.join(", ") : t("settings.profiles.all_indexers")}
                  </TableCell>
                  <TableCell className="hidden md:table-cell">
                    <Button
                      variant="ghost"
                      size="sm"
                      aria-label={t("settings.profiles.copy_manifest", { name: p.name })}
                      onClick={() => void copyWithToast(appOrigin() + "/adapters/addon/" + p.token + "/manifest.json")}
                    >
                      <Copy /> {t("settings.profiles.manifest")}
                    </Button>
                  </TableCell>
                  <TableCell>
                    <div className="flex items-center gap-1">
                      <Button
                        variant="ghost"
                        size="icon-sm"
                        aria-label={t("settings.profiles.edit", { name: p.name })}
                        onClick={() => setEditing(p)}
                      >
                        <Pencil />
                      </Button>
                      <ConfirmButton
                        size="icon-sm"
                        icon={<Trash2 />}
                        label={t("settings.profiles.remove", { name: p.name })}
                        title={t("settings.profiles.delete.title", { name: p.name })}
                        message={removalEffects(p, i)}
                        confirm={t("settings.profiles.delete.confirm")}
                        onConfirm={() => patchList(profiles.filter((_, j) => j !== i))}
                      />
                    </div>
                  </TableCell>
                </TableRow>
              ))}
              {profiles.length === 0 && (
                <TableRow>
                  <TableCell colSpan={5} className="text-muted-foreground py-6 text-center">
                    {t("settings.profiles.empty")}
                  </TableCell>
                </TableRow>
              )}
            </TableBody>
          </Table>
        </div>
        <form
          className="flex flex-wrap items-end gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            add();
          }}
        >
          <div className="flex min-w-40 flex-1 flex-col gap-1">
            <Label htmlFor="prof-name">{t("settings.profiles.field.profile_name")}</Label>
            <Input
              id="prof-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t("settings.profiles.placeholder.profile_name")}
              className="min-w-0"
            />
          </div>
          <Button type="submit" disabled={!name.trim()}>
            <Plus /> {t("settings.profiles.add")}
          </Button>
        </form>
      </div>
      {editing && (
        <ProfileSheet
          profile={editing}
          indexers={view.settings.indexers.indexers.map((ix) => ({ name: ix.name, enabled: ix.enabled }))}
          saving={save.isPending}
          onSave={(next) => {
            patchList(profiles.map((x) => (x.token === editing.token ? next : x)));
            setEditing(null);
          }}
          onClose={() => setEditing(null)}
        />
      )}
    </SettingsSection>
  );
}


/** Prowlarr pull-sync status + connection settings (`prowlarr.*`). */
export function ProwlarrPanel({ title, description }: { title: string; description: string }) {
  const { t } = useTranslation();
  const { draft, patch: patchDraft } = useSettingsForm();
  const client = useQueryClient();
  const status = useQuery({ queryKey: ["prowlarr-sync"], queryFn: () => getProwlarrSync(), refetchInterval: 30_000 });
  const sync = useMutation({
    mutationFn: () => syncProwlarrNow(),
    onSuccess: (r) => {
      toast.success(
        r.error
          ? t("settings.prowlarr.toast.failed", { error: r.error })
          : t("settings.prowlarr.toast.synced", { added: r.added, updated: r.updated, removed: r.removed }),
      );
      void client.invalidateQueries({ queryKey: ["prowlarr-sync"] });
      void client.invalidateQueries({ queryKey: ["settings"] });
    },
    onError: (e) => toast.error((e as Error).message),
  });

  const p = draft.prowlarr;
  const patch = (next: Partial<typeof p>) => patchDraft("prowlarr", next);
  const s = status.data;

  return (
    <SettingsSection title={title} description={description}>
      <div className="flex flex-col gap-4">
        {s && (
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <Badge variant={s.configured ? "default" : "secondary"}>
              {s.configured ? t("settings.prowlarr.state.configured") : t("settings.prowlarr.state.not_configured")}
            </Badge>
            <Badge variant={s.error ? "destructive" : "default"}>
              {s.error ? t("settings.prowlarr.state.error") : t("settings.prowlarr.state.ok")}
            </Badge>
            <span className="text-muted-foreground">
              {s.lastAttemptAt === null
                ? t("settings.prowlarr.status.never")
                : t("settings.prowlarr.status.last_attempt", { when: ago(s.lastAttemptAt * 1000) })}
              {s.lastSuccessAt !== null && (
                <>
                  <span> · </span>
                  <span>{t("settings.prowlarr.status.last_success", { when: ago(s.lastSuccessAt * 1000) })}</span>
                </>
              )}
              {s.remoteIndexerCount > 0 && (
                <>
                  <span> · </span>
                  <span>
                    {t("settings.prowlarr.status.remote", {
                      count: s.remoteIndexerCount,
                      added: s.added,
                      updated: s.updated,
                      removed: s.removed,
                    })}
                  </span>
                </>
              )}
            </span>
            <Button type="button" size="sm" variant="outline" className="ml-auto" disabled={sync.isPending || !s.configured} onClick={() => sync.mutate()}>
              <RefreshCw /> {t("settings.prowlarr.sync_now")}
            </Button>
          </div>
        )}
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <div className="flex flex-col gap-1">
            <Label htmlFor="prowlarr-url">{t("settings.prowlarr.field.url")}</Label>
            <Input id="prowlarr-url" value={p.url} onChange={(e) => patch({ url: e.target.value })} placeholder="http://prowlarr:9696" />
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="prowlarr-key">{t("settings.indexers.field.api_key")}</Label>
            <Input
              id="prowlarr-key"
              value={p.api_key}
              onChange={(e) => patch({ api_key: e.target.value })}
              placeholder={t("settings.prowlarr.placeholder.api_key")}
              autoComplete="off"
            />
          </div>
          <div className="flex flex-col gap-1">
            <Label htmlFor="prowlarr-interval">{t("settings.prowlarr.field.interval")}</Label>
            <NumberInput id="prowlarr-interval" min={1} value={p.sync_interval_minutes} onChange={(value) => patch({ sync_interval_minutes: value })} />
          </div>
          <label className="flex items-center gap-2 self-end pb-2 text-sm">
            <Switch checked={p.sync_enabled} onCheckedChange={(on) => patch({ sync_enabled: on })} />
            {t("settings.prowlarr.sync_enabled")}
          </label>
        </div>
      </div>
    </SettingsSection>
  );
}
