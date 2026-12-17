// Node ESM needs file extensions and JSON import attributes; the UI sources use bundler-style imports.
// `import.meta.glob` is Vite-only, so it is stubbed for Node.
import { readFile } from "node:fs/promises";

export async function resolve(specifier, context, next) {
  // The build-time module from vite.config.ts: Node has no catalogs to measure, so only English ships.
  if (specifier === "virtual:language-coverage") return { url: "stub:language-coverage", shortCircuit: true };
  try {
    return await next(specifier, context);
  } catch (error) {
    if (specifier.startsWith("./") || specifier.startsWith("../")) {
      return next(specifier + ".ts", context);
    }
    throw error;
  }
}

export async function load(url, context, next) {
  if (url === "stub:language-coverage") {
    // de ships in full, fr sits below the picker threshold: the tests see exactly that split.
    const cov = (percent) => ({ total: 10, translated: Math.round(10 * percent), percent, missing: [] });
    return {
      format: "module",
      source: `export default { en: ${JSON.stringify(cov(100))}, de: ${JSON.stringify(cov(100))}, fr: ${JSON.stringify(cov(0.5))} };`,
      shortCircuit: true,
    };
  }
  if (url.endsWith(".json")) {
    return { format: "json", source: await readFile(new URL(url), "utf8"), shortCircuit: true };
  }
  const result = await next(url, context);
  if (url.endsWith("/src/i18n.ts")) {
    const source = String(result.source).replaceAll("import.meta.glob", "globalThis.__globStub");
    return { ...result, source };
  }
  return result;
}
