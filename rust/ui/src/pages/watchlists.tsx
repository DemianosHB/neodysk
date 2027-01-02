import { useEffect, useRef, useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Ban, KeyRound, Link2, Loader2, Pencil, Play, Plug, Plus, RotateCcw, Trash2, Unlink, Users } from "lucide-react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import { appOrigin } from "../base";
import { CopyField, SecretField } from "../components/secret-field";
import { ago, stamp } from "../format";
import type { MessageKey } from "../i18n";
import { notAPassword, usePatchSettings, useSettings } from "../settings";
import { ConfirmDialog, Empty, Failure, Field, IconButton, Loading, NotRefreshed, PageHeader, Panel, ReadFailure, Status, type Tone, useDiscardGuard } from "../ui";
import { NumberInput } from "@/components/number-input";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

type Source = Schemas["WatchlistSource"];
type UserProfile = Schemas["SeerrUserProfile"];
type View = Schemas["WatchlistView"];

const POLL_MS = 10_000;
const MIN_INTERVAL = 15;
const MAX_INTERVAL = 1440;
const MAX_LIMIT = 100;
/** The "no 4K profile" choice: a select item cannot hold an empty value. */
const NO_4K = "none";
/** A user without a profile of their own: a select item cannot hold an empty value. */
const DEFAULT_PROFILE = "__default__";

const stateTone: Record<string, Tone> = {
  ready: "success",
  queued: "success",
  pending: "primary",
  not_found: "warning",
  error: "warning",
  gave_up: "destructive",
  declined: "muted",
  skipped: "muted",
};

/**
 * Watchlists (Trakt, Plex, MDBList, Simkl, AniList) and Overseerr/Jellyseerr requests: titles are searched and
 * prepared or queued (#800, #901).
 */
