import { useState } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, body, HttpError, type Schemas } from "./api/client";
import i18n from "./i18n";
import type { ForkDoc } from "./api/fork";
import { expectRestart } from "./connection";

// The generated schema predates the v1-fork sections; they are typed in `api/fork.ts`.
export type Settings = Schemas["Settings"] & ForkDoc;

export type SettingsView = Omit<Schemas["SettingsView"], "settings"> & { settings: Settings };

/** `refetchInterval` reloads the settings while a page is open, for pages that must notice changes made elsewhere. */
export function useSettings(refetchInterval?: number) {
  return useQuery({
    queryKey: ["settings"],
    queryFn: async () => (await body(api.GET("/api/v1/settings"))) as SettingsView,
    refetchInterval,
  });
}

export function useCatalog() {
  return useQuery({
    queryKey: ["catalog"],
    queryFn: () => body(api.GET("/api/v1/catalog")),
    staleTime: Infinity,
  });
}

/** The server-computed best-practice recommendations for the current settings. */
export function useRecommendations(refetchInterval?: number) {
  return useQuery({
    refetchInterval,
    queryKey: ["settings", "recommendations"],
    queryFn: async () => (await body(api.GET("/api/v1/settings/recommendations"))) as Schemas["Recommendation"][],
  });
}

/** The findings that still ask for something: passing first-run checks are not counted. */
export function openFindings(recs: Schemas["Recommendation"][]) {
  return recs.filter((rec) => !rec.satisfied && !rec.ignored);
}

/** Ignores a finding for `days` days, or until it is brought back when `days` is absent. */
export function useIgnoreFinding() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (arg: { key: string; days?: number }) =>
      body(api.POST("/api/v1/settings/recommendations/ignore", { body: arg })),
    onSuccess: () => client.invalidateQueries({ queryKey: ["settings", "recommendations"] }),
  });
}

/** Brings an ignored finding back among the open ones. */
export function useUnignoreFinding() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (key: string) => body(api.POST("/api/v1/settings/recommendations/unignore", { body: { key } })),
    onSuccess: () => client.invalidateQueries({ queryKey: ["settings", "recommendations"] }),
  });
}

/**
 * Saves the whole settings document as it was built from `revision`; masked secrets sent back unchanged are kept.
 * The server refuses it with a 409 when the settings changed since, so a stale page cannot undo what it has not seen.
 */
export function useSaveSettings() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: ({ settings, revision }: { settings: Settings; revision: string }) =>
      body(api.PATCH("/api/v1/settings", { body: { revision, changes: settings } }))
        .then((v) => v as SettingsView)
        .catch((error: unknown) => {
          if (!(error instanceof HttpError && error.status === 409)) throw error;
          throw new HttpError(409, i18n.t("settings.save.stale_list"), error.path);
        }),
    onSuccess: (view) => {
      client.setQueryData(["settings"], view);
      // A read that ran beside the save may be older than `view` or newer from elsewhere. Read again.
      void client.invalidateQueries({ queryKey: ["settings"], exact: true });
      void client.invalidateQueries({ queryKey: ["auth"] });
    },
    // A bucket change commits after the settings are saved, so a failure may follow a save that went through.
    // The save stays pending until the settings are read again, so the page knows what it was based on.
    onError: () => client.invalidateQueries({ queryKey: ["settings"] }),
  });
}

/**
 * Saves only `changes` on top of `revision`, so a stale page cannot revert what someone
 * else saved meanwhile. A 409 reloads the settings; the caller retries on the fresh view.
 */
export function usePatchSettings() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (patch: Schemas["SettingsPatch"]) =>
      body(api.PATCH("/api/v1/settings", { body: patch })).then((v) => v as SettingsView),
    onSuccess: (view) => {
      client.setQueryData(["settings"], view);
      void client.invalidateQueries({ queryKey: ["auth"] });
    },
    onError: (error) => {
      if (error instanceof HttpError && error.status === 409) {
        void client.invalidateQueries({ queryKey: ["settings"] });
      }
    },
  });
}

/** The server sends this in place of stored secrets. */
export const MASK = "********";

/** An editor's session: the entry it opened on. A new object is a new session. */
export type Opened<T> = { entry: T; isNew: boolean };

/** Fields the editor saves as secrets, which the server only ever sends back masked. */
const SECRETS = ["password", "api_key"];

