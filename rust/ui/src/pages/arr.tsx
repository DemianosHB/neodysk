import { useEffect, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Trans, useTranslation } from "react-i18next";
import { CircleAlert, Info, Loader2, Pencil, Plug, PlugZap, Plus, RefreshCw, Trash2, TriangleAlert } from "lucide-react";
import { api, body, type Schemas } from "../api/client";
import { useOutdated } from "../connection";
import { ago } from "../format";
import { MASK, notAPassword, type Opened, useOpenedEntry, useSaveSettings, useSettings, uuid } from "../settings";
import { AddDownloadClient } from "../components/arr-download-client";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import {
  ConfirmButton,
  EditorSheet,
  Empty,
  Failure,
  Field,
  FieldGroup,
  IconButton,
  InfoTip,
  Loading,
  ReadFailure,
  SettingsSection,
  Status,
  Toggle,
} from "../ui";

type Arr = Schemas["ArrInstance"];
type ArrStatus = Schemas["ArrInstanceStatus"];

const profiles: Schemas["ArrProfile"][] = ["sonarr", "radarr", "lidarr", "chaptarr", "whisparr", "sportarr", "holyarrs"];
const ports: Record<Schemas["ArrProfile"], number> = {
  sonarr: 8989,
  radarr: 7878,
  lidarr: 8686,
  chaptarr: 8789,
  whisparr: 6969,
  sportarr: 1867,
  holyarrs: 6262,
};
const typeName = (p: Schemas["ArrProfile"]) => (p === "holyarrs" ? "HolyArrs" : p[0]!.toUpperCase() + p.slice(1));

/** The Arr list; each change saves at once, like Providers. */
export function ArrInstances({ title, description }: { title: string; description: string }) {
  const { t } = useTranslation();
  const settings = useSettings();
  const save = useSaveSettings();
  const [editing, setEditing] = useState<Opened<Arr> | null>(null);
  const status = useQuery({
    queryKey: ["arr-status"],
    queryFn: () => body(api.GET("/api/v1/arr/status")),
    refetchInterval: 5000,
  });

  const outdated = useOutdated();

  if (!settings.data)
    return (
      <SettingsSection title={title} description={description}>
        {settings.isError ? <Failure error={settings.error} /> : <Loading />}
      </SettingsSection>
    );

  const view = settings.data;
  const locked = view.locked.some((l) => l === "arr_instances" || l.startsWith("arr_instances."));
  const arr = view.settings.arr_instances;
  const stored = arr.find((a) => a.id === editing?.entry.id);
  const store = (next: Arr[], after?: () => void) =>
    save.mutate({ settings: { ...view.settings, arr_instances: next }, revision: view.revision }, { onSuccess: after });
  const add = () => {
    save.reset();
    setEditing({ entry: { id: uuid(), name: "", profile: "sonarr", url: "", api_key: "", enabled: true }, isNew: true });
  };
  const addButton = (variant: "default" | "outline") => (
    <Button variant={variant} disabled={locked} onClick={add}>
      <Plus />
      {t("arr.add")}
    </Button>
  );

  return (
    <SettingsSection title={title} description={description} actions={addButton("default")}>
      {locked && (
        <Alert>
          <Info />
          <AlertDescription>{t("arr.locked")}</AlertDescription>
        </Alert>
      )}
      <ReadFailure query={status} />
      {save.isError && editing === null && <Failure error={save.error} />}
      {arr.length === 0 ? (
        <Empty title={t("arr.empty.title")} action={!locked && addButton("outline")}>
          {t("arr.empty.description")}
        </Empty>
      ) : (
        <ul className="bg-card divide-y rounded-lg border">
          {arr.map((a) => (
            <li key={a.id} className="flex items-start gap-3 px-3 py-2.5">
              <div className={a.enabled === false ? "min-w-0 flex-1 opacity-60" : "min-w-0 flex-1"}>
                <div className="flex items-center gap-2">
                  <span className="truncate font-medium">{a.name}</span>
                  {/* An instance named after its type says it once. */}
                  {a.name.toLowerCase() !== a.profile && <Badge variant="secondary">{typeName(a.profile)}</Badge>}
                  {a.enabled === false && <Badge variant="outline">{t("common.disabled")}</Badge>}
                </div>
                <div className="text-muted-foreground truncate font-mono text-xs">{a.url}</div>
                {a.enabled !== false && <Summary status={status.data?.instances.find((s) => s.id === a.id)} old={outdated || status.isError} />}
              </div>
              <div className="flex shrink-0 gap-2 max-sm:[&_button]:size-9">
                <IconButton
                  label={t(locked ? "arr.view" : "arr.edit", { name: a.name })}
                  onClick={() => {
                    save.reset();
                    setEditing({ entry: a, isNew: false });
                  }}
                >
                  <Pencil />
                </IconButton>
                {!locked && (
                  <ConfirmButton
                    icon={<Trash2 />}
                    label={t("arr.remove.label", { name: a.name })}
                    title={t("arr.remove.title", { name: a.name })}
                    message={t("arr.remove.message")}
                    confirm={t("common.remove")}
                    onConfirm={() => store(arr.filter((x) => x.id !== a.id))}
                  />
                )}
              </div>
            </li>
          ))}
        </ul>
      )}
      <ArrSheet
        opened={editing}
        stored={stored}
        revision={view.revision}
        locked={locked}
        status={status.data?.instances.find((s) => s.id === editing?.entry.id)}
        error={editing ? save.error : null}
        saving={save.isPending}
        onSave={(a) => store(stored ? arr.map((x) => (x.id === a.id ? a : x)) : [...arr, a], () => setEditing(null))}
        onClose={() => setEditing(null)}
      />
    </SettingsSection>
  );
}