export function Watchlists() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const settings = useSettings();
  const patch = usePatchSettings();
  // The id of the watchlist being edited, `""` for the add dialog, null when closed.
  const [editing, setEditing] = useState<string | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);
  const [connecting, setConnecting] = useState<string | null>(null);
  const [opened, setOpened] = useState<string | null>(null);
  const lists = useQuery({ queryKey: ["watchlists"], queryFn: () => body(api.GET("/api/v1/watchlists")), refetchInterval: POLL_MS });
  const run = useMutation({
    mutationFn: (id: string) => body(api.POST("/api/v1/watchlists/{id}/run", { params: { path: { id } } })),
    onSuccess: () => {
      toast.success(t("watchlists.toast.running"));
      void client.invalidateQueries({ queryKey: ["watchlists"] });
    },
    onError: (e) => toast.error((e as Error).message),
  });
  const disconnect = useMutation({
    mutationFn: (id: string) => body(api.DELETE("/api/v1/watchlists/{id}/connect", { params: { path: { id } } })),
    onSuccess: () => void client.invalidateQueries({ queryKey: ["watchlists"] }),
    onError: (e) => toast.error((e as Error).message),
  });

  if (!settings.data || !lists.data)
    return (
      <>
        <PageHeader title={t("watchlists.title")} description={t("watchlists.intro")} />
        <ReadFailure query={[settings, lists]} />
        {!settings.error && !lists.error && <Loading />}
      </>
    );

  const current = settings.data.settings;
  const configured = current.watchlists ?? [];
  const close = () => {
    setEditing(null);
    patch.reset();
  };
  const save = (next: Source[], done: () => void, onError: ((e: Error) => void) | undefined = (e) => toast.error(e.message)) =>
    patch.mutate(
      { changes: { watchlists: next }, revision: settings.data.revision },
      {
        onSuccess: () => {
          done();
          void client.invalidateQueries({ queryKey: ["watchlists"] });
        },
        onError,
      },
    );
  const sourceOf = (id: string) => configured.find((s) => s.id === id);

  const store = (next: Source) => {
    const previous = configured.find((s) => s.id === next.id && next.id !== "");
    // The stored sign-in belongs to the Trakt or Simkl app it was made with; another app needs a new one.
    const reconnect =
      (previous?.kind === "trakt" && (previous.trakt_client_id !== next.trakt_client_id || previous.trakt_client_secret !== next.trakt_client_secret)) ||
      (previous?.kind === "simkl" && previous.simkl_client_id !== next.simkl_client_id);
    save(
      previous ? configured.map((s) => (s.id === next.id ? next : s)) : [...configured, next],
      () => {
        close();
        if (reconnect) disconnect.mutate(next.id, { onSuccess: () => setConnecting(next.id) });
      },
      // The dialog shows the error itself.
      () => undefined,
    );
  };

  return (
    <div className="flex flex-col gap-4">
      <PageHeader title={t("watchlists.title")} description={t("watchlists.intro")}>
        <Button size="sm" onClick={() => setEditing("")} disabled={current.profiles.profiles.length === 0}>
          <Plus className="size-4" /> {t("watchlists.add")}
        </Button>
      </PageHeader>
      <NotRefreshed query={[settings, lists]} />
      {current.profiles.profiles.length === 0 && <Empty title={t("watchlists.no_profile.title")}>{t("watchlists.no_profile.body")}</Empty>}
      {current.profiles.profiles.length > 0 && lists.data.watchlists.length === 0 && (
        <Empty title={t("watchlists.empty.title")}>{t("watchlists.empty.hint")}</Empty>
      )}
      {lists.data.watchlists.map((view) => {
        const source = sourceOf(view.id);
        return (
          <Panel key={view.id}>
            <div className="flex flex-col gap-3 p-4">
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0">
                  <h2 className="truncate font-medium">{view.name}</h2>
                  <div className="mt-1 flex flex-wrap items-center gap-2 text-xs">
                    <Badge variant="secondary">{t(kindLabels[view.kind])}</Badge>
                    <Badge variant="outline">{view.action === "preflight" ? t("watchlists.action.preflight") : t("watchlists.action.enqueue")}</Badge>
                    <span className="text-muted-foreground">{t("watchlists.every", { count: view.poll_interval_minutes })}</span>
                  </div>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <label className="flex items-center gap-2 text-sm">
                    <Switch
                      checked={view.enabled}
                      disabled={!source || patch.isPending}
                      onCheckedChange={(enabled) => source && save(configured.map((s) => (s.id === view.id ? { ...s, enabled } : s)), () => undefined)}
                      aria-label={t("watchlists.enabled", { name: view.name })}
                    />
                    {t("watchlists.on")}
                  </label>
                  {(view.kind === "trakt" || view.kind === "plex" || view.kind === "simkl") &&
                    (view.connected ? (
                      <Button size="sm" variant="outline" disabled={disconnect.isPending} onClick={() => disconnect.mutate(view.id)}>
                        <Unlink className="size-4" /> {t("watchlists.disconnect")}
                      </Button>
                    ) : (
                      <Button size="sm" onClick={() => setConnecting(view.id)}>
                        <Link2 className="size-4" /> {t("watchlists.connect")}
                      </Button>
                    ))}
                  {view.kind === "seerr" && <TestConnection id={view.id} />}
                  <Button size="sm" variant="outline" disabled={run.isPending || view.running || !view.connected} onClick={() => run.mutate(view.id)}>
                    <Play className="size-4" /> {t("watchlists.run")}
                  </Button>
                  <IconButton label={t("watchlists.edit", { name: view.name })} disabled={!source} onClick={() => setEditing(view.id)}>
                    <Pencil />
                  </IconButton>
                  <IconButton label={t("watchlists.remove")} onClick={() => setRemoving(view.id)}>
                    <Trash2 />
                  </IconButton>
                </div>
              </div>
              <RunLine view={view} />
              {view.kind === "seerr" && source && (
                <label className="flex items-start gap-2 text-sm">
                  <Switch
                    checked={source.decline_given_up}
                    disabled={patch.isPending}
                    onCheckedChange={(decline_given_up) => save(configured.map((s) => (s.id === view.id ? { ...s, decline_given_up } : s)), () => undefined)}
                    className="mt-0.5"
                  />
                  <span>
                    {t("watchlists.field.decline_given_up")}
                    <span className="text-muted-foreground block text-xs">{t("watchlists.hint.decline_given_up")}</span>
                  </span>
                </label>
              )}
              {view.kind === "seerr" && source && (
                <UserProfiles
                  id={view.id}
                  profiles={current.profiles.profiles.map((p) => ({ token: p.token, name: p.name }))}
                  value={source.seerr_user_profiles}
                  disabled={patch.isPending}
                  onChange={(next) => save(configured.map((s) => (s.id === view.id ? { ...s, seerr_user_profiles: next } : s)), () => undefined)}
                />
              )}
              {view.kind === "seerr" && source && (
                <HookBox
                  key={settings.data.revision}
                  view={view}
                  token={source.hook_token}
                  pending={patch.isPending}
                  onNewToken={() =>
                    save(
                      configured.map((s) => (s.id === view.id ? { ...s, hook_token: "" } : s)),
                      () => toast.success(t("watchlists.toast.new_token")),
                    )
                  }
                />
              )}
              <Counts view={view} />
              <div>
                <Button size="sm" variant="ghost" onClick={() => setOpened(opened === view.id ? null : view.id)} aria-expanded={opened === view.id}>
                  {opened === view.id ? t("watchlists.hide_titles") : t("watchlists.show_titles")}
                </Button>
              </div>
              {opened === view.id && <Items id={view.id} seerr={view.kind === "seerr"} />}
            </div>
          </Panel>
        );
      })}

      {editing !== null && (
        <SourceDialog
          source={sourceOf(editing) ?? null}
          profiles={current.profiles.profiles.map((p) => ({ token: p.token, name: p.name }))}
          categories={[current.sab.manual_category, ...current.sab.categories]}
          pending={patch.isPending}
          error={patch.error}
          onClose={close}
          onSave={store}
        />
      )}
      <ConfirmDialog
        open={removing !== null}
        onOpenChange={(open) => !open && setRemoving(null)}
        title={t("watchlists.remove_dialog.title")}
        message={t("watchlists.remove_dialog.message", { name: sourceOf(removing ?? "")?.name ?? "" })}
        confirm={t("watchlists.remove_dialog.confirm")}
        onConfirm={() => removing !== null && save(configured.filter((s) => s.id !== removing), () => setRemoving(null))}
      />
      {connecting && <Connect id={connecting} name={sourceOf(connecting)?.name ?? ""} kind={sourceOf(connecting)?.kind ?? "trakt"} onClose={() => setConnecting(null)} />}
    </div>
  );
}

