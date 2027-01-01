// The indexer list (`indexers.*`) and its editor, saved through the settings document.

import { useMutation, useQuery } from "@tanstack/react-query";
import { CircleAlert, Eye, EyeOff, Info, Loader2, Pencil, Plug, Plus, Trash2, TriangleAlert } from "lucide-react";
import { useState } from "react";
import { Trans, useTranslation } from "react-i18next";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import type { ForkDoc } from "../api/fork";
import type { MessageKey } from "../i18n";
import { notAPassword, useSaveSettings, useSettings } from "../settings";
import { AdvancedSettings, ConfirmButton, EditorSheet, Failure, Field, IconButton, Loading, SettingsSection, Toggle } from "../ui";
import { fromUnit, toUnit } from "../units";
import { EndsIn } from "../expiry";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

type Indexer = Schemas["ConnectionDetails"];
type Outcome = Schemas["IndexerTest"]["outcome"];

const PROWLARR_BADGE = "Prowlarr";
const U32 = 4_294_967_295;

type NumberKey =
  | "maxRequestsPerMinute"
  | "timeoutSeconds"
  | "searchResultLimit"
  | "maxResponseBytes"
  | "hitLimit"
  | "downloadLimit"
  | "hitLimitResetTime";
type TextKey = "userAgent" | "searchUserAgent" | "retrieveUserAgent" | "proxyUrl" | "extraMovieCategories" | "extraTvCategories";

/** Per-indexer numbers: empty inherits the global or built-in value. Sizes are typed in MB. */
const NUMBERS: { key: NumberKey; label: MessageKey; min: number; max: number; unit: number }[] = [
  { key: "maxRequestsPerMinute", label: "settings.indexers.editor.max_requests", min: 0, max: U32, unit: 1 },
  { key: "timeoutSeconds", label: "settings.indexers.editor.timeout", min: 1, max: 3600, unit: 1 },
  { key: "searchResultLimit", label: "settings.indexers.editor.result_limit", min: 1, max: U32, unit: 1 },
  { key: "maxResponseBytes", label: "settings.indexers.editor.max_response", min: 0.1, max: 1000, unit: 1_000_000 },
  { key: "hitLimit", label: "settings.indexers.editor.hit_limit", min: 0, max: U32, unit: 1 },
  { key: "downloadLimit", label: "settings.indexers.editor.download_limit", min: 0, max: U32, unit: 1 },
  { key: "hitLimitResetTime", label: "settings.indexers.editor.reset_hour", min: 0, max: 23, unit: 1 },
];

const TEXTS: { key: TextKey; label: MessageKey }[] = [
  { key: "searchUserAgent", label: "settings.indexers.editor.search_agent" },
  { key: "retrieveUserAgent", label: "settings.indexers.editor.retrieve_agent" },
  { key: "userAgent", label: "settings.indexers.editor.user_agent" },
  { key: "proxyUrl", label: "settings.indexers.editor.proxy" },
  { key: "extraMovieCategories", label: "settings.indexers.editor.movie_categories" },
  { key: "extraTvCategories", label: "settings.indexers.editor.tv_categories" },
];

export const INDEXER_OUTCOMES: Record<Outcome, MessageKey> = {
  ok: "settings.indexers.test.ok",
  unreachable: "settings.indexers.test.unreachable",
  timed_out: "settings.indexers.test.timed_out",
  key_refused: "settings.indexers.test.key_refused",
  not_newznab: "settings.indexers.test.not_newznab",
  failed: "settings.indexers.test.failed",
};

const emptyIndexer = { name: "", url: "", apiKey: "", enabled: true } as Indexer;

const isHttpUrl = (value: string) => URL.canParse(value) && /^https?:$/.test(new URL(value).protocol);

/** What a test result stands for: another value here needs another test. */
const connectionOf = (ix: Indexer) =>
  JSON.stringify([ix.url, ix.username, ix.apiKey, ix.proxyUrl, ix.skipTlsVerification, ix.searchUserAgent, ix.userAgent, ix.timeoutSeconds]);

