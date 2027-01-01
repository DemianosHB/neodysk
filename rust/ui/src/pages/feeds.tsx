import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Pencil, Plus, Rss, Trash2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import { ago, bytes, stamp } from "../format";
import { notAPassword, useSettings, usePatchSettings } from "../settings";
import { ConfirmDialog, Empty, Failure, Field, IconButton, Loading, NotRefreshed, PageHeader, Panel, ReadFailure, Status, useDiscardGuard } from "../ui";
import { NumberInput } from "@/components/number-input";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

type FeedSource = Schemas["FeedSource"];
type FeedView = Schemas["FeedView"];

const POLL_MS = 15_000;
const MIN_INTERVAL = 5;
const MAX_INTERVAL = 1440;
const DEFAULT_INTERVAL = 15;
/** The category filter's "no filter": a select item cannot hold an empty value. */
const ALL = "__all__";

/** Indexer RSS/Atom feeds per category: the releases that pass each feed's filters, with one-click enqueue (#580). */
export function Feeds() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const settings = useSettings();
  const patch = usePatchSettings();
  const [category, setCategory] = useState(ALL);
  // The index of the feed being edited, `"new"` for the add dialog, null when closed.
  const [editing, setEditing] = useState<number | "new" | null>(null);
  const [removing, setRemoving] = useState<number | null>(null);
  const feeds = useQuery({ queryKey: ["feeds"], queryFn: () => body(api.GET("/api/v1/feeds")), refetchInterval: POLL_MS });
  const matches = useQuery({
    queryKey: ["feeds", "matches"],
    queryFn: () => body(api.GET("/api/v1/feeds/matches")),
    refetchInterval: POLL_MS,
  });
  const enqueue = useMutation({
    mutationFn: (item: { category: string; guid: string }) =>
      body(
        api.POST("/api/v1/feeds/{guid}/enqueue", {
          params: { path: { guid: item.guid }, query: { category: item.category } },
        }),
      ),
    onSuccess: () => {
      toast.success(t("feeds.toast.enqueued"));
      void client.invalidateQueries({ queryKey: ["feeds"] });
      void client.invalidateQueries({ queryKey: ["queue"] });
    },
    onError: (e) => toast.error((e as Error).message),
  });

  if (!settings.data || !feeds.data || !matches.data)
    return (
      <>
        <PageHeader title={t("feeds.title")} description={t("feeds.description")} />
        <ReadFailure query={[settings, feeds, matches]} />
        {!settings.error && !feeds.error && !matches.error && <Loading />}
      </>
    );

  const current = settings.data.settings;
  const configured = current.feeds ?? [];
  const categories = [current.sab.manual_category, ...current.sab.categories];
  // A removed category still has its feeds, so they stay selectable.
  const filters = [...new Set([...categories, ...configured.map((f) => f.category)])];
  const shown = (name: string) => category === ALL || name === category;
  const rows: { view: FeedView; index: number }[] = feeds.data.feeds
    .map((view, index) => ({ view, index }))
    .filter(({ view }) => shown(view.category));
  const items = matches.data.items.filter((item) => shown(item.category));

  const close = () => {
    setEditing(null);
    patch.reset();
  };
  const save = (next: FeedSource[], done: () => void, onError?: (e: Error) => void) =>
    patch.mutate(
      { changes: { feeds: next }, revision: settings.data.revision },
      {
        onSuccess: () => {
          done();
          void client.invalidateQueries({ queryKey: ["feeds"] });
        },
        onError,
      },
    );

  return (
    <div className="flex flex-col gap-4">
      <PageHeader title={t("feeds.title")} description={t("feeds.description")}>
        <Select value={category} onValueChange={setCategory}>
          <SelectTrigger className="w-40" aria-label={t("feeds.category")}>
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value={ALL}>{t("feeds.all_categories")}</SelectItem>
            {filters.map((name) => (
              <SelectItem key={name} value={name}>
                {name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Button size="sm" onClick={() => setEditing("new")}>
          <Plus className="size-4" /> {t("feeds.add")}
        </Button>
      </PageHeader>
      <NotRefreshed query={[settings, feeds, matches]} />

      <section className="flex flex-col gap-2" aria-label={t("feeds.sources.title")}>
        <h2 className="text-muted-foreground text-xs font-medium tracking-wide uppercase">{t("feeds.sources.title")}</h2>
        {rows.length === 0 ? (
          <Empty title={t("feeds.sources.empty.title")}>{t("feeds.sources.empty.body")}</Empty>
        ) : (
          <Panel>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t("feeds.column.feed")}</TableHead>
                  <TableHead className="hidden md:table-cell">{t("feeds.column.filters")}</TableHead>
                  <TableHead className="hidden md:table-cell">{t("feeds.column.interval")}</TableHead>
                  <TableHead className="hidden md:table-cell">{t("feeds.column.polled")}</TableHead>
                  <TableHead className="w-0" />
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.map(({ view, index }) => (
                  <TableRow key={index}>
                    <TableCell className="whitespace-normal">
                      <div className="font-medium break-all">{view.host}</div>
                      <div className="text-muted-foreground text-xs">
                        {view.category} · {t("feeds.listed", { count: view.items })}
                      </div>
                      <div className="text-muted-foreground text-xs md:hidden">{t("feeds.every", { count: view.poll_interval_minutes })}</div>
                      <div className="mt-1 text-xs md:hidden">
                        <PollState view={view} />
                      </div>
                    </TableCell>
                    <TableCell className="hidden font-mono text-xs md:table-cell">
                      <div>
                        {t("feeds.include")}: {view.include_regex || t("feeds.any")}
                      </div>
                      <div>
                        {t("feeds.exclude")}: {view.exclude_regex || t("feeds.none")}
                      </div>
                    </TableCell>
                    <TableCell className="hidden text-sm md:table-cell">{t("feeds.every", { count: view.poll_interval_minutes })}</TableCell>
                    <TableCell className="hidden text-xs whitespace-normal md:table-cell">
                      <PollState view={view} />
                    </TableCell>
                    <TableCell className="w-0">
                      <div className="flex justify-end gap-2">
                        <IconButton label={t("feeds.edit", { host: view.host })} onClick={() => setEditing(index)}>
                          <Pencil />
                        </IconButton>
                        <IconButton label={t("feeds.remove")} onClick={() => setRemoving(index)}>
                          <Trash2 />
                        </IconButton>
                      </div>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </Panel>
        )}
      </section>

      <section className="flex flex-col gap-2" aria-label={t("feeds.matches.title")}>
        <h2 className="text-muted-foreground text-xs font-medium tracking-wide uppercase">{t("feeds.matches.title")}</h2>
        {items.length === 0 ? (
          <Empty title={t("feeds.matches.empty.title")}>{t("feeds.matches.empty.body")}</Empty>
        ) : (
          <Panel>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t("feeds.column.release")}</TableHead>
                  <TableHead className="hidden sm:table-cell">{t("feeds.column.size")}</TableHead>
                  <TableHead className="hidden md:table-cell">{t("feeds.column.published")}</TableHead>
                  <TableHead className="w-0" />
                </TableRow>
              </TableHeader>
              <TableBody>
                {items.map((item) => (
                  <TableRow key={`${item.category}\u0000${item.guid}`}>
                    <TableCell className="max-w-0 truncate font-medium" title={item.title}>
                      {item.title}
                    </TableCell>
                    <TableCell className="hidden text-sm tabular-nums sm:table-cell">
                      {item.size == null ? "—" : bytes(item.size)}
                    </TableCell>
                    <TableCell className="text-muted-foreground hidden text-xs md:table-cell">
                      {item.published_ms == null ? "—" : <span title={stamp(item.published_ms)}>{ago(item.published_ms)}</span>}
                    </TableCell>
                    <TableCell className="w-0">
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={enqueue.isPending}
                        onClick={() => enqueue.mutate({ category: item.category, guid: item.guid })}
                      >
                        <Rss className="size-4" /> {t("feeds.enqueue")}
                      </Button>
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </Panel>
        )}
      </section>

      {editing !== null && (
        <FeedDialog
          feed={editing === "new" ? null : (configured[editing] ?? null)}
          category={category === ALL ? (categories[0] ?? "") : category}
          categories={filters}
          pending={patch.isPending}
          error={patch.error}
          onClose={close}
          onSave={(source) =>
            save(editing === "new" ? [...configured, source] : configured.map((f, i) => (i === editing ? source : f)), close)
          }
        />
      )}
      <ConfirmDialog
        open={removing !== null}
        onOpenChange={(open) => !open && setRemoving(null)}
        title={t("feeds.remove_dialog.title")}
        message={t("feeds.remove_dialog.message", { host: removing === null ? "" : (feeds.data.feeds[removing]?.host ?? "") })}
        confirm={t("feeds.remove_dialog.confirm")}
        onConfirm={() =>
          removing !== null &&
          save(configured.filter((_, i) => i !== removing), () => setRemoving(null), (e) => toast.error(e.message))
        }
      />
    </div>
  );
}

/** When a feed was last read, or why it could not be, and when it is read next. */
function PollState({ view }: { view: FeedView }) {
  const { t } = useTranslation();
  return (
    <>
      {view.error ? (
        <Status tone="destructive" compact>
          {view.error}
        </Status>
      ) : view.last_polled_ms == null ? (
        <span className="text-muted-foreground">{t("feeds.not_polled")}</span>
      ) : (
        <span title={stamp(view.last_polled_ms)}>{ago(view.last_polled_ms)}</span>
      )}
      {view.next_poll_ms != null && (
        <div className="text-muted-foreground" title={stamp(view.next_poll_ms)}>
          {t("feeds.next", { when: ago(view.next_poll_ms) })}
        </div>
      )}
    </>
  );
}

/** Add or edit one feed. An edit keeps its id, so the server restores a URL left masked. */
function FeedDialog({
  feed,
  category: initialCategory,
  categories,
  pending,
  error,
  onClose,
  onSave,
}: {
  feed: FeedSource | null;
  category: string;
  categories: string[];
  pending: boolean;
  error: Error | null;
  onClose: () => void;
  onSave: (source: FeedSource) => void;
}) {
  const { t } = useTranslation();
  const initial: FeedSource = feed ?? {
    id: "",
    category: initialCategory,
    url: "",
    poll_interval_minutes: DEFAULT_INTERVAL,
    include_regex: "",
    exclude_regex: "",
  };
  const [draft, setDraft] = useState(initial);
  const set = (patch: Partial<FeedSource>) => setDraft((d) => ({ ...d, ...patch }));
  const guard = useDiscardGuard(JSON.stringify(draft) !== JSON.stringify(initial), onClose);
  return (
    <Dialog open onOpenChange={(o) => !o && guard.requestClose()}>
      <DialogContent className="max-h-[90vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{feed ? t("feeds.edit_dialog.title") : t("feeds.add")}</DialogTitle>
          <DialogDescription>{t("feeds.add_dialog.description")}</DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-3"
          onSubmit={(e) => {
            e.preventDefault();
            onSave({ ...draft, url: draft.url.trim(), include_regex: draft.include_regex.trim(), exclude_regex: draft.exclude_regex.trim() });
          }}
        >
          <Field id="feed-category" label={t("feeds.category")}>
            <Select value={draft.category} onValueChange={(category) => set({ category })}>
              <SelectTrigger id="feed-category" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {categories.map((name) => (
                  <SelectItem key={name} value={name}>
                    {name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>
          <Field id="feed-url" label={t("feeds.field.url")} hint={t("feeds.hint.url")}>
            <Input
              id="feed-url"
              required
              className="font-mono"
              value={draft.url}
              onChange={(e) => set({ url: e.target.value })}
              placeholder={t("feeds.placeholder.url")}
              {...notAPassword}
            />
          </Field>
          <Field id="feed-interval" label={t("feeds.field.interval")} hint={t("feeds.hint.interval", { min: MIN_INTERVAL })}>
            <NumberInput
              id="feed-interval"
              min={MIN_INTERVAL}
              max={MAX_INTERVAL}
              className="font-mono"
              value={draft.poll_interval_minutes}
              onChange={(poll_interval_minutes) => set({ poll_interval_minutes })}
            />
          </Field>
          <Field id="feed-include" label={t("feeds.field.include")} hint={t("feeds.hint.include")}>
            <Input id="feed-include" className="font-mono" value={draft.include_regex} onChange={(e) => set({ include_regex: e.target.value })} {...notAPassword} />
          </Field>
          <Field id="feed-exclude" label={t("feeds.field.exclude")} hint={t("feeds.hint.exclude")}>
            <Input id="feed-exclude" className="font-mono" value={draft.exclude_regex} onChange={(e) => set({ exclude_regex: e.target.value })} {...notAPassword} />
          </Field>
          {error && <Failure error={error} />}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={guard.requestClose}>
              {t("common.cancel")}
            </Button>
            <Button disabled={pending}>{feed ? t("common.save_changes") : t("feeds.add")}</Button>
          </DialogFooter>
        </form>
      </DialogContent>
      {guard.dialog}
    </Dialog>
  );
}