function RunLine({ view }: { view: View }) {
  const { t } = useTranslation();
  return (
    <div className="flex flex-wrap items-center gap-x-4 gap-y-1 text-xs">
      {!view.connected ? (
        <Status tone="warning" compact>
          {t("watchlists.not_connected")}
        </Status>
      ) : view.running ? (
        <Status tone="primary" compact>
          {t("watchlists.running")}
        </Status>
      ) : view.error ? (
        <Status tone="destructive" compact>
          {view.error}
        </Status>
      ) : view.last_run_ms == null ? (
        <span className="text-muted-foreground">{t("watchlists.not_run")}</span>
      ) : (
        <Status tone="success" compact>
          <span title={stamp(view.last_run_ms)}>{t("watchlists.last_run", { when: ago(view.last_run_ms) })}</span>
        </Status>
      )}
      {view.next_run_ms != null && view.enabled && (
        <span className="text-muted-foreground" title={stamp(view.next_run_ms)}>
          {t("watchlists.next", { when: ago(view.next_run_ms) })}
        </span>
      )}
    </div>
  );
}

/**
 * Maps the users of an Overseerr/Jellyseerr instance to search profiles. The users are loaded from
 * the instance (a saved watchlist by its id, the add dialog with what was typed), so nobody types
 * an id; a user left on the default uses the watchlist's own profile.
 */
