// The first-run wizard's helpers, pure so `npm test` can run them without a DOM (#582).
import type { ForkIndexer, ProfileRules } from "./api/fork";
import type { Schemas } from "./api/client";
import type { Settings } from "./settings";

/** Where a first-run wizard was skipped; the redirect never asks again in this browser. */
export const SKIPPED_KEY = "setup.skipped";

/** The performance presets the wizard offers, best first. */
export const PRESETS = ["max_playback", "balanced", "low_resources"] as const;
export type Preset = (typeof PRESETS)[number];

export type ProviderForm = {
  /** The catalog profile, or `null` for a custom server. */
  profile: string | null;
  /** The catalog backbone; the server derives it from `profile` when that is set. */
  backbone: string | null;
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
  return {
    profile: null,
    backbone: null,
    name: "",
    hostname: "",
    username: "",
    password: "",
    port: 563,
    tls: true,
    maxConnections: 10,
  };
}

/**
 * A catalog pick fills the server the profile names (see the provider sheet); the custom
 * choice keeps the typed server but drops the profile and backbone.
 */
export function providerWithProfile(
  form: ProviderForm,
  profile: Schemas["CatalogProfile"] | null,
): ProviderForm {
  if (!profile) return { ...form, profile: null, backbone: null };
  const server = profile.servers[0];
  return {
    ...form,
    profile: profile.id,
    backbone: null,
    hostname: server?.hostname ?? "",
    port: server?.port ?? form.port,
    tls: true,
  };
}

/** Every field the form still misses, in the order the form shows them. */
export function providerFormErrors(form: ProviderForm): (keyof ProviderForm)[] {
  const missing: (keyof ProviderForm)[] = [];
  if (form.name.trim() === "") missing.push("name");
  if (form.hostname.trim() === "") missing.push("hostname");
  if (!Number.isInteger(form.port) || form.port < 1 || form.port > 65_535) missing.push("port");
  if (!Number.isInteger(form.maxConnections) || form.maxConnections < 1 || form.maxConnections > 1_000) {
    missing.push("maxConnections");
  }
  if (form.username.trim() === "") missing.push("username");
  if (form.password === "") missing.push("password");
  return missing;
}

/** The first field the form still misses, or `null` when it can be saved. */
export function providerFormError(form: ProviderForm): keyof ProviderForm | null {
  return providerFormErrors(form)[0] ?? null;
}

/** How the person will use the server, asked before the first step. */
export const USES = ["arr", "streaming", "both"] as const;
export type Use = (typeof USES)[number];
export type StepSlug = "provider" | "arr" | "client" | "library" | "indexer" | "performance" | "addon";

/** The wizard's steps for a use; a streaming-only install sees no Arr step. */
export function stepsFor(use: Use): StepSlug[] {
  const arr: StepSlug[] = use === "streaming" ? [] : ["arr", "client", "library"];
  const streaming: StepSlug[] = use === "arr" ? [] : ["indexer"];
  const addon: StepSlug[] = use === "arr" ? [] : ["addon"];
  return ["provider", ...arr, ...streaming, "performance", ...addon];
}

/** What became of a wizard step: only a saved one is `done`; `warning` was saved with a failed test. */
export type StepState = "open" | "done" | "warning" | "skipped";
export const openSteps = (count: number): StepState[] => Array<StepState>(count).fill("open");

export function withStep(steps: StepState[], index: number, state: StepState): StepState[] {
  return steps.map((old, at) => (at === index ? state : old));
}

/** "Do this later" on a step saved earlier keeps what was saved. */
export function skipStep(steps: StepState[], index: number): StepState[] {
  return steps[index] === "open" ? withStep(steps, index, "skipped") : steps;
}

/** Replaces the profile with this token, so a repeated save cannot add a second one. */
export function withProfile<P extends { token: string }>(profiles: P[], profile: P): P[] {
  return [...profiles.filter((saved) => saved.token !== profile.token), profile];
}

/** The provider document the wizard adds; the defaults match the settings page. */
export function providerFromForm(form: ProviderForm, id: string): Schemas["Provider"] {
  return {
    backbone: form.backbone,
    enabled: true,
    hostname: form.hostname.trim(),
    id,
    max_connections: form.maxConnections,
    name: form.name.trim(),
    password: form.password,
    pipeline_depth: 4,
    port: form.port,
    priority: 0,
    profile: form.profile,
    quota: null,
    expires_on: null,
    tls: form.tls,
    username: form.username.trim(),
  };
}

