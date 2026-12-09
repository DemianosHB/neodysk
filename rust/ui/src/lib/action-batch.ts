import type { Schemas } from "../api/client";

/** A bulk action on the files that need action. */
export type Action = Schemas["ActionNeededAction"];

/** What a run did. `unknown`: a request got no answer, so the server may have handled some of the unfinished ids. */
export type ActionResult = Schemas["ActionNeededResult"] & { unknown?: boolean };

/** The most ids one request may carry; a larger selection is sent in batches, in order. */
export const BATCH = 1000;

/** The message of a failure, whatever was thrown. */
export const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error));

/**
 * Sends `ids` a batch at a time through `send`. A failed batch stops the run; its ids and every later id come back
 * unfinished. `rejected` says whether a failure came from an answer the server gave before touching a file (a 4xx
 * answer). Any other failure, such as a lost answer or a gateway error, may have followed some writes, so its run
 * comes back `unknown`.
 */
export async function actOn(
  action: Action,
  ids: string[],
  send: (action: Action, ids: string[]) => Promise<ActionResult>,
  rejected: (error: unknown) => boolean,
): Promise<ActionResult> {
  const all: ActionResult = { applied: 0, skipped: [], unfinished: [], error: null };
  for (let at = 0; at < ids.length; at += BATCH) {
    let result: ActionResult;
    try {
      result = await send(action, ids.slice(at, at + BATCH));
    } catch (error) {
      return { ...all, unfinished: ids.slice(at), error: errorText(error), unknown: !rejected(error) };
    }
    all.applied += result.applied;
    for (const skip of result.skipped) {
      const same = all.skipped.find((s) => s.reason === skip.reason);
      if (same) same.files += skip.files;
      else all.skipped.push({ ...skip });
    }
    if (result.error) return { ...all, unfinished: [...result.unfinished, ...ids.slice(at + BATCH)], error: result.error };
  }
  return all;
}
