import { type ComponentProps, type ReactNode, type Ref, useEffect, useId, useRef, useState, createContext, useContext } from "react";
import { Trans, useTranslation } from "react-i18next";
import type { UseQueryResult } from "@tanstack/react-query";
import { useLocation } from "react-router";
import { ChevronLeft, ChevronRight, CircleAlert, Ellipsis, Info, Loader2, Plus, RefreshCw, RotateCcw, Trash2, TriangleAlert } from "lucide-react";
import { RadioGroup } from "radix-ui";
import { cn } from "@/lib/utils";
import { FieldContext } from "@/lib/field";
import { Alert, AlertDescription } from "@/components/ui/alert";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Sheet, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetTitle } from "@/components/ui/sheet";
import { Skeleton } from "@/components/ui/skeleton";
import { Switch } from "@/components/ui/switch";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { HttpError, type Schemas } from "./api/client";
import { useConnection, useExpectedRestart, useOnline } from "./connection";
import { lastTime } from "./format";
import type { MessageKey } from "./i18n";
import { useSettings } from "./settings";

/** Sets the browser title, most specific part first, and restores the previous one on unmount. */
export function useTitle(...parts: (string | undefined)[]) {
  const title = [...parts.filter(Boolean), "neodysk"].join(" | ");
  useEffect(() => {
    const previous = document.title;
    document.title = title;
    return () => {
      document.title = previous;
    };
  }, [title]);
}

/** `tab` overrides the browser title parts, which default to the page title. */
export function PageHeader({
  title,
  description,
  tab,
  children,
}: {
  title: string;
  description?: ReactNode;
  tab?: (string | undefined)[];
  children?: ReactNode;
}) {
  useTitle(...(tab ?? [title]));
  return (
    <header className="mb-6 flex flex-wrap items-end justify-between gap-3">
      <div className="min-w-0">
        <h1 className="text-xl font-medium tracking-tight break-words">{title}</h1>
        {description && <p className="text-muted-foreground mt-1 text-pretty break-words">{description}</p>}
      </div>
      {children && <div className="flex max-w-full min-w-0 flex-wrap items-center gap-2">{children}</div>}
    </header>
  );
}

export function Loading() {
  return (
    <div className="space-y-2" aria-busy="true">
      <Skeleton className="h-9 w-full" />
      <Skeleton className="h-9 w-full" />
      <Skeleton className="h-9 w-2/3" />
    </div>
  );
}

export function Failure({ error, className }: { error: Error; className?: string }) {
  return (
    <Alert variant="destructive" className={className}>
      <CircleAlert />
      {/* Server messages are English whatever the UI language; messages built in the browser are translated. */}
      <AlertDescription lang={error instanceof HttpError && error.server ? "en" : undefined} className="break-words">
        {error.message}
      </AlertDescription>
    </Alert>
  );
}

/**
 * The `ref` cleanup of a retry button that can go away while it has the focus. React calls it on unmount; one animation
 * frame later the browser has moved focus to `body`, and then it moves to the page. If another element has focus, or
 * the page has no `#main`, it does nothing. Both retry buttons guard their handlers against a second click while their
 * own request runs; separate buttons still join a query's request that is already running (`cancelRefetch: false`).
 */
export const keepFocus = (button: HTMLElement | null) => () => {
  if (button !== document.activeElement) return;
  requestAnimationFrame(() => {
    if (document.activeElement === document.body) document.getElementById("main")?.focus({ preventScroll: true });
  });
};

/**
 * `query` with its last error kept while it tries again. A query without data drops the error then and is as pending as
 * on the first try, which would put a placeholder back where the error and its "Try again" were.
 */
export function useKeptError<T>(query: UseQueryResult<T>): UseQueryResult<T> {
  const [last, setLast] = useState<Error | null>(null);
  if (query.error && query.error !== last) setLast(query.error);
  if (query.data !== undefined || query.error || !query.isFetched || !last) return query;
  return { ...query, error: last } as unknown as UseQueryResult<T>;
}

/** One read, or several that fill the same place and share one notice. */
type Reads = UseQueryResult<unknown> | UseQueryResult<unknown>[];
const each = (reads: Reads) => (Array.isArray(reads) ? reads : [reads]);

/** "Try again" for reads that failed. It keeps the focus while they run, and hands it on when it goes away. */
export function TryAgain({ query, size = "xs" }: { query: Reads; size?: "xs" | "sm" }) {
  const { t } = useTranslation();
  // Since the click, not while anything loads: a read that asks every few seconds would make the button flicker.
  const [trying, setTrying] = useState(false);
  return (
    <Button
      ref={keepFocus}
      type="button"
      size={size}
      variant="outline"
      aria-disabled={trying || undefined}
      className="aria-disabled:opacity-50"
      onClick={() => {
        if (trying) return;
        setTrying(true);
        // Not one that never ran, because nothing needs it. One that runs already is joined.
        const wanted = each(query).filter((read) => read.isFetched);
        void Promise.all(wanted.map((read) => read.refetch({ cancelRefetch: false }))).then(() => setTrying(false));
      }}
    >
      {trying ? <Loader2 className="animate-spin" /> : <RefreshCw />} {t("common.try_again")}
    </Button>
  );
}

type ReadProps = {
  /** Reads that fill the same place go together: the notice then has the oldest time, every reason, and one retry for all of them. */
  query: Reads;
  /** The first read of a sheet or a dialog, which covers the notice of the page: it also speaks while the server is away. */
  modal?: boolean;
  className?: string;
};

