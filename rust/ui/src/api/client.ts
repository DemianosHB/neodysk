import createClient from "openapi-fetch";
import { BASE_PATH } from "../base";
import type { components, paths } from "./schema";

export type Schemas = components["schemas"];

export const api = createClient<paths>({ baseUrl: BASE_PATH });

export class HttpError extends Error {
  constructor(
    readonly status: number,
    message: string,
    /** The dotted setting path a validation error is about, like `mount.dir`. */
    readonly path?: string,
    /** The whole error body, for the few answers that carry more than a message. */
    readonly details?: unknown,
    /** The message is the server's, so English whatever the UI language. Errors the browser builds are translated. */
    readonly server = false,
  ) {
    super(message);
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
