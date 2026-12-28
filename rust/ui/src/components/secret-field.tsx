import { type ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Copy, Eye, EyeOff, KeyRound } from "lucide-react";
import { toast } from "sonner";
import { cn } from "@/lib/utils";
import { api, body, HttpError } from "../api/client";
import { copyPending, copyText, MASK, notAPassword } from "../settings";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Field, IconButton, InfoTip, Locked } from "../ui";

export function randomKey(): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
}

/** The placeholder of a stored secret. Dots read the same in every language. */
export const MASK_DOTS = "••••••••";

/** A stored secret shows as hidden; typing replaces it, emptying the edit keeps it, and keys can be revealed or generated. */
export function SecretField({
  id,
  label,
  value,
  saved,
  revision = "",
  cleared: clearedProp,
  saving = false,
  locked,
  readOnly,
  copyLabel,
  generate,
  reveal,
  clear,
  noAutofill,
  hint,
  tip,
  error,
  action,
  onChange,
}: {
  id: string;
  label: string;
  value: string;
  /** The saved value. When supplied, an emptied edit goes back to a stored mask unless Clear was used. */
  saved?: string;
  /** The revision of the settings on the page, so a slow key read cannot show an older key. */
  revision?: string;
  /** IDs whose Clear button removed the stored value. Kept with the draft by the settings page. */
  cleared?: Set<string>;
  /** A running save makes the input read-only rather than disabled, so it keeps focus. */
  saving?: boolean;
  locked: boolean;
  /** The label of the Copy button: "Copy API key". */
  copyLabel: string;
  /** Shown and copied only; `action` changes it. */
  readOnly?: boolean;
  generate?: boolean;
  /** Settings path of a key the server may reveal, and the labels of its reveal/hide button. */
  reveal?: {
    path: "sab.api_key" | "sab.unread_api_key" | "auth.api_key" | "webdav.download_key" | "imports.strm_key" | `watchlists.${string}.hook_token`;
    label: string;
    hide?: string;
  };
  /** The label of the button that explicitly removes a stored secret. */
  clear?: string;
  /** Not a sign-in password, so password managers stay away. */
  noAutofill?: boolean;
  hint?: ReactNode;
  /** `about` labels the tip button: "About STRM key". */
  tip?: { about: string; text: string };
  error?: ReactNode;
  action?: ReactNode;
  onChange: (value: string) => void;
}) {
  const { t } = useTranslation();
  const [shown, setShown] = useState(false);
  const [revealed, setRevealed] = useState<string>();
  const [failed, setFailed] = useState<ReactNode>();
  const input = useRef<HTMLInputElement>(null);
  const localCleared = useRef(new Set<string>());
  const cleared = clearedProp ?? localCleared.current;
  const stored = value === MASK;
  const plain = stored ? revealed : value;
  const visible = stored ? !!revealed : shown;
  // A plain password is a short control; keys with buttons need the full width.
  const short = !generate && !reveal && !clear && !action;
  const loadKey = async (): Promise<string> => {
    if (!reveal) throw new Error(t("settings.secret.cannot_reveal"));
    const { value: key } = await body(api.GET("/api/v1/settings/keys/{name}", { params: { path: { name: reveal.path } } }));
    // The key was removed elsewhere since this page read the settings.
    if (!key) throw new Error(t("settings.secret.gone"));
    return key;
  };
  // The server's reason, or the browser's when the request failed, is English; this page's own messages are not.
  const reason = (e: unknown): ReactNode =>
    e instanceof HttpError || e instanceof TypeError ? (
      <span lang="en">{e.message}</span>
    ) : e instanceof Error ? (
      e.message
    ) : (
      t("settings.secret.reveal_failed")
    );

  // Any change to the settings, here or elsewhere, may have replaced the key on the server.
  const latestRevision = useRef(revision);
  // Counts new values, so a read of the stored key that is still running is dropped.
  const replaced = useRef(0);
  const reveals = useRef(0);
  const hide = () => {
    setRevealed(undefined);
    setFailed(undefined);
  };
  useLayoutEffect(() => {
    latestRevision.current = revision;
    hide();
  }, [revision]);
  const replace = (key: string) => {
    replaced.current++;
    if (stored) cleared.delete(id);
    hide();
    onChange(key);
  };
  /** The stored key; nothing when it did not load or when the field changed while it loaded. */
  const load = async (): Promise<string | undefined> => {
    const started = replaced.current;
    setFailed(undefined);
    for (;;) {
      const read = latestRevision.current;
      const answer = await loadKey().then(
        (key) => ({ key, why: undefined }),
        (e: unknown) => ({ key: undefined, why: reason(e) }),
      );
      if (started !== replaced.current) return undefined;
      // The settings moved while the read ran. Read the key at the new revision instead.
      if (read !== latestRevision.current) continue;
      setFailed(answer.why);
      return answer.key;
    }
  };
  // Only the last reveal click may show its answer; Hide and replacement invalidate it too.
  const toggle = () => {
    if (!stored || visible) {
      hide();
      setShown(!visible);
      return;
    }
    const click = ++reveals.current;
    void load().then((key) => {
      if (key && click === reveals.current) setRevealed(key);
    });
  };
  // A stored key copies without a Reveal first. Copy fetches it but leaves it masked; only Reveal shows it. The
  // clipboard write starts inside the click (copyPending), so Safari accepts it.
  const copy = () => {
    let missing = false;
    const pending = async () => {
      const key = await load();
      missing = !key;
      if (!key) throw new Error("no key");
      return key;
    };
    void (plain ? copyText(plain) : copyPending(pending()))
      .then(() => toast.success(t("common.copied")))
      // Without a key there is nothing to say here: the field shows why, or holds a new one.
      .catch((e: Error) => missing || toast.error(e.message));
  };
  return (
    <Field
      id={id}
      layout={short ? "row" : undefined}
      label={
        <>
          {label}
          {tip && <InfoTip label={tip.about}>{tip.text}</InfoTip>}
          <Locked locked={locked} />
        </>
      }
      hint={
        generate && saved === MASK && !stored && value ? (
          <>
            <span className="text-foreground block">{t("settings.secret.replaces")}</span>
            {hint}
          </>
        ) : (
          hint
        )
      }
      error={
        failed ? (
          <>
            {error}
            {/* Focus stays on the button that failed, so the reason is announced. */}
            <span role="alert" className="block">
              {failed}
            </span>
          </>
        ) : (
          error
        )
      }
    >
      <div className="flex flex-wrap gap-2">
        <Input
          ref={input}
          id={id}
          type={visible ? "text" : "password"}
          className={cn("flex-1 font-mono", !short && "min-w-64")}
          {...(reveal || noAutofill ? notAPassword : { autoComplete: "new-password" })}
          disabled={locked || readOnly}
          // Not disabled, which would take the focus away while a save runs.
          readOnly={saving}
          placeholder={stored ? MASK_DOTS : t("settings.secret.not_set")}
          value={stored ? (revealed ?? "") : value}
          onChange={(e) => {
            // A new value starts hidden, unless the stored one it replaces was revealed.
            if (stored || !value) setShown(stored && visible);
            const emptied = e.target.value === "";
            const next = emptied
              ? saved === undefined
                ? stored
                  ? MASK
                  : ""
                : saved === MASK && (stored || !cleared.has(id))
                  ? MASK
                  : ""
              : e.target.value;
            replace(next);
          }}
        />
        {reveal && value && (
          <IconButton
            variant="outline"
            size="icon"
            label={visible ? (reveal.hide ?? reveal.label) : reveal.label}
            onClick={toggle}
          >
            {visible ? <EyeOff /> : <Eye />}
          </IconButton>
        )}
        {(plain || (reveal && stored)) && (
          <IconButton variant="outline" size="icon" label={copyLabel} onClick={copy}>
            <Copy />
          </IconButton>
        )}
        {generate && !locked && (
          <Button
            type="button"
            variant="outline"
            disabled={saving}
            onClick={() => {
              replace(randomKey());
              setShown(true);
            }}
          >
            <KeyRound />
            {t("settings.secret.generate")}
          </Button>
        )}
        {clear && stored && !locked && (
          <Button
            type="button"
            variant="outline"
            disabled={saving}
            onClick={() => {
              replace("");
              cleared.add(id);
              // This button goes away with the stored value.
              input.current?.focus();
            }}
          >
            {clear}
          </Button>
        )}
        {!locked && action}
      </div>
    </Field>
  );
}

