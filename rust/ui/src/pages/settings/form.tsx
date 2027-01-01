import { createContext, type Dispatch, type ReactNode, type SetStateAction, use } from "react";
import { useQuery } from "@tanstack/react-query";
import { api, body, type Schemas } from "../../api/client";
import type { useAuth } from "../../auth";
import type { PreviewRequest } from "../../library";
import type { Settings as Doc, useSaveSettings, useSettings } from "../../settings";
import type { BucketGate } from "../../par2-bucket";
import type { useBucketCheck } from "../par2-bucket";
import type { Category } from "./model";

/** The server status, read only by the categories that show it. */
export function useStatus(enabled: boolean) {
  return useQuery({ queryKey: ["status"], queryFn: () => body(api.GET("/api/v1/status")), enabled });
}

/** What every category form reads and writes: the draft, the saved document and the helpers around them. */
export interface SettingsForm {
  category: Category;
  draft: Doc;
  /** The document the server holds right now. */
  saved: Doc;
  view: NonNullable<ReturnType<typeof useSettings>["data"]>;
  locked: (path: string) => boolean;
  patch: <K extends keyof Doc>(key: K, value: Partial<Doc[K]>) => void;
  /** A setting's label. `tip.about` labels the tip button: "About library folders". */
  label: (text: string, path: string, tip?: { about: string; text: ReactNode }) => ReactNode;
  /** Whether the last save failed on this field, edited since or not. */
  rejected: (path: string) => boolean;
  /** The save error for a field, until that field or one in `also` changes. */
  invalid: (path: string, ...also: string[]) => string | undefined;
  /** `invalid()` for a field on this page: the server writes the message, so it is marked as English. */
  fieldError: (path: string, ...also: string[]) => ReactNode;
  /** Changes that convert library files go through a preview of the saved settings. */
  previewChange: (req: PreviewRequest) => void;
  address: URL;
  addressHint: ReactNode;
  /** Shared state for stored-secret fields: their page revision, explicit clears and running save. */
  secrets: { revision: string; cleared: Set<string>; saving: boolean };
  /** Remounts category inputs whose unfinished text is not in the draft when Discard is used. */
  discards: number;
  setUnfinished: Dispatch<SetStateAction<boolean>>;
  status: ReturnType<typeof useStatus>["data"];
  auth: ReturnType<typeof useAuth>;
  /** The hosts of the enabled indexers: always on the NZB-fetch allowlist, never typed by hand. */
  indexerHosts: string[];
  ssoSaved: boolean;
  proven: boolean | undefined;
  ssoEdited: boolean;
  passwordOff: boolean;
  passwordOffRefusal: string | undefined;
  oidc: (v: Partial<Schemas["Oidc"]>) => void;
  callback: string;
  save: ReturnType<typeof useSaveSettings>;
  reset: (doc: Doc) => void;
  setDraft: Dispatch<SetStateAction<Doc | null>>;
  submit: (event: React.FormEvent) => void;
  /** The repair bucket's save rules: what the draft needs before it may be saved. */
  bucket: BucketGate;
  bucketCheck: ReturnType<typeof useBucketCheck>;
  bucketTest: React.RefObject<HTMLButtonElement | null>;
  /** The page has unsaved changes. */
  dirty: boolean;
  /** A save runs, or ended without telling whether it was stored: what the server holds is not known. */
  unsettled: boolean;
}

const SettingsFormContext = createContext<SettingsForm | null>(null);

export function SettingsFormProvider({ value, children }: { value: SettingsForm; children: ReactNode }) {
  return <SettingsFormContext value={value}>{children}</SettingsFormContext>;
}

export function useSettingsForm(): SettingsForm {
  const form = use(SettingsFormContext);
  if (!form) throw new Error("useSettingsForm outside of the settings page");
  return form;
}
