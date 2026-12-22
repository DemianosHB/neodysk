import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, Download, Eye, Search as SearchIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link, useNavigate, useSearchParams } from "react-router";
import { toast } from "sonner";
import { api, body } from "../api/client";
import { enqueueFromUrl, searchIndexers, type SearchResult } from "../api/fork";
import { NzbPreviewDialog } from "../nzb-preview";
import { bytes, date, millis } from "../format";
import { useSettings } from "../settings";
import { ConfirmDialog, Empty, Failure, Loading, Panel, PageHeader } from "../ui";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

/** How many results a search asks each indexer for, and the most the route gives. */
const FIRST = 100;
const MOST = 500;
/** How far back the history is read to tell that a release was queued before. */
const HISTORY = 500;
/** The select value for "no filter"; the URL leaves the parameter out. */
const ANY = "*";

const GIB = 1024 ** 3;
const SIZES = { small: [0, 5], medium: [5, 20], large: [20, Infinity] } as const;

type Option = { value: string; label: string };

function Pick({ label, value, onChange, options }: { label: string; value: string; onChange: (v: string) => void; options: Option[] }) {
  return (
    <Select value={value} onValueChange={onChange}>
      <SelectTrigger size="sm" className="max-w-full min-w-0" aria-label={label}>
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {options.map((o) => (
          <SelectItem key={o.value} value={o.value}>
            {o.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

const jobName = (name: string) => name.replace(/\.nzb$/i, "").toLowerCase();

export function Search() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const client = useQueryClient();
  const [sp, setSp] = useSearchParams();
  const q = sp.get("q")?.trim() ?? "";
  const profile = sp.get("profile") ?? "";
  const limit = sp.get("limit") === String(MOST) ? MOST : FIRST;
  const sort = sp.get("sort") ?? "relevance";
  const resolution = sp.get("res") ?? ANY;
  const indexer = sp.get("indexer") ?? ANY;
  const size = sp.get("size") ?? ANY;
  const text = sp.get("f") ?? "";
  const [input, setInput] = useState(q);
  const [previewed, setPreviewed] = useState<SearchResult | null>(null);
  const [again, setAgain] = useState<SearchResult | null>(null);
  const [category, setCategory] = useState<string>();
  const [running, setRunning] = useState<ReadonlySet<string>>(new Set());
  const [queued, setQueued] = useState<ReadonlySet<string>>(new Set());

  const settings = useSettings().data?.settings;
  const profiles = settings?.profiles.profiles ?? [];
  // Radix Select throws on an empty item value, so blanks never reach it.
  const categories = settings
    ? [...new Set([settings.sab.manual_category, ...settings.sab.categories].map((c) => c.trim()).filter(Boolean))]
    : [];
  const chosen = category ?? categories[0];

  /** Keeps what the page shows in the URL, so Back and a reload bring it again. */
  const set = (key: string, value: string, replace = false) => {
    const next = new URLSearchParams(sp);
    if (value && value !== ANY) next.set(key, value);
    else next.delete(key);
    setSp(next, { replace });
  };

  const query = useQuery({
    queryKey: ["search-indexers", q, profile, limit],
    queryFn: () => searchIndexers(q, limit, profile || undefined),
    enabled: q !== "",
  });
  const queue = useQuery({ queryKey: ["queue"], queryFn: () => body(api.GET("/api/v1/queue")), enabled: q !== "" });
  const history = useQuery({
    queryKey: ["history", { limit: HISTORY }],
    queryFn: () => body(api.GET("/api/v1/history", { params: { query: { limit: HISTORY } } })),
    enabled: q !== "",
  });
  const known = new Set([...(queue.data ?? []), ...(history.data ?? [])].map((job) => jobName(job.name)));

  const mark = (set: typeof setRunning, url: string, on: boolean) =>
    set((current) => {
      const next = new Set(current);
      if (on) next.add(url);
      else next.delete(url);
      return next;
    });
  const enqueue = useMutation({
    mutationFn: (r: SearchResult) => enqueueFromUrl(r.nzbUrl, r.title, chosen),
    onMutate: (r) => mark(setRunning, r.nzbUrl, true),
    onSuccess: ({ ids, error }, r) => {
      if (ids.length === 0) {
        toast.error(t("search.toast.rejected"), { description: error ? <span lang="en">{error}</span> : undefined });
        return;
      }
      mark(setQueued, r.nzbUrl, true);
      toast.success(t("search.toast.queued"), {
        action: { label: t("search.toast.view_queue"), onClick: () => navigate("/queue") },
      });
    },
    onError: (e) => toast.error((e as Error).message),
    onSettled: (_data, _error, r) => {
      mark(setRunning, r.nzbUrl, false);
      return client.invalidateQueries({ queryKey: ["queue"] });
    },
  });

  const all = query.data?.results ?? [];
  const wanted = text.trim().toLowerCase();
  const range = SIZES[size as keyof typeof SIZES];
  const shown = all.filter(
    (r) =>
      (resolution === ANY || r.resolution === resolution) &&
      (indexer === ANY || r.indexer === indexer) &&
      (!range || (r.size >= range[0] * GIB && r.size < range[1] * GIB)) &&
      (!wanted || r.title.toLowerCase().includes(wanted)),
  );
  if (sort === "age") shown.sort((a, b) => Date.parse(b.posted ?? "1970-01-01") - Date.parse(a.posted ?? "1970-01-01"));
  if (sort === "size") shown.sort((a, b) => b.size - a.size);
  if (sort === "name") shown.sort((a, b) => a.title.localeCompare(b.title));
  const cut = limit < MOST && (query.data?.indexers.some((i) => i.resultCount >= limit) ?? false);
  const options = (values: (string | undefined)[], any: string): Option[] => [
    { value: ANY, label: any },
    ...[...new Set(values.filter((v): v is string => !!v))].sort().map((v) => ({ value: v, label: v })),
  ];

  return (
    <div className="flex flex-col gap-6">
      <PageHeader title={t("search.title")} description={t("search.description")} tab={[t("search.title")]} />
      <form
        className="flex flex-wrap gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          set("q", input.trim());
        }}
      >
        <Input
          value={input}
          onChange={(e) => setInput(e.target.value)}
          placeholder={t("search.placeholder")}
          aria-label={t("search.aria")}
          className="min-w-40 flex-1"
          autoFocus
        />
        {profiles.length > 0 && (
          <Pick
            label={t("search.profile.label")}
            value={profile || ANY}
            onChange={(v) => set("profile", v)}
            options={[{ value: ANY, label: t("search.profile.any") }, ...profiles.map((p) => ({ value: p.token, label: p.name || p.token }))]}
          />
        )}
        <Button type="submit" disabled={query.isFetching}>
          {query.isFetching ? t("search.searching") : <><SearchIcon /> {t("search.submit")}</>}
        </Button>
      </form>

      {q === "" && <Empty title={t("search.empty.title")}>{t("search.empty.body")}</Empty>}
      {query.isPending && q !== "" && <Loading />}
      {query.isError && <Failure error={query.error as Error} />}
      {query.data && (
        <>
          <div className="flex flex-wrap gap-2">
            {query.data.indexers.map((i) => (
              <Badge key={i.name} variant={i.ok ? "default" : "destructive"} className="max-w-full whitespace-normal">
                {i.ok
                  ? t("search.indexer.results", { name: i.name, count: i.resultCount, time: millis(i.elapsedMs) })
                  : t("search.indexer.failed", { name: i.name, time: millis(i.elapsedMs) })}
                {i.error ? <span lang="en"> — {i.error}</span> : null}
              </Badge>
            ))}
          </div>
          {all.length === 0 ? (
            <Empty title={t("search.no_results", { query: q })} />
          ) : (
            <>
              <div className="flex flex-wrap items-center gap-2">
                <Input
                  value={text}
                  onChange={(e) => set("f", e.target.value, true)}
                  placeholder={t("search.filter.text")}
                  aria-label={t("search.filter.text")}
                  className="min-w-40 flex-1 sm:max-w-64"
                />
                <Pick
                  label={t("search.sort.label")}
                  value={sort}
                  onChange={(v) => set("sort", v === "relevance" ? "" : v)}
                  options={[
                    { value: "relevance", label: t("search.sort.relevance") },
                    { value: "age", label: t("search.sort.age") },
                    { value: "size", label: t("search.sort.size") },
                    { value: "name", label: t("search.sort.name") },
                  ]}
                />
                <Pick
                  label={t("search.filter.resolution")}
                  value={resolution}
                  onChange={(v) => set("res", v)}
                  options={options(all.map((r) => r.resolution), t("search.filter.any_resolution"))}
                />
                <Pick
                  label={t("search.filter.indexer")}
                  value={indexer}
                  onChange={(v) => set("indexer", v)}
                  options={options(all.map((r) => r.indexer), t("search.filter.any_indexer"))}
                />
                <Pick
                  label={t("search.filter.size")}
                  value={size}
                  onChange={(v) => set("size", v)}
                  options={[
                    { value: ANY, label: t("search.filter.any_size") },
                    { value: "small", label: t("search.filter.size_small") },
                    { value: "medium", label: t("search.filter.size_medium") },
                    { value: "large", label: t("search.filter.size_large") },
                  ]}
                />
                {categories.length > 0 && (
                  <Pick
                    label={t("search.category")}
                    value={chosen ?? ""}
                    onChange={setCategory}
                    options={categories.map((c) => ({ value: c, label: c }))}
                  />
                )}
              </div>
              <p className="text-muted-foreground flex flex-wrap items-center gap-x-3 gap-y-1 text-xs" aria-live="polite">
                <span>{t("search.shown", { count: all.length, shown: shown.length })}</span>
                {cut && (
                  <>
                    <span>{t("search.cut", { limit })}</span>
                    <Button variant="link" size="sm" className="h-auto p-0 text-xs" onClick={() => set("limit", String(MOST))}>
                      {t("search.more", { limit: MOST })}
                    </Button>
                  </>
                )}
              </p>
              {shown.length === 0 ? (
                <Empty title={t("search.no_match")} />
              ) : (
                <Panel>
                  <ul className="divide-y">
                    {shown.map((r) => (
                      <li key={r.nzbUrl} className="flex flex-col gap-2 px-3 py-2.5 sm:flex-row sm:items-center sm:gap-3">
                        <div className="min-w-0 flex-1">
                          <div className="text-sm font-medium break-all">{r.title}</div>
                          <div className="text-muted-foreground text-xs">
                            {r.indexer} · {bytes(r.size)}
                            {r.posted && ` · ${date(Date.parse(r.posted))}`}
                          </div>
                          <div className="mt-1 flex flex-wrap gap-1 empty:hidden">
                            {r.availability === "available" && <Badge variant="outline">{t("search.badge.available")}</Badge>}
                            {r.language && <Badge variant="outline">{t("search.badge.language", { language: r.language })}</Badge>}
                            {r.subs && <Badge variant="outline">{t("search.badge.subs", { subs: r.subs })}</Badge>}
                            {known.has(jobName(r.title)) && !queued.has(r.nzbUrl) && (
                              <Badge variant="secondary">{t("search.badge.known")}</Badge>
                            )}
                          </div>
                        </div>
                        <div className="flex flex-wrap gap-2 sm:shrink-0">
                          <Button size="sm" variant="outline" onClick={() => setPreviewed(r)}>
                            <Eye /> {t("preview.action")}
                          </Button>
                          {queued.has(r.nzbUrl) ? (
                            <Button asChild size="sm" variant="outline">
                              <Link to="/queue">
                                <Check /> {t("search.queued")}
                              </Link>
                            </Button>
                          ) : (
                            <Button
                              size="sm"
                              variant="outline"
                              disabled={running.has(r.nzbUrl)}
                              onClick={() => (known.has(jobName(r.title)) ? setAgain(r) : enqueue.mutate(r))}
                            >
                              <Download /> {t("search.queue")}
                            </Button>
                          )}
                        </div>
                      </li>
                    ))}
                  </ul>
                </Panel>
              )}
            </>
          )}
        </>
      )}
      <ConfirmDialog
        open={again !== null}
        onOpenChange={(open) => !open && setAgain(null)}
        title={t("search.again.title")}
        message={t("search.again.message")}
        confirm={t("search.again.confirm")}
        variant="default"
        onConfirm={() => again && enqueue.mutate(again)}
      />
      <NzbPreviewDialog
        source={previewed && { url: previewed.nzbUrl, name: previewed.title }}
        onClose={() => setPreviewed(null)}
      />
    </div>
  );
}