/**
 * The provider list with form's provider at `id`: replaces the entry a retried save already
 * stored, so a changed password after a lost response is not skipped.
 */
export function withProvider(
  providers: Schemas["Provider"][],
  id: string,
  provider: Schemas["Provider"],
): Schemas["Provider"][] {
  return providers.some((saved) => saved.id === id)
    ? providers.map((saved) => (saved.id === id ? provider : saved))
    : [...providers, provider];
}

/**
 * The indexer list with form's indexer: the same name and URL replaces the credentials of the
 * stored entry — keeping its proxy, timeouts and TLS setting — instead of being appended twice
 * by a retried save.
 */
export function withIndexer(
  indexers: ForkIndexer[],
  indexer: ForkIndexer,
  /** The entry this wizard stored before; a renamed one replaces it. */
  previous?: Pick<ForkIndexer, "name" | "url">,
): ForkIndexer[] {
  const find = (key: Pick<ForkIndexer, "name" | "url">) =>
    indexers.findIndex(
      (saved) => saved.name.trim() === key.name.trim() && saved.url.trim() === key.url.trim(),
    );
  let same = previous ? find(previous) : -1;
  if (same === -1) same = find(indexer);
  if (same === -1) return [...indexers, indexer];
  return indexers.map((saved, index) =>
    index === same
      ? { ...saved, name: indexer.name, url: indexer.url, apiKey: indexer.apiKey, enabled: indexer.enabled }
      : saved,
  );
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

/** The fields a new indexer still misses; "Do this later" leaves the step out instead. */
export function indexerFormErrors(form: IndexerForm): (keyof IndexerForm)[] {
  return (["name", "url", "apiKey"] as const).filter((field) => form[field].trim() === "");
}

/** The addon manifest URLs a finished install can copy, one per profile. */
export function addonUrls(origin: string, settings: Settings): { name: string; url: string }[] {
  return settings.profiles.profiles.map((profile) => ({
    name: profile.name,
    url: `${origin}/adapters/addon/${profile.token}/manifest.json`,
  }));
}

/** One search profile as the settings document stores it. */
export type SetupProfile = Settings["profiles"]["profiles"][number];

/** The overrides a preset owns; switching presets clears them, as the performance editor does. */
const OVERRIDE_KEYS = [
  "read_ahead_mb",
  "memory_cache_enabled",
  "memory_cache_mb",
  "meta_cache_mb",
  "disk_cache_enabled",
  "disk_cache_dir",
  "disk_cache_gb",
  "disk_cache_max_age_hours",
  "pin_cache_gb",
  "edge_cache_gb",
  "read_ahead_memory_mb",
  "read_ahead_hedges",
  "fuse_max_readahead_kb",
  "fuse_max_background",
] as const;

/**
 * The performance settings for a chosen preset: the overrides are cleared, so the preset is
 * what actually applies instead of a leftover `read_ahead_mb` from an earlier edit.
 */
export function performanceWithPreset(
  performance: Settings["performance"],
  preset: Preset,
): Settings["performance"] {
  const cleared = Object.fromEntries(OVERRIDE_KEYS.map((key) => [key, null]));
  return { ...performance, ...cleared, preset } as Settings["performance"];
}

/** A new profile token; `crypto.randomUUID` needs a secure context, a plain-HTTP LAN is none. */
export function newProfileToken(): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => b.toString(16).padStart(2, "0")).join("");
}

const noValues = () => ({ require: [], prefer: [], exclude: [] });

/** A new profile's rules: nothing required, preferred or left out. */
export const NO_RULES: ProfileRules = {
  resolution: noValues(),
  source: noValues(),
  hdr: noValues(),
  videoCodec: noValues(),
  audio: noValues(),
  group: noValues(),
  movieSize: { minMb: 0, maxMb: 0 },
  episodeSize: { minMb: 0, maxMb: 0 },
  sortOrder: [],
  patterns: [],
  minScore: null,
  maxPerResolution: 0,
};

/** The default search profile the wizard creates when the install has none. */
export function profileFromName(name: string, token: string): SetupProfile {
  return {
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
    queryFallbackMinResults: null,
    requireAddonConfiguration: false,
    streamNameTemplate: "",
    streamDescriptionTemplate: "",
    rules: NO_RULES,
  };
}
