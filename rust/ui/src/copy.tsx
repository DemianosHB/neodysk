import { toast } from "sonner";
import i18n from "./i18n";
import { copyText } from "./settings";
import { Input } from "@/components/ui/input";

/**
 * Copies `text` and says how it went. A refused copy shows the text, selected on focus, so it can still be copied
 * by hand. Not for stored secrets: `SecretField` keeps those masked.
 */
export function copyWithToast(text: string, done: string = i18n.t("common.copied")): Promise<void> {
  return copyText(text).then(
    () => void toast.success(done),
    (error: unknown) =>
      void toast.error(i18n.t("common.copy.failed"), {
        duration: 60_000,
        closeButton: true,
        description: (
          <>
            {error instanceof Error && <span className="block">{error.message}</span>}
            <Input
              readOnly
              className="mt-1 font-mono"
              aria-label={i18n.t("common.copy.field")}
              value={text}
              onFocus={(e) => e.currentTarget.select()}
            />
          </>
        ),
      }),
  );
}