/** One line on what discovery last found: connection, SABnzbd clients pointing here, webhook trouble. `old`: it could not be renewed. */
function Summary({ status, old }: { status?: ArrStatus; old: boolean }) {
  const { t } = useTranslation();
  if (!status) return null;
  if (status.checked_at_ms == null)
    return (
      <Status tone="muted" className="text-xs">
        {t("arr.checking")}
      </Status>
    );
  if (status.error)
    return (
      <div className="flex min-w-0 items-center gap-2 text-xs">
        <Status tone={old ? "muted" : "destructive"}>{t("arr.not_connected")}</Status>
        <span lang="en" className="text-muted-foreground truncate">
          {status.error}
        </span>
        <Retry size="xs" />
      </div>
    );
  const here = status.clients.filter((c) => c.binding === "verified").length;
  const webhook = status.webhook_error
    ? t("arr.issue.webhook_missing")
    : status.delivery_error
      ? t("arr.issue.delivery_failed")
      : null;
  const issue = webhook ?? (status.warnings.length > 0 ? t("arr.issue.setting") : null);
  return (
    <div className="flex min-w-0 items-start gap-2 text-xs">
      <Status tone={old ? "muted" : issue || here === 0 ? "warning" : "success"}>{t("arr.connected")}</Status>
      <span className="text-muted-foreground min-w-0 text-pretty">
        {here === 0 ? t("arr.clients.none_here") : t("arr.clients.here", { count: here })}
        {issue && ` · ${issue}`}
      </span>
    </div>
  );
}

/** Checks every Arr again now, instead of waiting for the next automatic retry. */
function Retry({ size }: { size: "xs" | "sm" }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const retry = useMutation({
    mutationFn: () => body(api.POST("/api/v1/arr/discover")),
    // Discovery runs in the background; give it a moment before reading the result.
    onSuccess: () => setTimeout(() => void client.invalidateQueries({ queryKey: ["arr-status"] }), 1500),
  });
  return (
    <>
      <Button type="button" variant="outline" size={size} className="shrink-0" disabled={retry.isPending} onClick={() => retry.mutate()}>
        {retry.isPending ? <Loader2 className="animate-spin" /> : <RefreshCw />}
        {t("arr.retry")}
      </Button>
      {retry.isError && (
        <span role="alert" lang="en" className="text-destructive text-xs">
          {retry.error.message}
        </span>
      )}
    </>
  );
}

type Side = "radarr" | "sonarr";

