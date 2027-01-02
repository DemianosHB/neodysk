// The preview of a profile's stream label templates (#1382). It renders like
// crates/search/src/labels.rs, which does the real work. Pure, so `npm test` runs it under Node.

export const PLACEHOLDERS = ["indexer", "resolution", "quality", "size", "age", "group", "hdr", "codec", "audio", "languages", "state", "score", "release"] as const;

/** The values of an invented release. */
export const SAMPLE: Record<(typeof PLACEHOLDERS)[number], string> = {
  indexer: "Indexer",
  resolution: "2160p",
  quality: "4K WEB-DL",
  size: "18.5 GB",
  age: "3d",
  group: "GRP",
  hdr: "Dolby Vision",
  codec: "HEVC",
  audio: "Atmos",
  languages: "de, en",
  state: "✅ Verified",
  score: "15",
  release: "Example.Title.2024.2160p.WEB-DL.DV.HEVC.Atmos-GRP",
};

/** A `{word}` is a placeholder, any other brace is text; a line whose placeholders are all empty is left out. */
export function renderTemplate(template: string, values: Record<string, string>): string {
  return template
    .split(/\r?\n/)
    .flatMap((line) => {
      const names = line.match(/\{[A-Za-z0-9_]+\}/g) ?? [];
      const out = line.replace(/\{([A-Za-z0-9_]+)\}/g, (_, name: string) => values[name] ?? "");
      return names.length === 0 || names.some((n) => values[n.slice(1, -1)]) ? [out] : [];
    })
    .join("\n");
}
