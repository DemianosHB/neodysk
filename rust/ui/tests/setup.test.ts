// The first-run wizard's helpers in `src/setup.ts` are pure, so Node runs them as they
// are: `npm test`.
import assert from "node:assert/strict";
import { test } from "node:test";
import * as s from "../src/setup.ts";

const settings = (providers: number, profiles: number) =>
  ({
    providers: Array.from({ length: providers }, () => ({})),
    profiles: { profiles: Array.from({ length: profiles }, () => ({ token: "t", name: "p" })) },
  }) as never;

test("a fresh install is first run until a provider or a profile exists", () => {
  assert.equal(s.isFirstRun(settings(0, 0)), true);
  assert.equal(s.isFirstRun(settings(1, 0)), false);
  assert.equal(s.isFirstRun(settings(0, 1)), false, "a restored profile also counts as set up");
});

test("the provider form starts with the Usenet defaults", () => {
  const form = s.providerForm();
  assert.equal(form.port, 563);
  assert.equal(form.tls, true);
  assert.equal(form.maxConnections, 10);
  assert.equal(s.providerFormError(form), "name");
});

test("the provider form names the first missing field", () => {
  const full = { ...s.providerForm(), name: "Main", hostname: "news.example.com", username: "u", password: "p" };
  assert.equal(s.providerFormError(full), null, "a filled form can be saved");
  assert.equal(s.providerFormError({ ...full, name: "  " }), "name");
  assert.equal(s.providerFormError({ ...full, hostname: "" }), "hostname");
  assert.equal(s.providerFormError({ ...full, username: "" }), "username");
  assert.equal(s.providerFormError({ ...full, password: "" }), "password");
  assert.equal(s.providerFormError({ ...full, port: 0 }), "port");
  assert.equal(s.providerFormError({ ...full, port: 65_536 }), "port");
  assert.equal(s.providerFormError({ ...full, maxConnections: 0 }), "maxConnections");
  assert.equal(s.providerFormError({ ...full, maxConnections: 1.5 }), "maxConnections");
  assert.equal(s.providerFormError({ ...full, maxConnections: 1_001 }), "maxConnections");
  assert.equal(
    s.providerFormError({ ...full, maxConnections: 200 }),
    null,
    "the provider editor offers the same upper bound",
  );
});

test("the wizard creates a search profile the settings document accepts", () => {
  const token = s.newProfileToken();
  assert.match(token, /^[0-9a-f]{16}$/, "a token without crypto.randomUUID");
  const profile = s.profileFromName("  Default ", token);
  assert.equal(profile.token, token);
  assert.equal(profile.name, "Default");
  assert.equal(profile.indexerNames.length, 0);
  assert.equal(profile.enabledAdapters, null);
  assert.equal(profile.qualitySort, "Off");
  assert.equal(profile.movieFallback, "Off");
  assert.equal(profile.tvFallback, "Off");
  assert.equal(profile.movieFallbackMinResults, 3);
  assert.equal(profile.tvFallbackMinResults, 3);
  assert.equal(profile.requireAddonConfiguration, false);
});

test("the saved provider carries what the settings page writes", () => {
  const form = {
    name: " Main ",
    hostname: " news.example.com ",
    username: " user ",
    password: "secret",
    port: 563,
    tls: false,
    maxConnections: 20,
  };
  const provider = s.providerFromForm(form, "3f2b");
  assert.equal(provider.id, "3f2b");
  assert.equal(provider.name, "Main", "whitespace is trimmed");
  assert.equal(provider.hostname, "news.example.com");
  assert.equal(provider.username, "user");
  assert.equal(provider.password, "secret");
  assert.equal(provider.port, 563);
  assert.equal(provider.tls, false);
  assert.equal(provider.max_connections, 20);
  assert.equal(provider.pipeline_depth, 4);
  assert.equal(provider.enabled, true);
});

test("the indexer entry is trimmed and enabled", () => {
  const full = { name: " Prowlarr ", url: "https://idx.example.com/api/", apiKey: " k " };
  const indexer = s.indexerFromForm(full);
  assert.equal(indexer.name, "Prowlarr");
  assert.equal(indexer.url, "https://idx.example.com/api", "a trailing slash is dropped");
  assert.equal(indexer.apiKey, "k");
  assert.equal(indexer.enabled, true);
});

test("the wizard follows the catalog for a profile and keeps a custom server", () => {
  const base = { ...s.providerForm(), hostname: "typed.example.com" };
  const picked = s.providerWithProfile(base, {
    id: "eweka",
    name: "Eweka",
    website: "https://eweka.nl",
    servers: [{ backbone: "eweka", hostname: "news.eweka.nl", port: 563 }],
  } as never);
  assert.equal(picked.profile, "eweka");
  assert.equal(picked.hostname, "news.eweka.nl");
  assert.equal(picked.port, 563);
  assert.equal(picked.tls, true);
  const custom = s.providerWithProfile(picked, null);
  assert.equal(custom.profile, null);
  assert.equal(custom.hostname, "news.eweka.nl", "the typed server survives the switch");
});