/** The HolyArrs library a URL names. */
function sideOf(url: string): Side | undefined {
  try {
    return /\/(sonarr|radarr)\/*$/.exec(new URL(url).pathname)?.[1] as Side | undefined;
  } catch {
    return undefined;
  }
}

function endpoint(url: string, side: Side) {
  const base = url.replace(/\/+$/, "");
  return base && !sideOf(base) ? `${base}/${side}` : url;
}

/** Add, edit or (when locked) view one Arr instance. */
function ArrSheet({
  opened,
  stored,
  revision,
  locked,
  status,
  error,
  saving,
  onSave,
  onClose,
}: {
  opened: Opened<Arr> | null;
  /** The entry as the server holds it now. */
  stored: Arr | undefined;
  revision: string;
  locked: boolean;
  status?: ArrStatus;
  error: Error | null;
  saving: boolean;
  onSave: (arr: Arr) => void;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const arr = opened?.entry ?? null;
  const entry = useOpenedEntry({ opened, stored, revision, saving });
  const [draft, setDraft] = useState<Arr | null>(arr);
  const [side, setSide] = useState<Side>("radarr");
  useEffect(() => {
    setDraft(opened?.entry ?? null);
    setSide(sideOf(opened?.entry?.url ?? "") ?? "radarr");
  }, [opened]);
  const set = (patch: Partial<Arr>) => setDraft((d) => (d ? { ...d, ...patch } : d));
  const isNew = !!opened?.isNew;
  const holy = draft?.profile === "holyarrs";
  const fixedHoly = !isNew && arr?.profile === "holyarrs";
  // What is saved and tested: a HolyArrs URL always ends in the chosen library.
  const candidate = draft && holy ? { ...draft, url: endpoint(draft.url, side) } : draft;

  return (
    <EditorSheet
      open={arr !== null}
      title={isNew ? t("arr.sheet.title_add") : locked ? (arr?.name ?? "") : t("arr.sheet.title_edit", { name: arr?.name })}
      description={t(locked ? "arr.sheet.description_locked" : holy ? "arr.sheet.holyarrs" : "arr.sheet.description")}
      dirty={JSON.stringify(candidate) !== JSON.stringify(arr)}
      saving={saving}
      busy={saving}
      locked={
        entry.stale === "changed" ? t("editor.changed") : entry.stale === "removed" ? t("editor.removed") : null
      }
      error={entry.refused ? new Error(t("editor.key_refused")) : error}
      submit={t(isNew ? "arr.sheet.submit_add" : "common.save_changes")}
      readOnly={locked}
      onSubmit={() => candidate && !locked && entry.send(candidate) && onSave(candidate)}
      onClose={onClose}
    >
      {draft && (
        <>
          <fieldset disabled={locked} className="space-y-4">
            <Field
              id="arr-type"
              label={t("arr.sheet.type")}
              hint={fixedHoly ? t("arr.sheet.fixed_hint") : undefined}
              layout="horizontal"
            >
              <Select
                disabled={fixedHoly || locked}
                value={draft.profile}
                onValueChange={(profile) => {
                  if (profile === "holyarrs") setSide(sideOf(draft.url) ?? "radarr");
                  set({ profile: profile as Arr["profile"] });
                }}
              >
                <SelectTrigger id="arr-type" className="w-full">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {profiles.map((p) => (
                    <SelectItem key={p} value={p} disabled={!isNew && arr?.profile !== "holyarrs" && p === "holyarrs"}>
                      {typeName(p)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
            {holy && (
              <Field id="arr-side" label={t("arr.sheet.library")} layout="horizontal">
                <Select
                  disabled={fixedHoly || locked}
                  value={side}
                  onValueChange={(value) => {
                    if (value !== "radarr" && value !== "sonarr") return;
                    setSide(value);
                    set({
                      url: sideOf(draft.url) ? draft.url.replace(/\/(sonarr|radarr)\/*$/, `/${value}`) : draft.url,
                      api_key: "",
                    });
                  }}
                >
                  <SelectTrigger id="arr-side" className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value="radarr">{t("arr.sheet.movies")}</SelectItem>
                    <SelectItem value="sonarr">{t("arr.sheet.shows")}</SelectItem>
                  </SelectContent>
                </Select>
              </Field>
            )}
            <Field id="arr-name" label={t("arr.sheet.name")} layout="horizontal">
              <Input id="arr-name" required value={draft.name} onChange={(e) => set({ name: e.target.value })} />
            </Field>
            <Field id="arr-url" label={t("arr.sheet.url")} layout="horizontal">
              <Input
                id="arr-url"
                type="url"
                className="font-mono"
                placeholder={holy ? `http://holyarrs:${ports.holyarrs}/${side}` : `http://${draft.profile}:${ports[draft.profile]}`}
                required
                value={draft.url}
                onChange={(e) => {
                  const url = e.target.value.trim();
                  const pasted = sideOf(url);
                  if (holy && pasted && !fixedHoly && pasted !== side) {
                    setSide(pasted);
                    set({ url, api_key: "" });
                  } else {
                    set({ url });
                  }
                }}
              />
            </Field>
            {holy && (
              <p className="text-muted-foreground break-words text-xs">
                {side === "radarr" ? t("arr.sheet.movies_key") : t("arr.sheet.shows_key")}
              </p>
            )}
            <Field id="arr-key" label={t("arr.sheet.api_key")} layout="horizontal">
              <Input
                id="arr-key"
                type="password"
                className="font-mono"
                {...notAPassword}
                placeholder={draft.api_key === MASK ? "••••••••" : undefined}
                required={draft.api_key !== MASK}
                value={draft.api_key === MASK ? "" : draft.api_key}
                onChange={(e) => set({ api_key: e.target.value || (!isNew && arr?.api_key === MASK ? MASK : "") })}
              />
            </Field>
            <Toggle
              id="arr-enabled"
              label={t("common.enabled")}
              disabled={locked}
              checked={draft.enabled ?? true}
              onChange={(enabled) => set({ enabled })}
            />
          </fieldset>
          {candidate && <ArrTest key={`${candidate.profile}|${candidate.url}|${candidate.api_key}`} arr={candidate} />}
          {!isNew && draft.enabled !== false && status && (
            <FieldGroup title={t("arr.sheet.discovered")}>
              <Discovered status={status} arr={draft} />
            </FieldGroup>
          )}
        </>
      )}
    </EditorSheet>
  );
}

// Remounted (keyed) when the type, URL or key changes, so a stale result never shows.
function ArrTest({ arr }: { arr: Arr }) {
  const { t } = useTranslation();
  const test = useMutation({ mutationFn: () => body(api.POST("/api/v1/arr/test", { body: arr })) });
  const result = test.data;
  const failed = test.error?.message ?? result?.error;
  return (
    <div className="flex flex-wrap items-center gap-3">
      <Button
        type="button"
        variant="outline"
        disabled={test.isPending || !arr.url || !arr.api_key}
        onClick={() => test.mutate()}
      >
        {test.isPending ? <Loader2 className="animate-spin" /> : <PlugZap />}
        {t("common.test_connection")}
      </Button>
      {failed ? (
        <p className="text-destructive flex items-start gap-2">
          <CircleAlert className="mt-0.5 size-4 shrink-0" />
          <span lang="en">{failed}</span>
        </p>
      ) : (
        result && (
          <Status tone="success">
            {t("arr.connected")}
            {result.version && <span className="text-muted-foreground font-mono">v{result.version}</span>}
          </Status>
        )
      )}
    </div>
  );
}

// What discovery last found for one saved Arr: its SABnzbd clients and which point here.
function Discovered({ status, arr }: { status: ArrStatus; arr: Arr }) {
  const { t } = useTranslation();
  const [adding, setAdding] = useState(false);
  // Spelled out, so the extractor sees every ID.
  const bindings: Record<Schemas["ArrBinding"], { label: string; about: string; variant: "secondary" | "outline"; hint: string }> = {
    verified: { label: t("arr.binding.verified"), about: t("arr.binding_about.verified"), variant: "secondary", hint: t("arr.binding_hint.verified") },
    unverified: { label: t("arr.binding.unverified"), about: t("arr.binding_about.unverified"), variant: "outline", hint: t("arr.binding_hint.unverified") },
    other: { label: t("arr.binding.other"), about: t("arr.binding_about.other"), variant: "outline", hint: t("arr.binding_hint.other") },
  };
  if (status.checked_at_ms == null) {
    return (
      <p className="text-muted-foreground flex items-center gap-2">
        <Loader2 className="size-4 animate-spin" />
        {t("arr.discovered.looking")}
      </p>
    );
  }
  return (
    <div className="space-y-2">
      <p className="flex flex-wrap items-center gap-x-2">
        <Status tone={status.error ? "destructive" : "success"}>
          {status.error ? t("arr.not_connected") : t("arr.connected")}
        </Status>
        {status.version && <span className="text-muted-foreground font-mono">v{status.version}</span>}
        <span className="text-muted-foreground">{t("arr.checked", { when: ago(status.checked_at_ms) })}</span>
      </p>
      {status.error && (
        <div className="flex flex-wrap items-start justify-between gap-2">
          <p className="text-destructive flex items-start gap-2">
            <CircleAlert className="mt-0.5 size-4 shrink-0" />
            <span lang="en">{status.error}</span>
          </p>
          <Retry size="sm" />
        </div>
      )}
      {(!status.error || status.clients.length > 0) && <p className="text-muted-foreground">{t("arr.discovered.clients")}</p>}
      {status.clients.length === 0 && !status.error && <p>{t("arr.discovered.none")}</p>}
      {status.clients.length > 0 && (
        <ul className="divide-y rounded-md border">
          {status.clients.map((c) => (
            <li key={c.name} className="flex items-center justify-between gap-2 px-3 py-2">
              <span className="min-w-0 break-words">
                {c.name}
                <span className="text-muted-foreground ml-2 font-mono break-all">{c.categories.join(", ") || t("arr.discovered.no_category")}</span>
              </span>
              <span className="flex shrink-0 items-center gap-1.5">
                <Badge variant={bindings[c.binding].variant}>{bindings[c.binding].label}</Badge>
                <InfoTip label={bindings[c.binding].about}>{bindings[c.binding].hint}</InfoTip>
              </span>
            </li>
          ))}
        </ul>
      )}
      {/* Sportarr offers no schema to build a client from, and HolyArrs sets up its own. */}
      {!status.error && arr.profile !== "sportarr" && arr.profile !== "holyarrs" && !status.clients.some((c) => c.binding === "verified") &&
        (adding ? (
          <AddDownloadClient id={status.id} profile={arr.profile} />
        ) : (
          <Button type="button" variant="outline" size="sm" className="h-auto min-h-7 whitespace-normal" onClick={() => setAdding(true)}>
            <Plug /> {t("arr.client.add")}
          </Button>
        ))}
      {status.warnings.map((w) => (
        <p key={w} className="flex items-start gap-2 text-warning-text">
          <TriangleAlert className="mt-0.5 size-4 shrink-0" />
          <span lang="en">{w}</span>
        </p>
      ))}
      <Webhook status={status} />
    </div>
  );
}

// Our webhook on the Arr; missed deliveries are only a warning since reconciliation covers them.
function Webhook({ status }: { status: ArrStatus }) {
  const { t } = useTranslation();
  if (status.webhook_error) {
    return (
      <p className="flex items-start gap-2 text-warning-text">
        <TriangleAlert className="mt-0.5 size-4 shrink-0" />
        <span>
          <Trans i18nKey="arr.webhook.missing" values={{ error: status.webhook_error }} components={{ server: <span lang="en" /> }} />
        </span>
      </p>
    );
  }
  if (!status.webhook_url) return null;
  return (
    <div className="text-muted-foreground space-y-1">
      <p className="truncate" title={status.webhook_url}>
        {t("arr.webhook.label")} <span className="font-mono">{status.webhook_url}</span>
      </p>
      {status.delivery_error ? (
        <p className="flex items-start gap-2 text-warning-text">
          <TriangleAlert className="mt-0.5 size-4 shrink-0" />
          <span>
            <Trans i18nKey="arr.webhook.delivery_failed" values={{ error: status.delivery_error }} components={{ server: <span lang="en" /> }} />
          </span>
        </p>
      ) : (
        <p>
          {status.delivery_at_ms != null
            ? t("arr.webhook.last_delivery", { when: ago(status.delivery_at_ms) })
            : t("arr.webhook.no_deliveries")}
        </p>
      )}
    </div>
  );
}
