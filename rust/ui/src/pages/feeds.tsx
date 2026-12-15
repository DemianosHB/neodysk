import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Plus, Rss, Trash2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import { ago, bytes, stamp } from "../format";
import { notAPassword, useSettings, usePatchSettings } from "../settings";
import { ConfirmDialog, Empty, Failure, Field, Loading, PageHeader, Panel, Status } from "../ui";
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

/** Indexer RSS/Atom feeds per category: the releases that pass each feed's filters, with one-click enqueue (#580). */
export function Feeds() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const settings = useSettings();
  const patch = usePatchSettings();
  const [chosen, setChosen] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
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

  const failed = settings.error ?? feeds.error ?? matches.error;
  if (failed) return <Failure error={failed} />;
  if (!settings.data || !feeds.data || !matches.data) return <Loading />;

  const current = settings.data.settings;
  const configured = current.feeds ?? [];
  const categories = [current.sab.manual_category, ...current.sab.categories];
  const category = chosen ?? configured[0]?.category ?? categories[0] ?? "";
  const rows: { view: FeedView; index: number }[] = feeds.data.feeds
    .map((view, index) => ({ view, index }))
    .filter(({ view }) => view.category === category);
  const items = matches.data.items.filter((item) => item.category === category);

  const save = (next: FeedSource[], done: () => void) =>
    patch.mutate(
      { changes: { feeds: next }, revision: settings.data.revision },
      {
        onSuccess: () => {
          done();
          void client.invalidateQueries({ queryKey: ["feeds"] });
        },
        onError: (e) => toast.error((e as Error).message),
      },
    );

  return (
    <div className="flex flex-col gap-4">
      <PageHeader title={t("feeds.title")} description={t("feeds.description")}>
        <Select value={category} onValueChange={setChosen}>
          <SelectTrigger className="w-40" aria-label={t("feeds.category")}>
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
        <Button size="sm" onClick={() => setAdding(true)}>
          <Plus className="size-4" /> {t("feeds.add")}
        </Button>
      </PageHeader>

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
                  <TableHead>{t("feeds.column.filters")}</TableHead>
                  <TableHead>{t("feeds.column.interval")}</TableHead>
                  <TableHead>{t("feeds.column.polled")}</TableHead>
                  <TableHead className="w-0" />
                </TableRow>
              </TableHeader>
              <TableBody>
                {rows.map(({ view, index }) => (
                  <TableRow key={index}>
                    <TableCell>
                      <div className="font-medium">{view.host}</div>
                      <div className="text-muted-foreground text-xs">{t("feeds.listed", { count: view.items })}</div>
                    </TableCell>
                    <TableCell className="font-mono text-xs">
                      <div>
                        {t("feeds.include")}: {view.include_regex || t("feeds.any")}
                      </div>
                      <div>
                        {t("feeds.exclude")}: {view.exclude_regex || t("feeds.none")}
                      </div>
                    </TableCell>
                    <TableCell className="text-sm">{t("feeds.every", { count: view.poll_interval_minutes })}</TableCell>
                    <TableCell className="text-xs">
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
                    </TableCell>
                    <TableCell className="w-0">
                      <Button size="sm" variant="ghost" title={t("feeds.remove")} onClick={() => setRemoving(index)}>
                        <Trash2 className="size-4" />
                      </Button>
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

      <AddDialog
        open={adding}
        category={category}
        pending={patch.isPending}
        onClose={() => setAdding(false)}
        onAdd={(source) => save([...configured, source], () => setAdding(false))}
      />
      <ConfirmDialog
        open={removing !== null}
        onOpenChange={(open) => !open && setRemoving(null)}
        title={t("feeds.remove_dialog.title")}
        message={t("feeds.remove_dialog.message", { host: removing === null ? "" : (feeds.data.feeds[removing]?.host ?? "") })}
        confirm={t("feeds.remove_dialog.confirm")}
        onConfirm={() => removing !== null && save(configured.filter((_, i) => i !== removing), () => setRemoving(null))}
      />
    </div>
  );
}

function AddDialog({
  open,
  category,
  pending,
  onClose,
  onAdd,
}: {
  open: boolean;
  category: string;
  pending: boolean;
  onClose: () => void;
  onAdd: (source: FeedSource) => void;
}) {
  const { t } = useTranslation();
  const [url, setUrl] = useState("");
  const [interval, setInterval] = useState(DEFAULT_INTERVAL);
  const [include, setInclude] = useState("");
  const [exclude, setExclude] = useState("");
  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("feeds.add_dialog.title", { category })}</DialogTitle>
          <DialogDescription>{t("feeds.add_dialog.description")}</DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3">
          <Field id="feed-url" label={t("feeds.field.url")} hint={t("feeds.hint.url")}>
            <Input
              id="feed-url"
              className="font-mono"
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              placeholder="https://indexer.example/rss?t=5000&apikey=…"
              {...notAPassword}
            />
          </Field>
          <Field id="feed-interval" label={t("feeds.field.interval")} hint={t("feeds.hint.interval", { min: MIN_INTERVAL })}>
            <Input
              id="feed-interval"
              type="number"
              min={MIN_INTERVAL}
              max={MAX_INTERVAL}
              className="font-mono"
              value={interval}
              onChange={(e) => setInterval(Math.min(MAX_INTERVAL, Math.max(1, Math.trunc(Number(e.target.value)) || MIN_INTERVAL)))}
            />
          </Field>
          <Field id="feed-include" label={t("feeds.field.include")} hint={t("feeds.hint.include")}>
            <Input id="feed-include" className="font-mono" value={include} onChange={(e) => setInclude(e.target.value)} {...notAPassword} />
          </Field>
          <Field id="feed-exclude" label={t("feeds.field.exclude")} hint={t("feeds.hint.exclude")}>
            <Input id="feed-exclude" className="font-mono" value={exclude} onChange={(e) => setExclude(e.target.value)} {...notAPassword} />
          </Field>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button
            disabled={pending || url.trim() === "" || interval < MIN_INTERVAL}
            onClick={() => {
              onAdd({ id: "", category, url: url.trim(), poll_interval_minutes: interval, include_regex: include.trim(), exclude_regex: exclude.trim() });
              setUrl("");
              setInclude("");
              setExclude("");
              setInterval(DEFAULT_INTERVAL);
            }}
          >
            {t("feeds.add")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
