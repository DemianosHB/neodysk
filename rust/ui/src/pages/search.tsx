import { useQuery } from "@tanstack/react-query";
import { Search as SearchIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { MessageKey } from "../i18n";
import { useSearchParams } from "react-router";
import { searchIndexers, type LeftOutReason, type SearchResult } from "../api/fork";
import { millis } from "../format";
import { useSettings } from "../settings";
import { Empty, Failure, Loading, PageHeader } from "../ui";
import { type Option, Pick, ResultRows, useCategory } from "./search-results";
import { TitleSearch } from "./titles";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";

/** How many results a search asks each indexer for, and the most the route gives. */
const FIRST = 100;
const MOST = 500;
/** The select value for "no filter"; the URL leaves the parameter out. */
const ANY = "*";

const GIB = 1024 ** 3;
const SIZES = { small: [0, 5], medium: [5, 20], large: [20, Infinity] } as const;

export function Search() {
  const { t } = useTranslation();
  const [sp, setSp] = useSearchParams();
  const titles = sp.get("mode") === "titles";
  return (
    <div className="flex flex-col gap-6">
      <PageHeader title={t("search.title")} description={t("search.description")} tab={[t("search.title")]} />
      <ToggleGroup
        type="single"
        variant="outline"
        aria-label={t("titles.mode.label")}
        value={titles ? "titles" : "releases"}
        // A second press on the chosen mode gives "": it stays.
        onValueChange={(v) => v && setSp(v === "titles" ? { mode: v } : {})}
      >
        <ToggleGroupItem value="releases">{t("titles.mode.releases")}</ToggleGroupItem>
        <ToggleGroupItem value="titles">{t("titles.mode.titles")}</ToggleGroupItem>
      </ToggleGroup>
      {titles ? <TitleSearch /> : <ReleaseSearch />}
    </div>
  );
}

// t("search.left_out.group")
const FIELDS: Record<string, MessageKey> = {
  resolution: "settings.profiles.rules.resolution",
  source: "settings.profiles.rules.source",
  hdr: "settings.profiles.rules.hdr",
  videoCodec: "settings.profiles.rules.video_codec",
  audio: "settings.profiles.rules.audio",
  group: "search.left_out.group",
};

/** The releases the profile's rules dropped, each with why. */
function LeftOut({ results }: { results: (SearchResult & { reason: LeftOutReason })[] }) {
  const { t } = useTranslation();
  if (results.length === 0) return null;
  const why = (reason: LeftOutReason) => {
    switch (reason.rule) {
      case "excluded":
        return t("search.left_out.excluded", { rule: `${t(FIELDS[reason.field]!)}: ${reason.value}` });
      case "notRequired":
        return t("search.left_out.not_required", { rule: t(FIELDS[reason.field]!) });
      case "tooSmall":
        return t("search.left_out.too_small");
      case "tooLarge":
        return t("search.left_out.too_large");
      case "overLimit":
        return t("search.left_out.over_limit");
      case "belowScore":
        return t("search.left_out.below_score", { score: reason.score });
    }
  };
  return (
    <details className="text-sm">
      <summary className="text-muted-foreground cursor-pointer">{t("search.left_out.title", { count: results.length })}</summary>
      <ul className="mt-2 space-y-2">
        {results.map((r) => (
          <li key={r.nzbUrl} className="rounded-md border px-3 py-2">
            <div className="break-all">{r.title}</div>
            <div className="text-muted-foreground text-xs">
              {r.indexer} · {why(r.reason)}
            </div>
          </li>
        ))}
      </ul>
    </details>
  );
}

function ReleaseSearch() {
  const { t } = useTranslation();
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
  const { categories, chosen, setCategory } = useCategory();

  const settings = useSettings().data?.settings;
  const profiles = settings?.profiles.profiles ?? [];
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
          <LeftOut results={query.data.leftOut ?? []} />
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
              <ResultRows results={shown} category={chosen} empty={<Empty title={t("search.no_match")} />} />
            </>
          )}
        </>
      )}
    </div>
  );
}