export function IndexersPanel({ title, description }: { title: string; description: string }) {
  const { t } = useTranslation();
  const settings = useSettings();
  const save = useSaveSettings();
  const failing = useQuery({
    queryKey: ["indexers", "health"],
    queryFn: () => body(api.GET("/api/v1/indexers/health")),
    refetchInterval: 15_000,
  });
  // The indexer being edited as it was opened; its row is found by name, because rows move when others change.
  // `"new"` for the add form, null when closed.
  const [editing, setEditing] = useState<Indexer | "new" | null>(null);

  if (settings.isPending) return <SettingsSection title={title} description={description}><Loading /></SettingsSection>;
  if (!settings.data) return <SettingsSection title={title} description={description}><Failure error={settings.error as Error} /></SettingsSection>;
  const view = settings.data;
  const doc = view.settings as unknown as ForkDoc;
  const cfg = doc.indexers;
  const indexers = cfg.indexers as unknown as Indexer[];
  // An indexer that skips TLS verification and has an API key sends that key over a
  // connection open to man-in-the-middle — a documented accepted risk (SECURITY.md).
  const insecureWithKey = indexers.filter((ix) => ix.skipTlsVerification === true && ix.apiKey.trim() !== "");

  const write = (next: Indexer[], profiles = doc.profiles, onSuccess?: () => void) =>
    save.mutate(
      {
        settings: { ...view.settings, indexers: { ...cfg, indexers: next }, profiles } as unknown as typeof view.settings,
        revision: view.revision,
      },
      { onSuccess, onError: onSuccess ? undefined : (e) => toast.error((e as Error).message) },
    );

  const row = editing === null || editing === "new" ? -1 : indexers.findIndex((x) => x.name === editing.name);

  const close = () => {
    setEditing(null);
    save.reset();
  };

  const store = (next: Indexer) => {
    if (editing !== "new" && row < 0) return void toast.error(t("settings.save.gone"));
    const previous = indexers[row];
    // Profiles refer to indexers by name, so a rename goes into them in the same save.
    const profiles =
      previous && previous.name !== next.name
        ? {
            profiles: doc.profiles.profiles.map((p) => ({
              ...p,
              indexerNames: p.indexerNames.map((n) => (n === previous.name ? next.name : n)),
            })),
          }
        : doc.profiles;
    const list = previous ? indexers.map((x, i) => (i === row ? next : x)) : [...indexers, next];
    write(list, profiles, close);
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
                    docs_link: (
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
                <TableHead className="hidden md:table-cell">{t("settings.indexers.column.api_key")}</TableHead>
                <TableHead className="w-20"></TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {indexers.map((ix, i) => {
                const managed = ix.prowlarrIndexerId != null;
                const key = ix.apiKey ? "••••" : "—";
                const fault = failing.data?.find((f) => f.name === ix.name);
                return (
                  <TableRow key={`${ix.name}-${i}`}>
                    <TableCell>
                      <Switch
                        checked={ix.enabled}
                        disabled={save.isPending}
                        aria-label={t("settings.indexers.enable", { name: ix.name })}
                        onCheckedChange={(on) => write(indexers.map((x, j) => (j === i ? { ...x, enabled: on } : x)))}
                      />
                    </TableCell>
                    <TableCell className="max-w-0 font-medium whitespace-normal md:max-w-40">
                      <span className="break-words">{ix.name}</span>
                      {managed && <Badge variant="outline" className="ml-1.5">{PROWLARR_BADGE}</Badge>}
                      {fault && <Badge variant="destructive" className="ml-1.5">{t("settings.indexers.failing.badge")}</Badge>}
                      {ix.skipTlsVerification === true && ix.apiKey.trim() !== "" && (
                        <span title={t("settings.indexers.tls.flag")}>
                          <TriangleAlert className="ml-1.5 inline size-4 text-warning-text" />
                        </span>
                      )}
                      <div className="text-muted-foreground text-xs font-normal break-all md:hidden">{ix.url}</div>
                      <div className="text-muted-foreground text-xs font-normal md:hidden">
                        {t("settings.indexers.key_state", { key })}
                      </div>
                      {managed && <div className="text-muted-foreground text-xs font-normal">{t("settings.indexers.managed")}</div>}
                      <EndsIn date={ix.expiresOn} />
                      {fault && (
                        <div className="text-destructive text-xs font-normal">
                          {t("settings.indexers.failing.since", { time: new Date(fault.since_ms).toLocaleString(), reason: fault.reason })}
                        </div>
                      )}
                    </TableCell>
                    <TableCell className="hidden max-w-64 truncate md:table-cell" title={ix.url}>{ix.url}</TableCell>
                    <TableCell className="hidden md:table-cell">{key}</TableCell>
                    <TableCell>
                      <div className="flex justify-end gap-2">
                        <IconButton
                          label={managed ? t("settings.indexers.view", { name: ix.name }) : t("settings.indexers.edit", { name: ix.name })}
                          onClick={() => setEditing(ix)}
                        >
                          {managed ? <Info /> : <Pencil />}
                        </IconButton>
                        {!managed && (
                          <ConfirmButton
                            size="icon-sm"
                            icon={<Trash2 />}
                            label={t("settings.indexers.remove", { name: ix.name })}
                            title={t("settings.indexers.delete.title", { name: ix.name })}
                            message={t("settings.indexers.delete.message")}
                            confirm={t("settings.indexers.delete.confirm")}
                            onConfirm={() => write(indexers.filter((_, j) => j !== i))}
                          />
                        )}
                      </div>
                    </TableCell>
                  </TableRow>
                );
              })}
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
        <Button size="sm" className="self-start" onClick={() => setEditing("new")}>
          <Plus /> {t("settings.indexers.add")}
        </Button>
      </div>
      {editing !== null && (
        <IndexerSheet
          indexer={editing === "new" ? null : (indexers[row] ?? editing)}
          taken={indexers.filter((_, i) => i !== row).map((x) => x.name.trim().toLowerCase())}
          saving={save.isPending}
          error={save.error}
          onSave={store}
          onClose={close}
        />
      )}
    </SettingsSection>
  );
}

/** Add, edit or (when Prowlarr manages it) read one indexer. Fields it does not show are kept. */
function IndexerSheet({
  indexer,
  taken,
  saving,
  error,
  onSave,
  onClose,
}: {
  indexer: Indexer | null;
  taken: string[];
  saving: boolean;
  error: Error | null;
  onSave: (indexer: Indexer) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const initial = indexer ?? emptyIndexer;
  const managed = initial.prowlarrIndexerId != null;
  const initialNumbers = () =>
    Object.fromEntries(NUMBERS.map((n) => [n.key, toUnit(initial[n.key], n.unit)])) as Record<NumberKey, string>;
  const [draft, setDraft] = useState<Indexer>(initial);
  const [numbers, setNumbers] = useState(initialNumbers);
  const [problems, setProblems] = useState<Partial<Record<NumberKey | "name" | "url", string>>>({});
  const [advanced, setAdvanced] = useState(false);
  const [shown, setShown] = useState(false);
  const [blocked, setBlocked] = useState<string | null>(null);
  const check = useMutation({ mutationFn: (ix: Indexer) => body(api.POST("/api/v1/indexers/test", { body: ix })) });
  const set = (patch: Partial<Indexer>) => setDraft((d) => ({ ...d, ...patch }));

  /** The entry as it would be saved; only meaningful once the numbers are valid. */
  const built = (): Indexer => ({
    ...draft,
    name: draft.name.trim(),
    url: draft.url.trim(),
    ...(Object.fromEntries(
      NUMBERS.map((n) => [n.key, fromUnit(numbers[n.key], n.unit) ?? (n.key === "maxRequestsPerMinute" ? 0 : null)]),
    ) as Partial<Indexer>),
    ...(Object.fromEntries(TEXTS.map((f) => [f.key, draft[f.key]?.trim() || null])) as Partial<Indexer>),
  });

  const validate = (connectionOnly: boolean): boolean => {
    const found: typeof problems = {};
    if (!connectionOnly) {
      const name = draft.name.trim();
      if (name === "") found.name = t("settings.indexers.editor.required");
      else if (taken.includes(name.toLowerCase())) found.name = t("settings.indexers.editor.duplicate");
    }
    if (!isHttpUrl(draft.url.trim())) found.url = t("settings.indexers.editor.bad_url");
    for (const n of NUMBERS) {
      const typed = numbers[n.key];
      if (typed.trim() === "") continue;
      const value = Number(typed);
      if (!Number.isFinite(value) || value < n.min || value > n.max || (n.unit === 1 && !Number.isInteger(value)))
        found[n.key] = t("settings.indexers.editor.out_of_range", { min: n.min, max: n.max });
    }
    setProblems(found);
    if (NUMBERS.some((n) => found[n.key])) setAdvanced(true);
    const first = Object.keys(found)[0];
    // After the render that shows it.
    if (first) setTimeout(() => document.getElementById(`ix-${first}`)?.focus());
    return !first;
  };

  const next = built();
  // A result for other connection fields is stale.
  const current = check.variables && connectionOf(check.variables) === connectionOf(next) ? check : null;
  const failed = current?.error || (current?.data && current.data.outcome !== "ok");
  const showBlocked = !!failed && blocked === connectionOf(next);
  const dirty =
    JSON.stringify(draft) !== JSON.stringify(initial) || JSON.stringify(numbers) !== JSON.stringify(initialNumbers());

  const endDate = (
    <Field id="ix-expires" label={t("subscription.field")}>
      <Input id="ix-expires" type="date" value={draft.expiresOn ?? ""} onChange={(e) => set({ expiresOn: e.target.value || null })} />
      <p className="text-muted-foreground text-xs">{t("subscription.hint")}</p>
    </Field>
  );

  const submit = () => {
    // The end date is the one thing Prowlarr does not manage.
    if (managed) return onSave({ ...initial, expiresOn: draft.expiresOn });
    if (!validate(false)) return;
    const changed = !indexer || connectionOf(next) !== connectionOf(indexer);
    const verified = current?.data?.outcome === "ok";
    if (!next.enabled || !changed || verified) return onSave(next);
    setBlocked(connectionOf(next));
    check.mutate(next, { onSuccess: (r) => r.outcome === "ok" && onSave(next) });
  };

  const result = current?.data && (
    <p role="status" className={current.data.outcome === "ok" ? "text-sm" : "text-destructive text-sm"}>
      {t(INDEXER_OUTCOMES[current.data.outcome])}
      {current.data.detail && <span lang="en" className="block break-words">{current.data.detail}</span>}
    </p>
  );

  return (
    <EditorSheet
      open
      title={
        !indexer
          ? t("settings.indexers.editor.title_add")
          : managed
            ? t("settings.indexers.editor.title_view", { name: indexer.name })
            : t("settings.indexers.editor.title_edit", { name: indexer.name })
      }
      dirty={dirty}
      saving={saving || check.isPending}
      error={error}
      notice={
        showBlocked && (
          <Alert variant="destructive">
            <CircleAlert />
            <AlertDescription>
              {current?.error ? <p lang="en">{current.error.message}</p> : result}
              <Button type="button" variant="outline" size="sm" className="mt-2" onClick={() => onSave(next)}>
                {t("settings.indexers.editor.save_anyway")}
              </Button>
            </AlertDescription>
          </Alert>
        )
      }
      submit={indexer ? t("common.save_changes") : t("settings.indexers.add")}
      onSubmit={submit}
      onClose={onClose}
    >
      {managed && (
        <Alert>
          <Info />
          <AlertDescription>{t("settings.indexers.editor.managed")}</AlertDescription>
        </Alert>
      )}
      <fieldset disabled={managed} className="space-y-4">
        <Field id="ix-name" label={t("settings.indexers.field.name")} error={problems.name}>
          <Input id="ix-name" value={draft.name} onChange={(e) => set({ name: e.target.value })} {...notAPassword} />
        </Field>
        <Field id="ix-url" label={t("settings.indexers.field.url")} error={problems.url}>
          <Input id="ix-url" inputMode="url" value={draft.url} onChange={(e) => set({ url: e.target.value })} {...notAPassword} />
        </Field>
        <Field id="ix-user" label={t("settings.indexers.field.username")}>
          <Input
            id="ix-user"
            value={draft.username ?? ""}
            onChange={(e) => set({ username: e.target.value || null })}
            aria-describedby="ix-user-hint"
            {...notAPassword}
          />
          <p id="ix-user-hint" className="text-muted-foreground text-xs">
            {t("settings.indexers.editor.username_hint")}
          </p>
        </Field>
        <Field id="ix-key" label={draft.username ? t("settings.indexers.field.password") : t("settings.indexers.field.api_key")}>
          <div className="flex gap-2">
            <Input
              id="ix-key"
              type={shown ? "text" : "password"}
              className="font-mono"
              value={draft.apiKey}
              onChange={(e) => set({ apiKey: e.target.value })}
              {...notAPassword}
              autoComplete="off"
            />
            <IconButton
              variant="outline"
              size="icon"
              label={shown ? t("settings.indexers.editor.hide_key") : t("settings.indexers.editor.show_key")}
              onClick={() => setShown(!shown)}
            >
              {shown ? <EyeOff /> : <Eye />}
            </IconButton>
          </div>
        </Field>
        <Toggle id="ix-enabled" label={t("settings.indexers.editor.enabled")} checked={draft.enabled} onChange={(enabled) => set({ enabled })} />
        <AdvancedSettings summary={t("settings.indexers.editor.advanced_summary")} open={advanced} onOpenChange={setAdvanced}>
          {NUMBERS.map((n) => (
            <Field key={n.key} id={`ix-${n.key}`} label={t(n.label)} error={problems[n.key]}>
              <Input
                id={`ix-${n.key}`}
                inputMode={n.unit === 1 ? "numeric" : "decimal"}
                value={numbers[n.key]}
                onChange={(e) => setNumbers({ ...numbers, [n.key]: e.target.value })}
                {...notAPassword}
              />
            </Field>
          ))}
          {TEXTS.map((f) => (
            <Field key={f.key} id={`ix-${f.key}`} label={t(f.label)}>
              <Input id={`ix-${f.key}`} value={draft[f.key] ?? ""} onChange={(e) => set({ [f.key]: e.target.value })} {...notAPassword} />
            </Field>
          ))}
          <Toggle id="ix-tls" label={t("settings.indexers.editor.skip_tls")} checked={draft.skipTlsVerification ?? false} onChange={(skipTlsVerification) => set({ skipTlsVerification })} />
          <Toggle id="ix-strict" label={t("settings.indexers.editor.strict")} checked={draft.enableStrictMatching ?? false} onChange={(enableStrictMatching) => set({ enableStrictMatching })} />
          <Toggle id="ix-ignore-categories" label={t("settings.indexers.editor.ignore_categories")} checked={draft.ignoreCategoryFilter ?? false} onChange={(ignoreCategoryFilter) => set({ ignoreCategoryFilter })} />
        </AdvancedSettings>
      </fieldset>
      {endDate}
      {!managed && (
        <div className="space-y-2">
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={check.isPending}
            onClick={() => {
              setBlocked(null);
              if (validate(true)) check.mutate(next);
            }}
          >
            {check.isPending ? <Loader2 className="animate-spin" /> : <Plug />} {t("settings.indexers.test.action")}
          </Button>
          {!showBlocked && result}
          {!showBlocked && current?.error && <p role="alert" lang="en" className="text-destructive text-sm">{current.error.message}</p>}
        </div>
      )}
    </EditorSheet>
  );
}
