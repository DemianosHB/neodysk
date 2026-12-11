// The first-run wizard's helpers, pure so `npm test` can run them without a DOM (#582).
import type { ForkIndexer } from "./api/fork";
import type { Schemas } from "./api/client";
import type { Settings } from "./settings";

/** Where a first-run wizard was skipped; the redirect never asks again in this browser. */
export const SKIPPED_KEY = "setup.skipped";

/** The performance presets the wizard offers, best first. */
export const PRESETS = ["max_playback", "balanced", "low_resources"] as const;
export type Preset = (typeof PRESETS)[number];

export type ProviderForm = {
  name: string;
  hostname: string;
  username: string;
  password: string;
  port: number;
  tls: boolean;
  maxConnections: number;
};

export type IndexerForm = { name: string; url: string; apiKey: string };

/** Nothing configured yet: no provider and no profile, so the wizard has work to do. */
export function isFirstRun(settings: Settings): boolean {
  return settings.providers.length === 0 && settings.profiles.profiles.length === 0;
}

/** The empty provider form; a Usenet server listens on 563 with TLS. */
export function providerForm(): ProviderForm {
  return { name: "", hostname: "", username: "", password: "", port: 563, tls: true, maxConnections: 10 };
}

/** The first field the form still misses, or `null` when it can be saved. */
export function providerFormError(form: ProviderForm): keyof ProviderForm | null {
  if (form.name.trim() === "") return "name";
  if (form.hostname.trim() === "") return "hostname";
  if (form.username.trim() === "") return "username";
  if (form.password === "") return "password";
  if (!Number.isInteger(form.port) || form.port < 1 || form.port > 65_535) return "port";
  if (form.maxConnections < 1 || form.maxConnections > 100) return "maxConnections";
  return null;
}

/** The provider document the wizard adds; the defaults match the settings page. */
export function providerFromForm(form: ProviderForm, id: string): Schemas["Provider"] {
  return {
    backbone: null,
    enabled: true,
    hostname: form.hostname.trim(),
    id,
    max_connections: form.maxConnections,
    name: form.name.trim(),
    password: form.password,
    pipeline_depth: 4,
    port: form.port,
    priority: 0,
    profile: null,
    quota: null,
    tls: form.tls,
    username: form.username.trim(),
  };
}

/** The indexer entry the wizard appends, enabled and without extra tuning. */
export function indexerFromForm(form: IndexerForm): ForkIndexer {
  return {
    name: form.name.trim(),
    url: form.url.trim().replace(/\/+$/, ""),
    apiKey: form.apiKey.trim(),
    enabled: true,
  };
}

/** A new indexer may be left out, but not half-filled. */
export function indexerFormError(form: IndexerForm): boolean {
  const empty = form.name.trim() === "" && form.url === "" && form.apiKey === "";
  return !empty && (form.name.trim() === "" || form.url.trim() === "" || form.apiKey.trim() === "");
}

/** The addon manifest URLs a finished install can copy, one per profile. */
export function addonUrls(origin: string, settings: Settings): { name: string; url: string }[] {
  return settings.profiles.profiles.map((profile) => ({
    name: profile.name,
    url: `${origin}/adapters/addon/${profile.token}/manifest.json`,
  }));
}
