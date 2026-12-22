import { useMutation, useQuery } from "@tanstack/react-query";
import { Download, Eye, Search as SearchIcon } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useNavigate, useSearchParams } from "react-router";
import { toast } from "sonner";
import { enqueueFromUrl, searchIndexers, type SearchResult } from "../api/fork";
import { NzbPreviewDialog } from "../nzb-preview";
import { bytes, date, millis } from "../format";
import { Empty, Failure, Loading, Panel, PageHeader } from "../ui";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

export function Search() {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const [sp, setSp] = useSearchParams();
  const q = sp.get("q")?.trim() ?? "";
  const [input, setInput] = useState(q);
  const [previewed, setPreviewed] = useState<SearchResult | null>(null);

  const query = useQuery({
    queryKey: ["search-indexers", q],
    queryFn: () => searchIndexers(q, 100),
    enabled: q !== "",
  });

  const queue = useMutation({
    mutationFn: (r: SearchResult) => enqueueFromUrl(r.nzbUrl, r.title),
    onSuccess: ({ ids, error }) => {
      if (ids.length === 0) {
        toast.error(t("search.toast.rejected"), { description: error ? <span lang="en">{error}</span> : undefined });
        return;
      }
      toast.success(t("search.toast.queued"), {
        action: { label: t("search.toast.view_queue"), onClick: () => navigate("/queue") },
      });
    },
    onError: (e) => toast.error((e as Error).message),
  });

  return (
    <div className="flex flex-col gap-6">
      <PageHeader
        title={t("search.title")}
        description={t("search.description")}
        tab={[t("search.title")]}
      />
      <form
        className="flex gap-2"
        onSubmit={(e) => {
          e.preventDefault();
          const next = new URLSearchParams(sp);
          const v = input.trim();
          if (v) next.set("q", v);
          else next.delete("q");
          setSp(next);
        }}
      >
        <Input
          value={input}
          onChange={(e) => setInput(e.target.value)}
          placeholder={t("search.placeholder")}
          aria-label={t("search.aria")}
          className="min-w-0 flex-1"
          autoFocus
        />
        <Button type="submit" disabled={query.isFetching}>
          {query.isFetching ? t("search.searching") : <><SearchIcon /> {t("search.submit")}</>}
        </Button>
      </form>

      {q === "" && (
        <Empty title={t("search.empty.title")}>{t("search.empty.body")}</Empty>
      )}
      {query.isPending && q !== "" && <Loading />}
      {query.isError && <Failure error={query.error as Error} />}
      {query.data && (
        <>
          <div className="flex flex-wrap gap-2">
            {query.data.indexers.map((i) => (
              <Badge key={i.name} variant={i.ok ? "default" : "destructive"}>
                {i.ok
                  ? t("search.indexer.results", { name: i.name, count: i.resultCount, time: millis(i.elapsedMs) })
                  : t("search.indexer.failed", { name: i.name, time: millis(i.elapsedMs) })}
                {i.error ? <span lang="en"> — {i.error}</span> : null}
              </Badge>
            ))}
          </div>
          {query.data.results.length === 0 ? (
            <Empty title={t("search.no_results", { query: q })} />
          ) : (
            <Panel>
              <ul className="divide-y">
                {query.data.results.map((r) => (
                  <li key={r.nzbUrl} className="flex items-center gap-3 px-3 py-2.5">
                    <div className="min-w-0 flex-1">
                      <div className="truncate text-sm font-medium" title={r.title}>
                        {r.title}
                      </div>
                      <div className="text-muted-foreground text-xs">
                        {r.indexer} · {bytes(r.size)}
                        {r.posted && ` · ${date(Date.parse(r.posted))}`}
                      </div>
                    </div>
                    <Button
                      size="sm"
                      variant="outline"
                      className="shrink-0"
                      onClick={() => setPreviewed(r)}
                    >
                      <Eye /> {t("preview.action")}
                    </Button>
                    <Button
                      size="sm"
                      variant="outline"
                      className="shrink-0"
                      disabled={queue.isPending}
                      onClick={() => queue.mutate(r)}
                    >
                      <Download /> {t("search.queue")}
                    </Button>
                  </li>
                ))}
              </ul>
            </Panel>
          )}
        </>
      )}
      <NzbPreviewDialog
        source={previewed && { url: previewed.nzbUrl, name: previewed.title }}
        onClose={() => setPreviewed(null)}
      />
    </div>
  );
}