/**
 * Whether `ReadFailure` has something to say. A section that hides while it has nothing to show stays then: "nothing"
 * may be an old answer.
 */
export function useReadFailed(query: Reads, modal = false) {
  const { state } = useConnection();
  // The restart that this tab started says so itself.
  const restarting = useExpectedRestart();
  return each(query).some(({ data, error }) => {
    if (data === undefined) return error !== null;
    return !restarting && (state === "lost" ? modal : error !== null);
  });
}

/** For reads that failed: the error where there is no data, or `NotRefreshed` above the data they keep. */
export function ReadFailure({ query, modal, className }: ReadProps) {
  const missing = new Map(each(query).flatMap(({ data, error }) => (data === undefined && error ? [[error.message, error]] : [])));
  return (
    <>
      {[...missing].map(([message, error]) => (
        <Failure key={message} error={error} className={className} />
      ))}
      <NotRefreshed query={query} modal={modal} className={className} />
    </>
  );
}

/**
 * Above data that a refresh could not renew: since when it is old, why, and another try. The data stays. Renders nothing
 * while the data is current, and nothing while the whole server is away, which `ConnectionNotice` says once for the page.
 * Put it before anything that depends on the data, such as an empty state.
 */
export function NotRefreshed({ query, modal, className }: ReadProps) {
  const lost = useConnection().state === "lost";
  const online = useOnline();
  const kept = each(query).filter(({ data }) => data !== undefined);
  const failed = useReadFailed(kept, modal);
  if (!failed) return null;
  const old = lost ? kept : kept.filter((read) => read.error);
  const errors = old.flatMap(({ error }) => error ?? []);
  // Server messages are English whatever the UI language; messages built in the browser are translated.
  const english = errors.every((error) => error instanceof HttpError && error.server);
  return (
    <div role="status" className={cn("flex flex-wrap items-center gap-x-3 gap-y-1 text-xs", className)}>
      <p className="flex min-w-0 items-start gap-1.5">
        <TriangleAlert className="text-warning-text mt-px size-3.5 shrink-0" aria-hidden />
        <span className="min-w-0 wrap-anywhere">
          <Trans
            i18nKey={!lost ? "common.not_refreshed" : online ? "common.not_refreshed_away" : "common.not_refreshed_offline"}
            values={{
              time: lastTime(Math.min(...old.map((read) => read.dataUpdatedAt))),
              // Separate details, joined as everywhere else (DESIGN.md › Copywriting).
              error: [...new Set(errors.map((error) => error.message))].join(" · "),
            }}
            components={{
              since: <span className="font-medium" />,
              reason: <span className="text-muted-foreground" lang={!lost && english ? "en" : undefined} />,
            }}
          />
        </span>
      </p>
      <TryAgain query={query} />
    </div>
  );
}

