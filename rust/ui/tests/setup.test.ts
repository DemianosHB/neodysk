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
  assert.equal(s.providerFormError({ ...full, maxConnections: 101 }), "maxConnections");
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

test("the indexer step accepts nothing filled in, and nothing half filled in", () => {
  const empty = { name: "", url: "", apiKey: "" };
  assert.equal(s.indexerFormError(empty), false, "all three empty skips the step");
  assert.equal(s.indexerFormError({ ...empty, name: "Prowlarr" }), true);
  const full = { name: " Prowlarr ", url: "https://idx.example.com/api/", apiKey: " k " };
  assert.equal(s.indexerFormError(full), false);
  const indexer = s.indexerFromForm(full);
  assert.equal(indexer.name, "Prowlarr");
  assert.equal(indexer.url, "https://idx.example.com/api", "a trailing slash is dropped");
  assert.equal(indexer.apiKey, "k");
  assert.equal(indexer.enabled, true);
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