test("a retried save replaces instead of appending", () => {
  const form = { ...s.providerForm(), profile: "eweka", name: "Main", hostname: "news.eweka.nl", username: "u", password: "p" };
  const provider = s.providerFromForm(form, "id-1");
  assert.equal(provider.profile, "eweka", "the catalog profile is stored");
  assert.equal(s.withProvider([], "id-1", provider).length, 1);
  const changed = s.providerFromForm({ ...form, password: "new" }, "id-1");
  const replaced = s.withProvider([provider], "id-1", changed);
  assert.equal(replaced.length, 1, "the same id is not appended twice");
  assert.equal(replaced[0].password, "new", "a changed password is stored");

  const first = s.indexerFromForm({ name: "Prowlarr", url: "https://idx/api", apiKey: "k" });
  assert.equal(s.withIndexer([], first).length, 1);
  const tuned = { ...first, proxyUrl: "socks5://proxy:1080", timeoutSeconds: 30, skipTlsVerification: true };
  const second = s.indexerFromForm({ name: "Prowlarr", url: "https://idx/api", apiKey: "k2" });
  const indexers = s.withIndexer([tuned], second);
  assert.equal(indexers.length, 1, "the same name and URL is not appended twice");
  assert.equal(indexers[0].apiKey, "k2");
  assert.equal(indexers[0].proxyUrl, "socks5://proxy:1080", "the proxy survives the replace");
  assert.equal(indexers[0].timeoutSeconds, 30);
  assert.equal(indexers[0].skipTlsVerification, true);
  const other = s.indexerFromForm({ name: "Other", url: "https://idx2/api", apiKey: "k" });
  assert.equal(s.withIndexer([first], other).length, 2);
});

test("a wizard preset choice clears the overrides the performance editor clears", () => {
  const performance = {
    preset: "balanced",
    read_ahead_mb: 800,
    memory_cache_mb: 4096,
    meta_cache_mb: 128,
    disk_cache_dir: "/cache",
    fuse_max_background: 12,
  };
  const low = s.performanceWithPreset(performance as never, "low_resources");
  assert.equal(low.preset, "low_resources");
  assert.equal((low as Record<string, unknown>).read_ahead_mb, null);
  assert.equal((low as Record<string, unknown>).memory_cache_mb, null);
  assert.equal((low as Record<string, unknown>).meta_cache_mb, null);
  assert.equal((low as Record<string, unknown>).fuse_max_background, null);
  assert.equal(
    (low as Record<string, unknown>).disk_cache_dir,
    null,
    "the disk cache directory is an override too",
  );
});

test("the addon URL is the manifest of every profile", () => {
  const urls = s.addonUrls("http://host:3000", {
    profiles: { profiles: [{ token: "abc", name: "Movies" }] },
  } as never);
  assert.deepEqual(urls, [{ name: "Movies", url: "http://host:3000/adapters/addon/abc/manifest.json" }]);
  assert.deepEqual(s.addonUrls("http://host:3000", settings(0, 0)), []);
});

test("only a saved step turns done, and skipping never takes that back", () => {
  let steps = s.openSteps(4);
  steps = s.skipStep(steps, 0);
  assert.deepEqual(steps, ["skipped", "open", "open", "open"]);
  steps = s.withStep(steps, 0, "done");
  assert.equal(steps[0], "done", "going back and saving turns a skipped step done");
  steps = s.withStep(steps, 1, "warning");
  assert.equal(s.skipStep(steps, 0)[0], "done", "skip after Back keeps the saved step");
  assert.equal(s.skipStep(steps, 1)[1], "warning");
});

test("a submit names every missing field, the first one first", () => {
  assert.deepEqual(s.providerFormErrors(s.providerForm()), ["name", "hostname", "username", "password"]);
  assert.deepEqual(s.indexerFormErrors({ name: "", url: "", apiKey: "" }), ["name", "url", "apiKey"]);
  assert.deepEqual(s.indexerFormErrors({ name: "a", url: "u", apiKey: "k" }), []);
});

test("saving a step again replaces what this wizard stored", () => {
  const first = s.indexerFromForm({ name: "Old", url: "https://idx/api", apiKey: "k" });
  const renamed = s.indexerFromForm({ name: "New", url: "https://idx2/api", apiKey: "k" });
  assert.deepEqual(
    s.withIndexer([first], renamed, first).map((i) => i.name),
    ["New"],
  );
  const profile = s.profileFromName("Default", "t1");
  assert.equal(s.withProfile([profile], s.profileFromName("Other", "t1")).length, 1);
  assert.equal(s.withProfile([profile], s.profileFromName("Other", "t2")).length, 2);
});

test("each use has its steps, and streaming only sees no Arr step", () => {
  assert.deepEqual(s.stepsFor("streaming"), ["provider", "indexer", "performance", "addon"]);
  assert.deepEqual(s.stepsFor("arr"), ["provider", "arr", "client", "library", "performance"]);
  assert.equal(s.stepsFor("both").length, 7);
});