export function Empty({ title, action, children }: { title: string; action?: ReactNode; children?: ReactNode }) {
  return (
    <div className="rounded-lg border border-dashed px-6 py-16 text-center">
      <p className="font-medium">{title}</p>
      {children && <p className="text-muted-foreground mt-1">{children}</p>}
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}

/** A settings category: title, description and header actions above its fields. */
export function SettingsSection({
  title,
  description,
  actions,
  className,
  children,
}: {
  title: string;
  description: ReactNode;
  actions?: ReactNode;
  className?: string;
  children: ReactNode;
}) {
  return (
    <section className={cn("max-w-3xl", className)}>
      <header className="mb-6 flex flex-wrap items-end justify-between gap-3 border-b pb-5">
        <div className="min-w-0">
          <h2 data-slot="section-title" tabIndex={-1} className="text-lg font-medium tracking-tight">
            {title}
          </h2>
          <p className="text-muted-foreground mt-1 text-pretty">{description}</p>
        </div>
        {actions && <div className="flex flex-wrap gap-2">{actions}</div>}
      </header>
      <div className="space-y-6">{children}</div>
    </section>
  );
}

/**
 * A label, its control, and an optional error and hint, both linked to the control.
 * `horizontal` puts the label and hint beside the control from `sm`; `row` puts a short control in a right-hand
 * column from `md`, for settings panels.
 */
export function Field({
  id,
  label,
  aside,
  hint,
  error,
  layout,
  className,
  children,
}: {
  id?: string;
  label: ReactNode;
  /** Shown after the label but outside it, so an `InfoTip` button does not become part of the control's name. */
  aside?: ReactNode;
  hint?: ReactNode;
  error?: ReactNode;
  layout?: "horizontal" | "row";
  className?: string;
  children: ReactNode;
}) {
  const auto = useId();
  const base = id ?? auto;
  const describedBy = [error && `${base}-error`, hint && `${base}-hint`].filter(Boolean).join(" ") || undefined;
  const control = (
    <FieldContext value={{ "aria-describedby": describedBy, "aria-invalid": error ? true : undefined }}>{children}</FieldContext>
  );
  const errorText = error && (
    <p id={`${base}-error`} className="text-destructive text-xs">
      {error}
    </p>
  );
  const hintText = hint && (
    <p id={`${base}-hint`} className="text-muted-foreground text-xs">
      {hint}
    </p>
  );
  const labelText = <FieldLabel id={id} label={label} aside={aside} />;
  if (layout)
    return (
      <div
        className={cn(
          "grid gap-1.5",
          layout === "row" ? "md:grid-cols-[minmax(0,1fr)_40%] md:gap-x-6" : "sm:grid-cols-[1fr_2fr] sm:gap-x-4",
          className,
        )}
      >
        <div className={cn("space-y-1", layout === "row" ? "md:pt-1.5" : "sm:pt-1.5")}>
          {labelText}
          {hintText}
        </div>
        <div className="min-w-0 space-y-1.5">
          {control}
          {errorText}
        </div>
      </div>
    );
  return (
    <div className={cn("space-y-1.5", className)}>
      {labelText}
      {control}
      {errorText}
      {hintText}
    </div>
  );
}

/** Keyed by control id: the reset of each field in an "Advanced settings" section that is not at its default. */
export type AdvancedResets = Record<string, (() => void) | undefined>;
const AdvancedReset = createContext<AdvancedResets>({});

function FieldLabel({ id, label, aside }: { id?: string; label: ReactNode; aside?: ReactNode }) {
  const { t } = useTranslation();
  const reset = useContext(AdvancedReset)[id ?? ""];
  // The label names a reset button and a second control of the setting.
  const labelId = id && `${id}-label`;
  if (!aside && !reset) return <Label id={labelId} htmlFor={id}>{label}</Label>;
  return (
    <div className="flex items-center gap-2">
      <Label id={labelId} htmlFor={id} className="min-w-0 has-[>.w-full]:flex-1">
        {label}
      </Label>
      {aside}
      {id && reset && (
        <IconButton
          id={`${id}-reset`}
          label={t("common.reset_default")}
          aria-labelledby={`${id}-reset ${id}-label`}
          size="icon-xs"
          onClick={() => {
            reset();
            // The button goes away with the override, so the focus moves to the control.
            requestAnimationFrame(() => {
              const control = document.getElementById(id);
              (control?.querySelector<HTMLElement>('[role="slider"]') ?? control)?.focus();
            });
          }}
        >
          <RotateCcw />
        </IconButton>
      )}
    </div>
  );
}

/** The visible reason a setting is disabled: an environment variable sets it. */
export function Locked({ locked }: { locked: boolean }) {
  const { t } = useTranslation();
  return locked ? (
    // The only badge with a sentence in it, so its text wraps before it covers what is beside the label.
    <Badge variant="outline" className="text-muted-foreground ml-1 h-auto min-h-5 shrink whitespace-normal">
      {t("common.set_by_environment")}
    </Badge>
  ) : null;
}

/** Asks "Discard changes?" before throwing edits away. */
export function DiscardDialog({
  open,
  description,
  onKeep,
  onDiscard,
}: {
  open: boolean;
  /** Defaults to "Your unsaved changes will be lost." */
  description?: ReactNode;
  onKeep: () => void;
  onDiscard: () => void;
}) {
  const { t } = useTranslation();
  return (
    <AlertDialog open={open} onOpenChange={(next) => !next && onKeep()}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{t("common.discard.title")}</AlertDialogTitle>
          <AlertDialogDescription>{description ?? t("common.discard.description")}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("common.discard.keep")}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" onClick={onDiscard}>
            {t("common.discard.confirm")}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

/** Routes every way of closing an editor through one check that asks before dropping edits. */
export function useDiscardGuard(dirty: boolean, onClose: () => void) {
  const [asking, setAsking] = useState(false);
  return {
    requestClose: () => (dirty ? setAsking(true) : onClose()),
    dialog: (
      <DiscardDialog
        open={asking}
        onKeep={() => setAsking(false)}
        onDiscard={() => {
          setAsking(false);
          onClose();
        }}
      />
    ),
  };
}

/** A right-side sheet holding one form, with Cancel and the submit button in a sticky footer. */
export function EditorSheet({
  open,
  title,
  description,
  dirty,
  saving,
  error,
  notice,
  submit,
  readOnly,
  busy,
  locked,
  onSubmit,
  onClose,
  children,
}: {
  open: boolean;
  title: string;
  description?: ReactNode;
  dirty: boolean;
  saving: boolean;
  error?: Error | null;
  /** Shown above the footer like `error`, for problems that come with their own action. */
  notice?: ReactNode;
  submit: string;
  /** Shows the form without a submit button, for values set by the environment. */
  readOnly?: boolean;
  /** A save is running: the fields are disabled, so nothing typed now is lost when the editor closes. */
  busy?: boolean;
  /** Why the draft can no longer be saved. The fields lock and only Close remains. */
  locked?: string | null;
  onSubmit: () => void;
  onClose: () => void;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const guard = useDiscardGuard(dirty, onClose);
  const form = useRef<HTMLFormElement>(null);
  // The page shows a failed settings refresh too, but the sheet covers it.
  const settings = useSettings();
  const refreshFailed = useReadFailed(settings, true);
  const close = useRef<HTMLButtonElement>(null);
  const focused = useRef<HTMLElement | null>(null);
  // A control that is disabled drops its focus. Give it back afterwards, or move to Close when the editor locks.
  useEffect(() => {
    if (!open) focused.current = null;
    else if (locked) close.current?.focus();
    else if (!busy) {
      const last = focused.current;
      const active = document.activeElement;
      // Lost: on the page, the sheet around the form or a disabled control. Elsewhere, the user moved it.
      if (!last || (active && !active.contains(form.current) && !active.matches(":disabled"))) return;
      (last.isConnected && !last.matches(":disabled") ? last : close.current)?.focus();
    }
  }, [open, busy, locked]);
  return (
    <>
      <Sheet open={open} onOpenChange={(next) => !next && guard.requestClose()}>
        <SheetContent className="gap-0 data-[side=right]:w-full data-[side=right]:sm:max-w-xl">
          <form
            ref={form}
            className="flex min-h-0 flex-1 flex-col"
            onFocus={(e) => {
              focused.current = e.target;
            }}
            onSubmit={(e) => {
              e.preventDefault();
              if (!busy && !locked) onSubmit();
            }}
          >
            <SheetHeader className="border-b pr-12">
              <SheetTitle>{title}</SheetTitle>
              {description && <SheetDescription>{description}</SheetDescription>}
            </SheetHeader>
            <div className="flex-1 overflow-y-auto p-4">
              <fieldset disabled={busy || !!locked} className="min-w-0 space-y-6">
                {children}
              </fieldset>
            </div>
            {refreshFailed && (
              <div className="border-t p-4">
                <ReadFailure query={settings} modal />
              </div>
            )}
            {locked ? (
              <div className="border-t p-4">
                <Alert>
                  <Info />
                  <AlertDescription>{locked}</AlertDescription>
                </Alert>
              </div>
            ) : error ? (
              <div className="border-t p-4">
                <Failure error={error} />
              </div>
            ) : (
              notice && (
                <fieldset disabled={busy} className="min-w-0 border-t p-4">
                  {notice}
                </fieldset>
              )
            )}
            <SheetFooter className="flex-row justify-end border-t">
              <Button ref={close} type="button" variant="outline" onClick={guard.requestClose}>
                {readOnly || locked ? t("common.close") : t("common.cancel")}
              </Button>
              {!readOnly && !locked && (
                <Button disabled={saving}>
                  {saving && <Loader2 className="animate-spin" />}
                  {submit}
                </Button>
              )}
            </SheetFooter>
          </form>
        </SheetContent>
      </Sheet>
      {guard.dialog}
    </>
  );
}

/** Related fields under a meta-label heading. */
export function FieldGroup({ title, children }: { title: string; children: ReactNode }) {
  const id = useId();
  return (
    <section aria-labelledby={id} className="space-y-4">
      <h3 id={id} className={metaLabel}>
        {title}
      </h3>
      {children}
    </section>
  );
}

const metaLabel = "text-muted-foreground text-xs font-medium tracking-wide uppercase";

/** A settings group: one bordered panel whose rows are split by dividers, under an optional meta-label heading. */
export function SettingsPanel({ title, children }: { title?: string; children: ReactNode }) {
  const id = useId();
  return (
    <section aria-labelledby={title && id} className="space-y-2">
      {title && (
        <h3 id={id} className={metaLabel}>
          {title}
        </h3>
      )}
      <div className="bg-card divide-y rounded-lg border *:p-4">{children}</div>
    </section>
  );
}

/** Settings most people never change, behind a disclosure. */
export function AdvancedSettings({
  open,
  onOpenChange,
  anchors,
  changed = 0,
  keepOpen = false,
  refused,
  summary,
  resets = {},
  children,
}: {
  /** Controlled, for a form that opens it to show a field it refuses. */
  open?: boolean;
  onOpenChange?: (open: boolean) => void;
  /** The ids of the fields inside, so a link to one of them opens the section. */
  anchors?: readonly string[];
  /** How many of the fields inside are not at their default, shown while the section is closed. */
  changed?: number;
  /** A field inside is locked or refused, so it must not be hidden. */
  keepOpen?: boolean;
  /** The id of the field inside that the last save was refused for; it takes the focus. */
  refused?: string;
  /** Names what the closed group holds, so people find a setting without opening every group. */
  summary?: string;
  resets?: AdvancedResets;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const { hash, key } = useLocation();
  const linked = anchors?.includes(hash.slice(1)) ?? false;
  const [own, setOwn] = useState(linked);
  // Following a link to a field inside opens the section again, even after it was closed.
  useEffect(() => {
    if (linked) setOwn(true);
  }, [linked, key]);
  const shown = keepOpen || (open ?? own);
  const content = useRef<HTMLDivElement>(null);
  const summaryId = useId();
  // Focus waits for the frame that has the opened group on the page: a field in a closed one cannot take it.
  useEffect(() => {
    if (!refused) return;
    const frame = requestAnimationFrame(() => {
      const control = document.getElementById(refused);
      control?.scrollIntoView({ block: "center" });
      (control?.querySelector<HTMLElement>('[role="slider"]') ?? control)?.focus({ preventScroll: true });
    });
    return () => cancelAnimationFrame(frame);
  }, [refused]);
  // Closing unmounts the fields, and with them the browser's refusal of a value out of bounds, so such a field stays.
  const change = (next: boolean) => {
    if (next || !content.current?.querySelector(":invalid")) (onOpenChange ?? setOwn)(next);
  };
  return (
    <Collapsible open={shown} onOpenChange={change} className="group/advanced space-y-4">
      <div className="space-y-1">
        <h3>
          <CollapsibleTrigger
            aria-describedby={summary && !shown ? summaryId : undefined}
            className="text-muted-foreground hover:text-foreground relative flex items-center gap-1 rounded-sm text-xs font-medium tracking-wide uppercase after:absolute after:-inset-x-2 after:-inset-y-3"
          >
            <ChevronRight className="size-3.5 transition-transform group-data-[state=open]/advanced:rotate-90" />
            {t("common.advanced_settings")}
            {!shown && changed > 0 && <span className="normal-case">· {t("common.advanced_changed", { count: changed })}</span>}
          </CollapsibleTrigger>
        </h3>
        {summary && !shown && (
          <p id={summaryId} className="text-muted-foreground pl-4.5 text-xs">
            {summary}
          </p>
        )}
      </div>
      <CollapsibleContent ref={content} className="space-y-4">
        <AdvancedReset value={resets}>{children}</AdvancedReset>
      </CollapsibleContent>
    </Collapsible>
  );
}

/** A switch row: label and hint on the left, the switch on the right. */
export function Toggle({
  id,
  label,
  aside,
  hint,
  checked,
  disabled,
  waits,
  onChange,
}: {
  id: string;
  label: ReactNode;
  /** As in `Field`: after the label, outside the switch's name. */
  aside?: ReactNode;
  hint?: ReactNode;
  checked: boolean;
  disabled?: boolean;
  /** Off limits for now. Unlike a `disabled` switch it keeps focus, so its hint can say why. */
  waits?: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <div className="flex items-start justify-between gap-4">
      <div>
        <FieldLabel id={id} label={label} aside={aside} />
        {hint && (
          <p id={`${id}-hint`} className="text-muted-foreground mt-1 text-xs">
            {hint}
          </p>
        )}
      </div>
      <Switch
        id={id}
        className="mt-px aria-disabled:cursor-not-allowed aria-disabled:opacity-50"
        aria-disabled={waits || undefined}
        aria-describedby={hint ? `${id}-hint` : undefined}
        checked={checked}
        disabled={disabled}
        onCheckedChange={(next) => !waits && onChange(next)}
      />
    </div>
  );
}

/** An info icon that explains something on hover, focus or tap. */
export function InfoTip({ label, children }: { label: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <Tooltip open={open} onOpenChange={setOpen}>
      <TooltipTrigger
        asChild
        onClick={(e) => {
          // Touch never hovers; without this the tooltip's own click handler closes it.
          e.preventDefault();
          setOpen(true);
        }}
      >
        <button
          type="button"
          aria-label={label}
          className="text-muted-foreground hover:text-foreground relative inline-flex rounded-sm align-middle after:absolute after:-inset-2"
        >
          <Info className="size-3.5" />
        </button>
      </TooltipTrigger>
      <TooltipContent className="max-w-xs text-pretty">{children}</TooltipContent>
    </Tooltip>
  );
}

/** A selectable card: an option card, or an action card that starts a change. */
export const choiceCard = cn(
  "bg-card flex flex-col justify-start rounded-lg border p-3 text-left transition-colors disabled:opacity-50",
  "focus-visible:border-ring focus-visible:ring-ring/50 outline-none focus-visible:ring-3",
);

/** One radio group of cards: one Tab stop, arrow keys move and select. */
export function OptionCards<T extends string>({
  label,
  value,
  options,
  disabled,
  className,
  onChange,
}: {
  label: string;
  value: T;
  options: { value: T; title: ReactNode; description: ReactNode; meta?: ReactNode }[];
  disabled?: boolean;
  className?: string;
  onChange: (value: T) => void;
}) {
  return (
    <RadioGroup.Root
      aria-label={label}
      value={value}
      disabled={disabled}
      onValueChange={(v) => onChange(v as T)}
      className={cn("grid gap-2 sm:grid-cols-3", className)}
    >
      {options.map((o) => (
        <RadioGroup.Item
          key={o.value}
          value={o.value}
          className={cn(
            choiceCard,
            "hover:bg-accent/60 data-[state=checked]:border-primary data-[state=checked]:ring-primary data-[state=checked]:hover:bg-card data-[state=checked]:ring-1",
            // The selected card keeps the wider focus ring, which its own 1px ring would otherwise replace.
            "data-[state=checked]:focus-visible:ring-ring/50 data-[state=checked]:focus-visible:ring-3",
          )}
        >
          <span className="flex items-center gap-1.5 font-medium">{o.title}</span>
          <span className="text-muted-foreground mt-1 block text-xs">{o.description}</span>
          {o.meta && <span className="text-muted-foreground mt-2 block font-mono text-xs tabular-nums">{o.meta}</span>}
        </RadioGroup.Item>
      ))}
    </RadioGroup.Root>
  );
}

/** The system's own words behind a translated failure, closed until asked for. */
export function TechnicalDetail({ text }: { text?: string | null }) {
  const { t } = useTranslation();
  if (!text) return null;
  return (
    <details className="text-xs">
      <summary className="text-muted-foreground cursor-pointer">{t("common.details")}</summary>
      <code lang="en" className="mt-1 block break-words">{text}</code>
    </details>
  );
}

/** Bordered container for a table, so tables read as one panel. */
export function Panel({ children, className, ref }: { children: ReactNode; className?: string; ref?: Ref<HTMLDivElement> }) {
  return (
    <div ref={ref} className={cn("bg-card overflow-hidden rounded-lg border", className)}>
      {children}
    </div>
  );
}

export type Tone = "success" | "warning" | "destructive" | "primary" | "muted";

const dots: Record<Tone, string> = {
  success: "bg-success",
  warning: "bg-warning",
  destructive: "bg-destructive",
  primary: "bg-primary",
  muted: "bg-muted-foreground/50",
};

/**
 * A coloured dot followed by a label; `compact` sets the label in `text-xs` below `sm`.
 * `dot` shows only the dot below `sm` and keeps the label for screen readers, for columns too narrow for text.
 * `wrap` lets a long label wrap under itself, with the dot on its first line.
 */
export function Status({
  tone,
  className,
  children,
  compact,
  dot,
  wrap,
}: {
  tone: Tone;
  className?: string;
  children: ReactNode;
  compact?: boolean;
  dot?: boolean;
  wrap?: boolean;
}) {
  return (
    <span
      className={cn(
        "inline-flex",
        wrap ? "items-start whitespace-normal" : "items-center whitespace-nowrap",
        compact ? "gap-1.5 text-xs sm:gap-2 sm:text-sm" : "gap-2",
        className,
      )}
    >
      <span data-slot="status-dot" className={cn("size-2 shrink-0 rounded-full", wrap && (compact ? "mt-1 sm:mt-1.5" : "mt-1.5"), dots[tone])} aria-hidden />
      {dot ? <span className="sr-only sm:not-sr-only">{children}</span> : wrap ? <span className="min-w-0">{children}</span> : children}
    </span>
  );
}

/** The color of a series, beside its name in a legend. */
export function Swatch({ color, className }: { color?: string; className?: string }) {
  return <span data-slot="swatch" aria-hidden className={cn("size-2 shrink-0 rounded-full", className)} style={{ background: color }} />;
}

/** Episode tags win over years, so a year in an episode title stays muted; greedy, so the last tag wins. */
const RELEASE_TAGS = [
  /^(.*[. _]S\d{1,3}(?:E\d{1,4})*)([. _].*)$/i,
  /^(.*[. _](?:(?:19|20)\d\d(?:[. _-]\d\d[. _-]\d\d)?|2100))([. _].*)$/,
];

/** A release name with everything after its episode tag or year muted, so the title stands out. */
export function ReleaseName({ name }: { name: string }) {
  const match = RELEASE_TAGS.map((tag) => tag.exec(name)).find(Boolean);
  if (!match) return name;
  return (
    <>
      {match[1]}
      <span className="text-muted-foreground">{match[2]}</span>
    </>
  );
}

/** Rows per page; lists fetch one extra row to know whether a next page exists. */
export const PAGE = 50;

// The tables below hold message IDs. The component that shows one calls `t()` on it.

export const healthStates: Record<Schemas["ItemHealth"], MessageKey> = {
  unchecked: "health.state.unchecked",
  healthy: "health.state.healthy",
  degraded: "health.state.degraded",
  suspect: "health.state.suspect",
  repairing: "health.state.repairing",
  hidden: "health.state.hidden",
  action_needed: "health.state.action_needed",
  ignored: "health.state.ignored",
};

export const healthTones: Record<Schemas["ItemHealth"], Tone> = {
  unchecked: "muted",
  healthy: "success",
  degraded: "warning",
  suspect: "warning",
  repairing: "primary",
  hidden: "primary",
  action_needed: "destructive",
  ignored: "muted",
};

export const checkResults: Record<Schemas["CheckResult"], MessageKey> = {
  healthy: "health.check.healthy",
  degraded: "health.check.degraded",
  missing: "health.check.missing",
  damaged: "health.check.damaged",
  inconclusive: "health.check.inconclusive",
};

const checkTones: Record<Schemas["CheckResult"], Tone> = {
  healthy: "success",
  degraded: "warning",
  missing: "destructive",
  damaged: "destructive",
  inconclusive: "muted",
};

export const checkRepairs: Record<Schemas["CheckRepair"], MessageKey | null> = {
  none: null,
  replacement_requested: "health.repair.replacement_requested",
  replaced: "health.repair.replaced",
  action_needed: "health.repair.action_needed",
  deleted: "health.repair.deleted",
};

/** One health-check row: its result and, when one happened, the repair step. */
export function CheckStatus({ check }: { check: { result: Schemas["CheckResult"]; repair: Schemas["CheckRepair"] } }) {
  const { t } = useTranslation();
  const repair = checkRepairs[check.repair];
  return (
    <Status tone={checkTones[check.result]} wrap>
      {t(checkResults[check.result])}
      {repair && <span className="text-muted-foreground"> · {t(repair)}</span>}
    </Status>
  );
}

/** `offset` while it is inside a list of `total` rows; otherwise the list's last page, so a list that shrank stays in view. */
export function pageWithin(offset: number, total: number, size = PAGE) {
  return offset < total ? offset : Math.max(0, Math.ceil(total / size) - 1) * size;
}

/** Previous/next buttons for a list paged by `size` rows (default `PAGE`). */
export function Pager({
  offset,
  more,
  onChange,
  size = PAGE,
}: {
  offset: number;
  more: boolean;
  onChange: (offset: number) => void;
  size?: number;
}) {
  const { t } = useTranslation();
  if (offset === 0 && !more) return null;
  return (
    <div className="mt-4 flex items-center justify-end gap-2">
      <span className="text-muted-foreground mr-2 tabular-nums">{t("common.pager.page", { page: offset / size + 1 })}</span>
      <Button variant="outline" size="sm" disabled={offset === 0} onClick={() => onChange(Math.max(0, offset - size))}>
        <ChevronLeft />
        {t("common.pager.previous")}
      </Button>
      <Button variant="outline" size="sm" disabled={!more} onClick={() => onChange(offset + size)}>
        {t("common.pager.next")}
        <ChevronRight />
      </Button>
    </div>
  );
}

/**
 * The toolbar of a table whose rows can be selected: on the left how many are selected, with links to select every
 * match once a whole page is selected and to clear the selection (`idle` when nothing is); on the right the bulk
 * actions in `children`.
 */
export function SelectionBar({
  selected,
  total,
  pageSelected,
  onSelectAll,
  onClear,
  selectingAll,
  idle,
  children,
}: {
  selected: number;
  total: number;
  pageSelected: boolean;
  onSelectAll: () => void;
  onClear: () => void;
  selectingAll?: boolean;
  idle: ReactNode;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const link = "h-auto p-0";
  return (
    <div className="mb-3 flex flex-wrap items-center gap-2">
      <div className="text-muted-foreground mr-auto flex flex-wrap items-center gap-x-3 gap-y-1 tabular-nums" aria-live="polite">
        {selected === 0 ? (
          idle
        ) : (
          <>
            {/* Rows come and go while ids stay selected, so equal counts do not prove that every row is selected:
                the bar never says "all", and Select all stays offered to take the current list again. */}
            <span>{t("common.selection.selected", { count: selected })}</span>
            {pageSelected && (
              <Button variant="link" size="sm" className={link} disabled={selectingAll} onClick={onSelectAll}>
                {selectingAll && <Loader2 className="animate-spin" />}
                {t("common.selection.select_all", { count: total })}
              </Button>
            )}
            <Button variant="link" size="sm" className={link} onClick={onClear}>
              {t("common.selection.clear")}
            </Button>
          </>
        )}
      </div>
      <div className="flex flex-wrap items-center gap-2">{children}</div>
    </div>
  );
}

/** The header checkbox of a selectable table: selects the rows `ids` on this page, or clears them when all are. */
export function PageCheckbox({
  ids,
  selected,
  onChange,
  label = "Select every row on this page",
  disabled,
}: {
  ids: string[];
  selected: ReadonlySet<string>;
  onChange: (next: Set<string>) => void;
  label?: string;
  /** While the rows shown belong to another page than the one asked for. */
  disabled?: boolean;
}) {
  const on = ids.filter((id) => selected.has(id)).length;
  const all = ids.length > 0 && on === ids.length;
  return (
    <Checkbox
      aria-label={label}
      disabled={disabled}
      checked={all ? true : on > 0 ? "indeterminate" : false}
      onCheckedChange={() => {
        const next = new Set(selected);
        for (const id of ids) {
          if (all) next.delete(id);
          else next.add(id);
        }
        onChange(next);
      }}
    />
  );
}

/** An icon-only button whose `label` is both its accessible name and its tooltip. */
export function IconButton({
  label,
  variant = "ghost",
  size = "icon-sm",
  ...props
}: { label: string } & Omit<ComponentProps<typeof Button>, "aria-label" | "title">) {
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button type="button" variant={variant} size={size} aria-label={label} {...props} />
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  );
}

/** A button that asks before running `onConfirm`; with `icon`, it is an `IconButton` named `label`. */
export function ConfirmButton({
  label,
  icon,
  title,
  message,
  confirm,
  onConfirm,
  variant = "ghost",
  confirmVariant,
  size = "sm",
  disabled,
}: ({ label: ReactNode; icon?: undefined } | { label: string; icon: ReactNode }) & {
  title: string;
  message: ReactNode;
  confirm: string;
  onConfirm: () => void;
  variant?: "ghost" | "outline" | "destructive";
  /** The dialog's confirm button: `default` for a confirmation that deletes nothing, such as a backup. */
  confirmVariant?: "default" | "destructive";
  size?: "sm" | "icon-sm" | "icon";
  disabled?: boolean;
}) {
  const [open, setOpen] = useState(false);
  return (
    <>
      {icon ? (
        <IconButton label={label as string} variant={variant} size={size === "sm" ? "icon-sm" : size} disabled={disabled} onClick={() => setOpen(true)}>
          {icon}
        </IconButton>
      ) : (
        <Button type="button" variant={variant} size={size} disabled={disabled} onClick={() => setOpen(true)}>
          {label}
        </Button>
      )}
      <ConfirmDialog
        open={open}
        onOpenChange={setOpen}
        variant={confirmVariant}
        title={title}
        message={message}
        confirm={confirm}
        onConfirm={onConfirm}
      />
    </>
  );
}

/** The dialog behind `ConfirmButton`, for confirmations opened from somewhere else, such as a menu. */
export function ConfirmDialog({
  open,
  onOpenChange,
  title,
  message,
  confirm,
  onConfirm,
  variant = "destructive",
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  message: ReactNode;
  confirm: string;
  onConfirm: () => void;
  /** `default` for a confirmation that deletes nothing. */
  variant?: "default" | "destructive";
}) {
  const { t } = useTranslation();
  return (
    <AlertDialog open={open} onOpenChange={onOpenChange}>
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription className="break-words">{message}</AlertDialogDescription>
        </AlertDialogHeader>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("common.cancel")}</AlertDialogCancel>
          <AlertDialogAction variant={variant} onClick={onConfirm}>
            {confirm}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

/** Confirms an irreversible bulk delete: the button stays disabled until `expected` is typed exactly. */
export function TextConfirmDialog({
  open,
  onOpenChange,
  title,
  message,
  expected,
  confirm,
  onConfirm,
  children,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  title: string;
  message: ReactNode;
  expected: string;
  confirm: string;
  onConfirm: () => void;
  /** Extra fields shown above the typed confirmation. */
  children?: ReactNode;
}) {
  const { t } = useTranslation();
  const [typed, setTyped] = useState("");
  const id = useId();
  return (
    <AlertDialog
      open={open}
      onOpenChange={(next) => {
        if (!next) setTyped("");
        onOpenChange(next);
      }}
    >
      <AlertDialogContent>
        <AlertDialogHeader>
          <AlertDialogTitle>{title}</AlertDialogTitle>
          <AlertDialogDescription className="break-words">{message}</AlertDialogDescription>
        </AlertDialogHeader>
        {children}
        <div className="space-y-1.5">
          <Label htmlFor={id}>
            <Trans i18nKey="common.type_to_confirm" values={{ expected }} components={{ code: <span className="font-mono" /> }} />
          </Label>
          <Input id={id} value={typed} autoComplete="off" onChange={(e) => setTyped(e.target.value)} />
        </div>
        <AlertDialogFooter>
          <AlertDialogCancel>{t("common.cancel")}</AlertDialogCancel>
          <AlertDialogAction variant="destructive" disabled={typed.trim() !== expected} onClick={onConfirm}>
            {confirm}
          </AlertDialogAction>
        </AlertDialogFooter>
      </AlertDialogContent>
    </AlertDialog>
  );
}

/**
 * One table-row action; `href` downloads, `confirm` asks first and marks the action destructive. `destructive` marks
 * an action that opens its own confirmation dialog.
 */
export type RowAction = {
  label: string;
  icon: ReactNode;
  onSelect?: () => void;
  href?: string;
  disabled?: boolean;
  confirm?: { title: string; message: ReactNode; confirm: string };
  destructive?: boolean;
};

/**
 * Row actions, most common first: up to two show as icon buttons; beyond that the first shows and the rest move
 * into an overflow menu, destructive ones last after a separator.
 */
export function RowActions({ name, actions }: { name: string; actions: (RowAction | false | null | undefined)[] }) {
  const { t } = useTranslation();
  const [confirming, setConfirming] = useState<RowAction>();
  const list = actions.filter((a): a is RowAction => !!a);
  const inline = list.length <= 2 ? list : list.slice(0, 1);
  const rest = list.slice(inline.length);
  const isDestructive = (a: RowAction) => !!a.confirm || !!a.destructive;
  const safe = rest.filter((a) => !isDestructive(a));
  const destructive = rest.filter(isDestructive);
  const run = (a: RowAction) => (a.confirm ? setConfirming(a) : a.onSelect?.());
  const item = (a: RowAction) =>
    a.href ? (
      <DropdownMenuItem key={a.label} asChild disabled={a.disabled}>
        <a href={a.href} download>
          {a.icon}
          {a.label}
        </a>
      </DropdownMenuItem>
    ) : (
      <DropdownMenuItem key={a.label} variant={isDestructive(a) ? "destructive" : "default"} disabled={a.disabled} onSelect={() => run(a)}>
        {a.icon}
        {a.label}
      </DropdownMenuItem>
    );
  return (
    <div className="flex justify-end gap-2">
      {inline.map((a) =>
        a.href ? (
          <IconButton key={a.label} label={a.label} disabled={a.disabled} asChild>
            <a href={a.href} download>
              {a.icon}
            </a>
          </IconButton>
        ) : (
          <IconButton key={a.label} label={a.label} disabled={a.disabled} onClick={() => run(a)}>
            {a.icon}
          </IconButton>
        ),
      )}
      {rest.length > 0 && (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <IconButton label={t("common.more_actions", { name })}>
              <Ellipsis />
            </IconButton>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            {safe.map(item)}
            {safe.length > 0 && destructive.length > 0 && <DropdownMenuSeparator />}
            {destructive.map(item)}
          </DropdownMenuContent>
        </DropdownMenu>
      )}
      {confirming?.confirm && (
        <ConfirmDialog
          open
          onOpenChange={(open) => !open && setConfirming(undefined)}
          {...confirming.confirm}
          onConfirm={() => confirming.onSelect?.()}
        />
      )}
    </div>
  );
}

/**
 * A list of literal strings, one input per entry; nothing is split or rewritten.
 * The caller gives every label as a whole message, because a label built from parts cannot be translated.
 */
export function TextList({
  value,
  locked,
  onChange,
  item,
  remove,
  add,
  placeholder,
  empty,
}: {
  value: string[];
  locked: boolean;
  onChange: (value: string[]) => void;
  /** The accessible name of entry `n`, counted from 1: "Trusted proxy 2". */
  item: (n: number) => string;
  /** The label of the button that removes entry `n`: "Remove trusted proxy 2". */
  remove: (n: number) => string;
  /** The label of the button that adds an entry: "Add proxy". */
  add: string;
  placeholder: string;
  empty: string;
}) {
  return (
    <div className="space-y-2">
      {value.map((entry, i) => (
        <div key={i} className="flex gap-2">
          <Input
            aria-label={item(i + 1)}
            className="font-mono"
            placeholder={placeholder}
            spellCheck={false}
            autoCapitalize="off"
            disabled={locked}
            value={entry}
            onChange={(e) => onChange(value.map((p, j) => (j === i ? e.target.value : p)))}
          />
          {!locked && (
            <IconButton size="icon" label={remove(i + 1)} onClick={() => onChange(value.filter((_, j) => j !== i))}>
              <Trash2 />
            </IconButton>
          )}
        </div>
      ))}
      {value.length === 0 && <p className="text-muted-foreground">{empty}</p>}
      {!locked && (
        <Button type="button" variant="outline" size="sm" onClick={() => onChange([...value, ""])}>
          <Plus />
          {add}
        </Button>
      )}
    </div>
  );
}

/** The detailed rules behind a setting or job, collapsed under "How it works". */
export function HowItWorks({ label, children }: { label: string; children: ReactNode }) {
  const { t } = useTranslation();
  return (
    <Collapsible className="group/how mt-2">
      <CollapsibleTrigger
        aria-label={label}
        className="text-muted-foreground hover:text-foreground relative flex items-center gap-1 rounded-sm text-xs font-medium after:absolute after:-inset-x-2 after:-inset-y-1.5"
      >
        <ChevronRight className="size-3.5 transition-transform group-data-[state=open]/how:rotate-90" />
        {t("maintenance.job.how_it_works")}
      </CollapsibleTrigger>
      <CollapsibleContent>
        <ul className="text-muted-foreground mt-2 max-w-prose list-disc space-y-1 pl-4 text-xs">{children}</ul>
      </CollapsibleContent>
    </Collapsible>
  );
}
