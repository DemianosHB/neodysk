/**
 * Where the server serves this app: `network.url_base` without its trailing slash, so empty at
 * the root and `/neodysk` in a subfolder. The server writes it into the page's
 * `neodysk-base` meta tag when it serves `index.html`; the dev server leaves the root.
 */
export const BASE_PATH = (document.querySelector<HTMLMetaElement>('meta[name="neodysk-base"]')?.content ?? "/").replace(/\/+$/, "");

/** A server path (starting with a slash) under the base: `/api/v1/status` becomes `/neodysk/api/v1/status`. */
export const withBase = (path: string): string => BASE_PATH + path;

/** The address browsers use to reach this app: the origin and the base, without a trailing slash. */
export const appOrigin = (): string => window.location.origin + BASE_PATH;

/** A built UI file's path from the `assets/` folder on, the same whatever the base is. */
export const entryName = (src: string): string => src.slice(Math.max(src.indexOf("assets/"), 0));
