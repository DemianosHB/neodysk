// `deliveryLabel` names the transport a read came through, so a play URL never shows up as a WebDAV read.
import assert from "node:assert/strict";
import { test } from "node:test";
import type { TFunction } from "i18next";
import { deliveryLabel } from "../src/lib/delivery.ts";

const t = ((key: string) => key) as unknown as TFunction;

test("A read's delivery: play is its own label, not WebDAV", () => {
  const table: [string, string][] = [
    [deliveryLabel(t, "play"), "common.delivery_play"],
    [deliveryLabel(t, "webdav"), "WebDAV"],
    [deliveryLabel(t, "fuse"), "FUSE"],
  ];
  for (const [got, want] of table) assert.equal(got, want);
});