/** A value to paste elsewhere: shown read-only with a Copy button, beside its label, or below it when `long`. */
export function CopyField({
  id,
  label,
  copyLabel,
  value,
  placeholder,
  long,
  hint,
}: {
  id: string;
  label: string;
  /** The label of the Copy button: "Copy host". */
  copyLabel: string;
  value: string;
  placeholder?: string;
  long?: boolean;
  hint?: ReactNode;
}) {
  const { t } = useTranslation();
  return (
    <Field id={id} layout={long ? undefined : "row"} label={label} hint={hint}>
      <div className="flex gap-2">
        <Input id={id} readOnly className="font-mono" placeholder={placeholder} value={value} />
        {value && (
          <IconButton
            variant="outline"
            size="icon"
            label={copyLabel}
            onClick={() =>
              void copyText(value)
                .then(() => toast.success(t("common.copied")))
                .catch((e: Error) => toast.error(e.message))
            }
          >
            <Copy />
          </IconButton>
        )}
      </div>
    </Field>
  );
}

/** A value to set elsewhere that nobody copies: plain text beside its label, so it does not look editable. */
export function TextRow({ label, value, hint }: { label: string; value: string; hint?: ReactNode }) {
  return (
    <Field layout="row" label={label} hint={hint}>
      <p className="md:pt-1.5">{value}</p>
    </Field>
  );
}

/** A setting that changes library files: saved through a preview, not the Save button. */
export function PreviewedInput({
  id,
  saved,
  locked,
  placeholder,
  onPreview,
}: {
  id: string;
  saved: string;
  locked: boolean;
  placeholder?: string;
  onPreview: (value: string) => void;
}) {
  const { t } = useTranslation();
  const [value, setValue] = useState(saved);
  useEffect(() => setValue(saved), [saved]);
  return (
    <div className="flex gap-2">
      <Input
        id={id}
        className="font-mono"
        placeholder={placeholder}
        disabled={locked}
        value={value}
        onChange={(e) => setValue(e.target.value)}
      />
      {value.trim() !== saved && (
        <Button type="button" variant="outline" onClick={() => onPreview(value.trim())}>
          {t("settings.preview_change")}
        </Button>
      )}
    </div>
  );
}
