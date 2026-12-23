import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, body, HttpError, type Schemas } from "./api/client";
import i18n from "./i18n";
import type { ForkDoc } from "./api/fork";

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

/** Saves the whole settings document; masked secrets sent back unchanged are kept. */
export function useSaveSettings() {
  return useSave((settings: Settings) => body(api.PUT("/api/v1/settings", { body: settings })));
}

/**
 * Saves a draft of the whole settings document that started from `revision`. The server refuses it with a 409
 * when the settings changed since, so a draft cannot undo what the page has not seen.
 */
export function useSaveDraft() {
  return useSave(({ settings, revision }: { settings: Settings; revision: string }) =>
    body(api.PATCH("/api/v1/settings", { body: { revision, changes: settings } })),
  );
}

function useSave<T>(send: (value: T) => Promise<Schemas["SettingsView"]>) {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (value: T) => send(value).then((v) => v as SettingsView),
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

/**
 * Polls until a new process answers. `before` is `started_ms` from before the request;
 * `attempt` is the id the restore or undo request returned. Uses only server values: the
 * browser clock is never compared with a server time.
 */
export async function waitForRestart(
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