const plain = (v: unknown): string =>
  JSON.stringify(v ?? null, (_, x: unknown) =>
    x && typeof x === "object" && !Array.isArray(x)
      ? Object.fromEntries(Object.entries(x).filter(([, v]) => v != null).sort(([a], [b]) => (a < b ? -1 : 1)))
      : x,
  );

/**
 * Keeps an open editor from overwriting what it has not seen. `stored` is the entry the server holds now; `ignore`
 * names a field the editor does not edit. The editor is `stale` once its entry changed or was removed elsewhere.
 * A saved secret reads as `MASK`, so a replaced one cannot be seen: `send` refuses a newly typed secret once when
 * the settings changed since the editor opened. `send` is asked before each save and records what goes out, so a
 * save that was stored but whose answer got lost is not taken for someone else's change.
 */
export function useOpenedEntry<T extends object>({
  opened,
  stored,
  revision,
  saving,
  ignore,
}: {
  opened: Opened<T> | null;
  stored: T | undefined;
  revision: string;
  saving: boolean;
  ignore?: keyof T & string;
}) {
  const start = () => ({
    opened,
    base: opened && !opened.isNew ? opened.entry : undefined,
    seen: revision,
    sent: undefined as T | undefined,
    saving: false,
    stale: null as "changed" | "removed" | null,
    refused: null as string | null,
  });
  const [state, setState] = useState(start);
  const bare = (entry: T) => plain(ignore ? { ...entry, [ignore]: null } : entry);
  // The stored entry is what was sent, with secrets masked.
  const isSent = (entry: T, sent: T) =>
    bare(entry) ===
    bare(
      Object.fromEntries(
        Object.entries(sent).map(([k, v]) => [k, v && SECRETS.includes(k) && entry[k as keyof T] === MASK ? MASK : v]),
      ) as T,
    );

  let next = state.opened === opened ? state : start();
  if (opened && saving) {
    if (next.sent && !next.saving) next = { ...next, saving: true };
  } else if (opened) {
    // The save ended: whatever it changed, the user has been told about.
    if (next.saving) next = { ...next, saving: false, seen: revision };
    if (!next.stale) {
      const { base, sent } = next;
      if (stored && sent && isSent(stored, sent)) {
        if (!base || bare(base) !== bare(stored)) next = { ...next, base: stored };
      } else if (base ? !stored || bare(base) !== bare(stored) : stored !== undefined) {
        next = { ...next, stale: stored ? "changed" : "removed", refused: null };
      }
    }
  }
  if (next !== state) setState(next);

  return {
    stale: next.stale,
    /** The secret field whose save was just refused. */
    refused: next.refused,
    send: (draft: T): boolean => {
      if (next.stale) return false;
      const typed = SECRETS.find((k) => {
        const value = draft[k as keyof T];
        return !!value && value !== MASK && value !== next.base?.[k as keyof T];
      });
      if (next.base && typed && revision !== next.seen) {
        setState({ ...next, seen: revision, refused: typed });
        return false;
      }
      setState({ ...next, sent: draft, refused: null });
      return true;
    },
  };
}

/** Keeps password managers from filling or saving API keys. */
export const notAPassword = {
  autoComplete: "off",
  "data-1p-ignore": true,
  "data-lpignore": "true",
  "data-form-type": "other",
  "data-bwignore": true,
} as const;

const RESTART_WAIT_MS = 5 * 60_000;
// One poll request; a process that accepts the connection but never answers must not stall the wait.
const POLL_REQUEST_MS = 10_000;

export type Restarted = "restarted" | "signed-out";

/** `pollForRestart`, during which the page does not call the silence of the server a problem. */
export async function waitForRestart(...args: Parameters<typeof pollForRestart>): Promise<Restarted> {
  const over = expectRestart();
  try {
    return await pollForRestart(...args);
  } finally {
    over();
  }
}

/**
 * Polls until a new process answers. `before` is `started_ms` from before the request;
 * `attempt` is the id the restore or undo request returned. Uses only server values: the
 * browser clock is never compared with a server time.
 */
