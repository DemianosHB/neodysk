import createClient from "openapi-fetch";
import { BASE_PATH } from "../base";
import type { components, paths } from "./schema";

export type Schemas = components["schemas"];

export const api = createClient<paths>({ baseUrl: BASE_PATH });

export class HttpError extends Error {
  readonly status: number;
  /** The dotted setting path a validation error is about, like `mount.dir`. */
  readonly path?: string;
  /** The whole error body, for the few answers that carry more than a message. */
  readonly details?: unknown;
  /** The message is the server's, so English whatever the UI language. Errors the browser builds are translated. */
  readonly server: boolean;
  constructor(status: number, message: string, path?: string, details?: unknown, server = false) {
    super(message);
    // Explicit assignments, not parameter properties: Node's strip-only TypeScript mode
    // (what `npm test` runs) cannot erase those, and CI's Node has no transform flag.
    this.status = status;
    this.path = path;
    this.details = details;
    this.server = server;
  }
}

/** The response body, or an `HttpError` carrying the server's message. */
export async function body<T>(
  request: Promise<{ data?: T; error?: unknown; response: Response }>,
): Promise<T> {
  const { data, error, response } = await request;
  if (!response.ok) {
    const fail = error as { error?: string; path?: string | null } | undefined;
    throw new HttpError(response.status, fail?.error ?? response.statusText, fail?.path ?? undefined, error, true);
  }
  return data as T;
}

/** A 429 whose `Retry-After` says when sign-in opens again. */
export class Throttled extends HttpError {
  /** When the server refused (`at`) and when it takes sign-ins again (`until`), in Unix ms. */
  readonly at = Date.now();
  readonly until: number;
  constructor(message: string, seconds: number) {
    super(429, message);
    this.until = this.at + seconds * 1000;
  }
}

/** Seconds from a `Retry-After` header (seconds or an HTTP date); `null` when absent or bad. */
export function retryAfter(value: string | null): number | null {
  if (value === null || value.trim() === "") return null;
  const seconds = Number(value);
  if (Number.isFinite(seconds)) return Math.max(0, seconds);
  const date = Date.parse(value);
  return Number.isNaN(date) ? null : Math.max(0, (date - Date.now()) / 1000);
}

/** The sign-in, setup or second-factor answer; a 429 whose `Retry-After` is over one second
 * becomes `Throttled`, so the form can count the lockout down. A one-second wait is a busy
 * refusal or the last second of a lockout: the server's own message says which, so only a
 * longer lockout gets the countdown. */
export async function signInAnswer<T>(
  request: Promise<{ data?: T; error?: unknown; response: Response }>,
): Promise<T> {
  const result = await request;
  try {
    return await body(Promise.resolve(result));
  } catch (error) {
    const wait = retryAfter(result.response.headers.get("Retry-After"));
    if (error instanceof HttpError && error.status === 429 && wait !== null && wait > 1) {
      throw new Throttled(error.message, wait);
    }
    throw error;
  }
}