function UserProfiles({
  id,
  url = "",
  apiKey = "",
  canLoad = true,
  profiles,
  value,
  onChange,
  disabled = false,
}: {
  id?: string;
  url?: string;
  apiKey?: string;
  canLoad?: boolean;
  profiles: { token: string; name: string }[];
  value: UserProfile[];
  onChange: (next: UserProfile[]) => void;
  disabled?: boolean;
}) {
  const { t } = useTranslation();
  const [users, setUsers] = useState<{ id: number; name: string }[] | null>(null);
  const load = useMutation({
    mutationFn: () => body(api.POST("/api/v1/watchlists/seerr-users", { body: { id, seerr_url: url, seerr_api_key: apiKey } })),
    onSuccess: (result) => setUsers(result.users),
    onError: (e) => toast.error(t("watchlists.test.failed", { reason: (e as Error).message })),
  });
  // Users that are mapped but no longer on the instance stay editable, so a stale mapping can be cleared.
  const rows = [
    ...(users ?? []),
    ...value.filter((m) => !(users ?? []).some((u) => u.id === m.user_id)).map((m) => ({ id: m.user_id, name: t("watchlists.user_profiles.unknown", { id: m.user_id }) })),
  ];
  const choose = (user: number, token: string) =>
    onChange(token === DEFAULT_PROFILE ? value.filter((m) => m.user_id !== user) : [...value.filter((m) => m.user_id !== user), { user_id: user, profile_token: token }]);
  return (
    <div className="flex flex-col gap-3 rounded-md border p-3">
      <div>
        <h3 className="text-sm font-medium">{t("watchlists.user_profiles.title")}</h3>
        <p className="text-muted-foreground text-xs">{t("watchlists.user_profiles.hint")}</p>
      </div>
      <div>
        <Button type="button" size="sm" variant="outline" disabled={disabled || !canLoad || load.isPending} onClick={() => load.mutate()}>
          {load.isPending ? <Loader2 className="size-4 animate-spin" /> : <Users className="size-4" />} {t("watchlists.user_profiles.load")}
        </Button>
      </div>
      {users !== null && rows.length === 0 && <p className="text-muted-foreground text-sm">{t("watchlists.user_profiles.none")}</p>}
      {rows.map((user) => (
        <div key={user.id} className="grid grid-cols-2 items-center gap-3 text-sm">
          <span className="truncate" title={user.name}>
            {user.name}
          </span>
          <Select value={value.find((m) => m.user_id === user.id)?.profile_token ?? DEFAULT_PROFILE} onValueChange={(token) => choose(user.id, token)} disabled={disabled}>
            <SelectTrigger aria-label={t("watchlists.user_profiles.for_user", { name: user.name })}>
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value={DEFAULT_PROFILE}>{t("watchlists.user_profiles.default")}</SelectItem>
              {profiles.map((p) => (
                <SelectItem key={p.token} value={p.token}>
                  {p.name || p.token}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
      ))}
    </div>
  );
}

/**
 * Reads one page of requests from Overseerr/Jellyseerr and says how many it found, or why not.
 * A saved watchlist is tested by its id (the server holds the key); the add dialog sends what
 * was typed.
 */
function TestConnection({ id, url = "", apiKey = "", disabled = false }: { id?: string; url?: string; apiKey?: string; disabled?: boolean }) {
  const { t } = useTranslation();
  const test = useMutation({
    mutationFn: () => body(api.POST("/api/v1/watchlists/test", { body: { id, seerr_url: url, seerr_api_key: apiKey } })),
    onSuccess: (result) => toast.success(t("watchlists.test.ok", { count: result.requests })),
    onError: (e) => toast.error(t("watchlists.test.failed", { reason: (e as Error).message })),
  });
  return (
    <Button type="button" size="sm" variant="outline" disabled={disabled || test.isPending} onClick={() => test.mutate()}>
      {test.isPending ? <Loader2 className="size-4 animate-spin" /> : <Plug className="size-4" />} {t("watchlists.test.button")}
    </Button>
  );
}

const kindLabels = {
  trakt: "watchlists.kind.trakt",
  mdblist: "watchlists.kind.mdblist",
  plex: "watchlists.kind.plex",
  seerr: "watchlists.kind.seerr",
  simkl: "watchlists.kind.simkl",
  anilist: "watchlists.kind.anilist",
} as const satisfies Record<Source["kind"], MessageKey>;

/** Where Overseerr/Jellyseerr sends its webhook, and the token it sends along. */
function HookBox({ view, token, pending, onNewToken }: { view: View; token: string; pending: boolean; onNewToken: () => void }) {
  const { t } = useTranslation();
  const url = view.hook_url ?? appOrigin() + (view.hook_path ?? "");
  return (
    <div className="flex flex-col gap-3 rounded-md border p-3">
      <div>
        <h3 className="text-sm font-medium">{t("watchlists.hook.title")}</h3>
        <p className="text-muted-foreground text-xs">{t("watchlists.hook.setup")}</p>
      </div>
      <CopyField id={`wl-hook-url-${view.id}`} label={t("watchlists.hook.url")} copyLabel={t("watchlists.hook.copy_url")} value={url} />
      <SecretField
        id={`wl-hook-token-${view.id}`}
        label={t("watchlists.hook.token")}
        copyLabel={t("watchlists.hook.copy_token")}
        value={token}
        locked={false}
        readOnly
        reveal={{ path: `watchlists.${view.id}.hook_token`, label: t("watchlists.hook.reveal_token"), hide: t("watchlists.hook.hide_token") }}
        hint={t("watchlists.hook.token_hint")}
        action={
          <Button type="button" variant="outline" disabled={pending} onClick={onNewToken}>
            <KeyRound />
            {t("watchlists.hook.new_token")}
          </Button>
        }
        onChange={() => undefined}
      />
    </div>
  );
}

const stateLabels = {
  ready: "watchlists.state.ready",
  queued: "watchlists.state.queued",
  pending: "watchlists.state.pending",
  not_found: "watchlists.state.not_found",
  error: "watchlists.state.error",
  gave_up: "watchlists.state.gave_up",
  declined: "watchlists.state.declined",
  skipped: "watchlists.state.skipped",
} as const satisfies Record<string, MessageKey>;
const countKeys = Object.keys(stateLabels) as (keyof typeof stateLabels)[];

function Counts({ view }: { view: View }) {
  const { t } = useTranslation();
  return (
    <dl className="flex flex-wrap gap-x-5 gap-y-1 text-sm" aria-label={t("watchlists.counts")}>
      {countKeys.map((key) => (
        <div key={key} className="flex items-baseline gap-1.5">
          <dt className="text-muted-foreground text-xs">{t(stateLabels[key])}</dt>
          <dd className="tabular-nums">{view.counts[key]}</dd>
        </div>
      ))}
    </dl>
  );
}

function Items({ id, seerr }: { id: string; seerr: boolean }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [declining, setDeclining] = useState<string | null>(null);
  const items = useQuery({
    queryKey: ["watchlists", id, "items"],
    queryFn: () => body(api.GET("/api/v1/watchlists/{id}/items", { params: { path: { id } } })),
    refetchInterval: POLL_MS,
  });
  const retry = useMutation({
    mutationFn: (key: string) => body(api.POST("/api/v1/watchlists/{id}/retry", { params: { path: { id } }, body: { key } })),
    onSuccess: () => {
      toast.success(t("watchlists.toast.retry"));
      void client.invalidateQueries({ queryKey: ["watchlists"] });
    },
    onError: (e) => toast.error((e as Error).message),
  });
  const decline = useMutation({
    mutationFn: (key: string) => body(api.POST("/api/v1/watchlists/{id}/decline", { params: { path: { id } }, body: { key } })),
    onSuccess: () => {
      toast.success(t("watchlists.toast.declined"));
      setDeclining(null);
      void client.invalidateQueries({ queryKey: ["watchlists"] });
    },
    onError: (e) => {
      setDeclining(null);
      toast.error((e as Error).message);
    },
  });
  if (items.error) return <Failure error={items.error} />;
  if (!items.data) return <Loading />;
  if (items.data.items.length === 0) return <p className="text-muted-foreground text-sm">{t("watchlists.items.empty")}</p>;
  return (
    <>
    <Table>
      <TableHeader>
        <TableRow>
          <TableHead>{t("watchlists.items.title")}</TableHead>
          <TableHead>{t("watchlists.items.state")}</TableHead>
          <TableHead className="hidden md:table-cell">{t("watchlists.items.detail")}</TableHead>
          <TableHead className="w-0" />
        </TableRow>
      </TableHeader>
      <TableBody>
        {items.data.items.map((item) => (
          <TableRow key={item.key}>
            <TableCell className="max-w-0 truncate font-medium" title={item.title}>
              {item.title}
            </TableCell>
            <TableCell>
              <Status tone={stateTone[item.state] ?? "muted"} compact>
                {item.state in stateLabels ? t(stateLabels[item.state as keyof typeof stateLabels]) : item.state}
              </Status>
            </TableCell>
            <TableCell className="text-muted-foreground hidden max-w-0 truncate text-xs md:table-cell" title={item.detail}>
              {item.detail}
            </TableCell>
            <TableCell className="w-0">
              {["gave_up", "error", "not_found"].includes(item.state) && (
                <Button size="sm" variant="ghost" disabled={retry.isPending} onClick={() => retry.mutate(item.key)}>
                  <RotateCcw className="size-4" /> {t("watchlists.items.retry")}
                </Button>
              )}
              {seerr && item.state === "gave_up" && (
                <Button size="sm" variant="ghost" disabled={decline.isPending} onClick={() => setDeclining(item.key)}>
                  <Ban className="size-4" /> {t("watchlists.items.decline")}
                </Button>
              )}
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>
    <ConfirmDialog
      open={declining !== null}
      onOpenChange={(open) => !open && setDeclining(null)}
      title={t("watchlists.decline_dialog.title")}
      message={t("watchlists.decline_dialog.message")}
      confirm={t("watchlists.decline_dialog.confirm")}
      onConfirm={() => declining !== null && decline.mutate(declining)}
    />
    </>
  );
}

const connectDescriptions = {
  trakt: "watchlists.connect_dialog.description",
  plex: "watchlists.connect_dialog.description_plex",
  simkl: "watchlists.connect_dialog.description_simkl",
} as const satisfies Record<string, MessageKey>;

/** A device flow or PIN: a code to type at the service, then waiting for the approval. */
function Connect({ id, name, kind, onClose }: { id: string; name: string; kind: Source["kind"]; onClose: () => void }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const start = useQuery({
    queryKey: ["watchlists", id, "connect"],
    queryFn: () => body(api.POST("/api/v1/watchlists/{id}/connect", { params: { path: { id } } })),
    // A code is made once per dialog; refetching would replace it under the user.
    staleTime: Infinity,
    gcTime: 0,
    retry: false,
  });
  const [state, setState] = useState<string>("pending");
  const interval = Math.max(5, start.data?.interval ?? 5);
  // The parent passes a new `onClose` on every render (it re-renders on each poll); keeping it
  // in a ref stops that from resetting the timer before it fires.
  const close = useRef(onClose);
  useEffect(() => {
    close.current = onClose;
  });
  useEffect(() => {
    if (!start.data || state !== "pending") return;
    const timer = window.setInterval(() => {
      void body(api.POST("/api/v1/watchlists/{id}/connect/poll", { params: { path: { id } } })).then(
        (answer) => {
          setState(answer.state);
          if (answer.state === "connected") {
            void client.invalidateQueries({ queryKey: ["watchlists"] });
            toast.success(t("watchlists.connect_dialog.done", { name }));
            close.current();
          }
        },
        () => undefined,
      );
    }, interval * 1000);
    return () => window.clearInterval(timer);
  }, [start.data, state, id, interval, client, name, t]);
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("watchlists.connect_dialog.title", { name })}</DialogTitle>
          <DialogDescription>{t(connectDescriptions[kind === "plex" || kind === "simkl" ? kind : "trakt"])}</DialogDescription>
        </DialogHeader>
        {start.isPending && <Loader2 className="text-muted-foreground mx-auto animate-spin" />}
        {start.isError && <Failure error={start.error} />}
        {start.data && (
          <div className="grid justify-items-center gap-2">
            <a className="text-primary underline" href={start.data.verification_url} target="_blank" rel="noreferrer">
              {start.data.verification_url}
            </a>
            <code className="bg-muted rounded px-3 py-2 font-mono text-lg tracking-widest select-all">{start.data.user_code}</code>
            <p className="text-muted-foreground text-xs" role="status">
              {state === "pending" && t("watchlists.connect_dialog.waiting")}
              {state === "denied" && t("watchlists.connect_dialog.denied")}
              {(state === "expired" || state === "no_code") && t("watchlists.connect_dialog.expired")}
            </p>
          </div>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** Add or edit one watchlist. An edit keeps its id, so the server restores masked keys and keeps the sign-in. */
function SourceDialog({
  source,
  profiles,
  categories,
  pending,
  error,
  onClose,
  onSave,
}: {
  source: Source | null;
  profiles: { token: string; name: string }[];
  categories: string[];
  pending: boolean;
  error: Error | null;
  onClose: () => void;
  onSave: (source: Source) => void;
}) {
  const { t } = useTranslation();
  const [kind, setKind] = useState<Source["kind"]>(source?.kind ?? "trakt");
  const [name, setName] = useState(source?.name ?? "");
  const [profile, setProfile] = useState(source?.profile_token ?? "");
  const [profile4k, setProfile4k] = useState(source?.profile_token_4k || NO_4K);
  const [action, setAction] = useState<Source["action"]>(source?.action ?? "preflight");
  const [category, setCategory] = useState(source?.category ?? "");
  const [list, setList] = useState(source?.list ?? "");
  const [clientId, setClientId] = useState(source?.trakt_client_id ?? "");
  const [clientSecret, setClientSecret] = useState(source?.trakt_client_secret ?? "");
  const [apiKey, setApiKey] = useState((source?.kind === "seerr" ? source.seerr_api_key : source?.mdblist_api_key) ?? "");
  const [seerrUrl, setSeerrUrl] = useState(source?.seerr_url ?? "");
  const [simklId, setSimklId] = useState(source?.simkl_client_id ?? "");
  const [interval, setIntervalMinutes] = useState(source?.poll_interval_minutes ?? 30);
  const [limit, setLimit] = useState(source?.limit_per_run ?? 20);
  const [backlog, setBacklog] = useState(source?.backlog ?? false);
  const [declineGivenUp, setDeclineGivenUp] = useState(source?.decline_given_up ?? false);
  const [userProfiles, setUserProfiles] = useState<UserProfile[]>(source?.seerr_user_profiles ?? []);
  const values = [kind, name, profile, profile4k, action, category, list, clientId, clientSecret, apiKey, seerrUrl, simklId, interval, limit, backlog, declineGivenUp, userProfiles];
  // The first render's values: what a dirty form is compared with.
  const [initial] = useState(() => JSON.stringify(values));
  const guard = useDiscardGuard(JSON.stringify(values) !== initial, onClose);
  const chosen = profile || profiles[0]?.token || "";
  const complete =
    name.trim() !== "" &&
    chosen !== "" &&
    (kind === "trakt"
      ? clientId.trim() !== "" && clientSecret.trim() !== ""
      : kind === "seerr"
        ? URL.canParse(seerrUrl.trim()) && apiKey.trim() !== ""
        : kind === "simkl"
          ? simklId.trim() !== ""
          : kind === "anilist"
            ? list.trim() !== ""
            : kind === "plex" || (apiKey.trim() !== "" && list.trim() !== ""));
  const submit = () =>
    onSave({
      id: source?.id ?? "",
      kind,
      name: name.trim(),
      profile_token: chosen,
      profile_token_4k: kind === "seerr" && profile4k !== NO_4K ? profile4k : "",
      seerr_user_profiles: kind === "seerr" ? userProfiles : [],
      decline_given_up: kind === "seerr" && declineGivenUp,
      action,
      enabled: source?.enabled ?? true,
      poll_interval_minutes: interval,
      limit_per_run: limit,
      category: action === "enqueue" ? category || categories[0] || "" : "",
      backlog,
      list: kind === "trakt" || kind === "mdblist" || kind === "anilist" ? list.trim() : "",
      simkl_client_id: kind === "simkl" ? simklId.trim() : "",
      trakt_client_id: kind === "trakt" ? clientId.trim() : "",
      trakt_client_secret: kind === "trakt" ? clientSecret.trim() : "",
      mdblist_api_key: kind === "mdblist" ? apiKey.trim() : "",
      seerr_url: kind === "seerr" ? seerrUrl.trim() : "",
      seerr_api_key: kind === "seerr" ? apiKey.trim() : "",
      hook_token: source?.hook_token ?? "",
    });
  return (
    <Dialog open onOpenChange={(o) => !o && guard.requestClose()}>
      <DialogContent className="max-h-[90vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{source ? t("watchlists.edit_dialog.title", { name: source.name }) : t("watchlists.add_dialog.title")}</DialogTitle>
          <DialogDescription>{t("watchlists.add_dialog.description")}</DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-3"
          onSubmit={(e) => {
            e.preventDefault();
            submit();
          }}
        >
          <Field id="wl-kind" label={t("watchlists.field.kind")}>
            <Select value={kind} disabled={source !== null} onValueChange={(v) => setKind(v as Source["kind"])}>
              <SelectTrigger id="wl-kind">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="trakt">{t("watchlists.kind.trakt")}</SelectItem>
                <SelectItem value="mdblist">{t("watchlists.kind.mdblist")}</SelectItem>
                <SelectItem value="plex">{t("watchlists.kind.plex")}</SelectItem>
                <SelectItem value="simkl">{t("watchlists.kind.simkl")}</SelectItem>
                <SelectItem value="anilist">{t("watchlists.kind.anilist")}</SelectItem>
                <SelectItem value="seerr">{t("watchlists.kind.seerr")}</SelectItem>
              </SelectContent>
            </Select>
          </Field>
          <Field id="wl-name" label={t("watchlists.field.name")}>
            <Input id="wl-name" maxLength={64} value={name} onChange={(e) => setName(e.target.value)} {...notAPassword} />
          </Field>
          {kind === "trakt" ? (
            <>
              <Field id="wl-client-id" label={t("watchlists.field.client_id")} hint={t("watchlists.hint.trakt_app")}>
                <Input id="wl-client-id" className="font-mono" value={clientId} onChange={(e) => setClientId(e.target.value)} {...notAPassword} />
              </Field>
              <Field id="wl-client-secret" label={t("watchlists.field.client_secret")}>
                <Input
                  id="wl-client-secret"
                  type="password"
                  autoComplete="off"
                  className="font-mono"
                  value={clientSecret}
                  onChange={(e) => setClientSecret(e.target.value)}
                />
              </Field>
              <Field id="wl-list" label={t("watchlists.field.trakt_list")} hint={t("watchlists.hint.trakt_list")}>
                <Input id="wl-list" className="font-mono" value={list} onChange={(e) => setList(e.target.value)} {...notAPassword} />
              </Field>
            </>
          ) : kind === "plex" ? (
            <p className="text-muted-foreground text-sm">{t("watchlists.hint.plex")}</p>
          ) : kind === "simkl" ? (
            <Field id="wl-simkl-id" label={t("watchlists.field.simkl_client_id")} hint={t("watchlists.hint.simkl_app")}>
              <Input id="wl-simkl-id" className="font-mono" value={simklId} onChange={(e) => setSimklId(e.target.value)} {...notAPassword} />
            </Field>
          ) : kind === "anilist" ? (
            <Field id="wl-list" label={t("watchlists.field.anilist_user")} hint={t("watchlists.hint.anilist_user")}>
              <Input id="wl-list" value={list} onChange={(e) => setList(e.target.value)} {...notAPassword} />
            </Field>
          ) : kind === "seerr" ? (
            <>
              <p className="text-muted-foreground text-sm">{t("watchlists.hint.seerr")}</p>
              <Field id="wl-seerr-url" label={t("watchlists.field.seerr_url")} hint={t("watchlists.hint.seerr_url")}>
                {/* An example address reads the same in every language. i18next-instrument-ignore-next-line */}
                <Input id="wl-seerr-url" className="font-mono" placeholder="http://overseerr:5055" value={seerrUrl} onChange={(e) => setSeerrUrl(e.target.value)} {...notAPassword} />
              </Field>
              <Field id="wl-api-key" label={t("watchlists.field.seerr_api_key")} hint={t("watchlists.hint.seerr_api_key")}>
                <Input id="wl-api-key" type="password" autoComplete="off" className="font-mono" value={apiKey} onChange={(e) => setApiKey(e.target.value)} />
              </Field>
              <div>
                <TestConnection id={source?.id} url={seerrUrl.trim()} apiKey={apiKey.trim()} disabled={!URL.canParse(seerrUrl.trim()) || apiKey.trim() === ""} />
              </div>
            </>
          ) : (
            <>
              <Field id="wl-api-key" label={t("watchlists.field.api_key")}>
                <Input id="wl-api-key" type="password" autoComplete="off" className="font-mono" value={apiKey} onChange={(e) => setApiKey(e.target.value)} />
              </Field>
              <Field id="wl-list" label={t("watchlists.field.mdblist_list")} hint={t("watchlists.hint.mdblist_list")}>
                <Input id="wl-list" className="font-mono" value={list} onChange={(e) => setList(e.target.value)} {...notAPassword} />
              </Field>
            </>
          )}
          <Field id="wl-profile" label={t("watchlists.field.profile")} hint={t("watchlists.hint.profile")}>
            <Select value={chosen} onValueChange={setProfile}>
              <SelectTrigger id="wl-profile">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {profiles.map((p) => (
                  <SelectItem key={p.token} value={p.token}>
                    {p.name || p.token}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>
          {kind === "seerr" && (
            <Field id="wl-profile-4k" label={t("watchlists.field.profile_4k")} hint={t("watchlists.hint.profile_4k")}>
              <Select value={profile4k} onValueChange={setProfile4k}>
                <SelectTrigger id="wl-profile-4k">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={NO_4K}>{t("watchlists.profile_4k.none")}</SelectItem>
                  {profiles.map((p) => (
                    <SelectItem key={p.token} value={p.token}>
                      {p.name || p.token}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
          )}
          {kind === "seerr" && (
            <UserProfiles
              id={source?.id}
              url={seerrUrl.trim()}
              apiKey={apiKey.trim()}
              canLoad={URL.canParse(seerrUrl.trim()) && apiKey.trim() !== ""}
              profiles={profiles}
              value={userProfiles}
              onChange={setUserProfiles}
            />
          )}
          <Field id="wl-action" label={t("watchlists.field.action")} hint={action === "preflight" ? t("watchlists.hint.preflight") : t("watchlists.hint.enqueue")}>
            <Select value={action} onValueChange={(v) => setAction(v as Source["action"])}>
              <SelectTrigger id="wl-action">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                <SelectItem value="preflight">{t("watchlists.action.preflight")}</SelectItem>
                <SelectItem value="enqueue">{t("watchlists.action.enqueue")}</SelectItem>
              </SelectContent>
            </Select>
          </Field>
          {action === "enqueue" && (
            <Field id="wl-category" label={t("watchlists.field.category")}>
              <Select value={category || categories[0] || ""} onValueChange={setCategory}>
                <SelectTrigger id="wl-category">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {categories.map((c) => (
                    <SelectItem key={c} value={c}>
                      {c}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
          )}
          <div className="grid grid-cols-2 gap-3">
            <Field id="wl-interval" label={t("watchlists.field.interval")} hint={t("watchlists.hint.interval", { min: MIN_INTERVAL })}>
              <NumberInput id="wl-interval" min={MIN_INTERVAL} max={MAX_INTERVAL} className="font-mono" value={interval} onChange={setIntervalMinutes} />
            </Field>
            <Field id="wl-limit" label={t("watchlists.field.limit")} hint={t("watchlists.hint.limit")}>
              <NumberInput id="wl-limit" min={1} max={MAX_LIMIT} className="font-mono" value={limit} onChange={setLimit} />
            </Field>
          </div>
          <label className="flex items-start gap-2 text-sm">
            <Checkbox checked={backlog} onCheckedChange={(v) => setBacklog(v === true)} className="mt-0.5" />
            <span>
              {kind === "seerr" ? t("watchlists.field.backlog_requests") : t("watchlists.field.backlog")}
              <span className="text-muted-foreground block text-xs">{kind === "seerr" ? t("watchlists.hint.backlog_requests") : t("watchlists.hint.backlog")}</span>
            </span>
          </label>
          {kind === "seerr" && (
            <label className="flex items-start gap-2 text-sm">
              <Checkbox checked={declineGivenUp} onCheckedChange={(v) => setDeclineGivenUp(v === true)} className="mt-0.5" />
              <span>
                {t("watchlists.field.decline_given_up")}
                <span className="text-muted-foreground block text-xs">{t("watchlists.hint.decline_given_up")}</span>
              </span>
            </label>
          )}
          {error && <Failure error={error} />}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={guard.requestClose}>
              {t("common.cancel")}
            </Button>
            <Button disabled={pending || !complete}>{source ? t("common.save_changes") : t("watchlists.add")}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
      {guard.dialog}
    </Dialog>
  );
}