async function pollForRestart(
  before: number,
  opts: {
    attempt?: string;
    pollMs?: number;
    deadlineMs?: number;
    onProgress?: (running: Schemas["LiveMaintenance"] | null) => void;
  } = {},
): Promise<Restarted> {
  const { attempt, pollMs = 1000, deadlineMs = RESTART_WAIT_MS, onProgress } = opts;
  // Set once the old process may be gone; a reported `staging` attempt clears it.
  let deadline: number | null = null;
  const start = () => {
    deadline ??= Date.now() + deadlineMs;
  };
  // `null` when the request did not reach a process.
  const get = async <T>(request: Promise<{ data?: T; response: Response }>) => {
    try {
      const { data, response } = await request;
      return { data, status: response.status };
    } catch {
      return null;
    }
  };
  for (;;) {
    if (deadline != null && Date.now() >= deadline) throw new Error("neodysk has not come back after 5 minutes; check its logs");
    await new Promise((resolve) => setTimeout(resolve, pollMs));
    const status = await get(api.GET("/api/v1/status", { signal: AbortSignal.timeout(POLL_REQUEST_MS) }));
    if (status?.status === 401) return "signed-out";
    if (!status || status.status >= 500 || !status.data) {
      start();
      continue;
    }
    if (status.data.started_ms !== before) return "restarted";
    const maintenance = await get(api.GET("/api/v1/maintenance", { signal: AbortSignal.timeout(POLL_REQUEST_MS) }));
    if (maintenance?.status === 401) return "signed-out";
    if (maintenance?.data) onProgress?.(maintenance.data.running ?? null);
    let staging = false;
    if (attempt) {
      const backups = await get(api.GET("/api/v1/backups", { signal: AbortSignal.timeout(POLL_REQUEST_MS) }));
      if (backups?.status === 401) return "signed-out";
      const mine = backups?.data?.attempt?.id === attempt ? backups.data.attempt : null;
      if (mine?.state === "failed") throw new Error(mine.reason ?? i18n.t("backups.task.restore_failed"));
      staging = mine?.state === "staging";
    }
    if (staging) deadline = null;
    else start();
  }
}

/** Restarts the server and resolves once the new process answers. */
export function useRestart() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: async () => {
      const before = (await body(api.GET("/api/v1/status"))).started_ms;
      await body(api.POST("/api/v1/restart"));
      if ((await waitForRestart(before)) === "signed-out") window.location.reload();
    },
    onSuccess: () => void client.invalidateQueries(),
  });
}

/** A v4 UUID; `crypto.randomUUID` is missing on plain-HTTP LAN addresses. */
export function uuid(): string {
  const b = crypto.getRandomValues(new Uint8Array(16));
  b[6] = (b[6]! & 0x0f) | 0x40;
  b[8] = (b[8]! & 0x3f) | 0x80;
  const hex = Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

/**
 * Copies text that is still loading, such as a stored key. Safari refuses a clipboard write that starts after an
 * await, so the write starts now, inside the click, and the text fills it in when it arrives. Without
 * `ClipboardItem` (plain-HTTP LAN addresses, older browsers) it falls back to `copyText` once the text is in.
 */
export async function copyPending(text: Promise<string>): Promise<void> {
  if (navigator.clipboard?.write && typeof ClipboardItem !== "undefined") {
    const blob = text.then((t) => new Blob([t], { type: "text/plain" }));
    return navigator.clipboard.write([new ClipboardItem({ "text/plain": blob })]);
  }
  return copyText(await text);
}

/** Copies `text`; `navigator.clipboard` is missing on plain-HTTP LAN addresses. */
export async function copyText(text: string): Promise<void> {
  if (navigator.clipboard) return navigator.clipboard.writeText(text);
  const active = document.activeElement;
  const node = document.createElement("textarea");
  node.value = text;
  node.readOnly = true;
  node.style.cssText = "position:fixed;top:0;left:0;opacity:0;font-size:16px";
  // Keep the temporary control inside the modal's focus trap.
  (active?.closest('[role="dialog"]') ?? document.body).append(node);
  let copied = false;
  try {
    node.focus({ preventScroll: true });
    node.select();
    copied = document.execCommand("copy");
  } catch {
    copied = false;
  } finally {
    node.remove();
    if (active instanceof HTMLElement) active.focus({ preventScroll: true });
  }
  if (copied) return;
  window.prompt(i18n.t("common.copy.manual"), text);
  throw new Error(i18n.t("common.copy.blocked"));
}
