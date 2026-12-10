// Node ESM needs file extensions and JSON import attributes; the UI sources use bundler-style imports.
// `import.meta.glob` is Vite-only, so it is stubbed for Node.
import { readFile } from "node:fs/promises";

export async function resolve(specifier, context, next) {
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
