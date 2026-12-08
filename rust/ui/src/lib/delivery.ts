import type { TFunction } from "i18next";

export function deliveryLabel(t: TFunction, delivery: string): string {
  if (delivery === "play") return t("common.delivery_play");
  return delivery === "webdav" ? "WebDAV" : "FUSE";
}
