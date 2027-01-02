import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Check, Download, Eye } from "lucide-react";
import { type ReactNode, useState } from "react";
import { useTranslation } from "react-i18next";
import { Link, useNavigate } from "react-router";
import { toast } from "sonner";
import { api, body } from "../api/client";
import { enqueueFromUrl, type SearchResult } from "../api/fork";
import { NzbPreviewDialog } from "../nzb-preview";
import { bytes, date } from "../format";
import { useSettings } from "../settings";
import { ConfirmDialog, Panel } from "../ui";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

/** How far back the history is read to tell that a release was queued before. */
const HISTORY = 500;

export type Option = { value: string; label: string };

export function Pick({ label, value, onChange, options }: { label: string; value: string; onChange: (v: string) => void; options: Option[] }) {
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

/** The category a queued release goes to: the pick, else the first one set up. */
export function useCategory() {
  const [category, setCategory] = useState<string>();
  const settings = useSettings().data?.settings;
  // Radix Select throws on an empty item value, so blanks never reach it.
  const categories = settings
    ? [...new Set([settings.sab.manual_category, ...settings.sab.categories].map((c) => c.trim()).filter(Boolean))]
    : [];
  return { categories, chosen: category ?? categories[0], setCategory };
}

/**
 * The releases of a search, with preview and queue. Keep it mounted while the list is
 * filtered, so what was queued stays marked; `empty` shows in place of an empty list.
 */
export function ResultRows({ results, category, empty }: { results: SearchResult[]; category: string | undefined; empty: ReactNode }) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  const client = useQueryClient();
  const [previewed, setPreviewed] = useState<SearchResult | null>(null);
  const [again, setAgain] = useState<SearchResult | null>(null);
  const [running, setRunning] = useState<ReadonlySet<string>>(new Set());
  const [queued, setQueued] = useState<ReadonlySet<string>>(new Set());
  const queue = useQuery({ queryKey: ["queue"], queryFn: () => body(api.GET("/api/v1/queue")) });
  const history = useQuery({
    queryKey: ["history", { limit: HISTORY }],
    queryFn: () => body(api.GET("/api/v1/history", { params: { query: { limit: HISTORY } } })),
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
    mutationFn: (r: SearchResult) => enqueueFromUrl(r.nzbUrl, r.title, category),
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


  return (
    <>
      {results.length === 0 ? (
        empty
      ) : (
      <Panel>
        <ul className="divide-y">
          {results.map((r) => (
            <li key={r.nzbUrl} className="flex flex-col gap-2 px-3 py-2.5 sm:flex-row sm:items-center sm:gap-3">
              <div className="min-w-0 flex-1">
                <div className="text-sm font-medium break-all">{r.title}</div>
                <div className="text-muted-foreground text-xs">
                  {r.indexer} · {bytes(r.size)}
                  {r.posted && ` · ${date(Date.parse(r.posted))}`}
                </div>
                <div className="mt-1 flex flex-wrap gap-1 empty:hidden">
                  {r.indexers && <Badge variant="outline">{t("search.badge.indexers", { count: r.indexers })}</Badge>}
                  {r.score != null && (
                    <Badge variant="outline" title={r.matched?.join(", ")}>
                      {t("search.score", { score: r.score })}
                    </Badge>
                  )}
                  {r.matched?.map((name, i) => (
                    <Badge key={i} variant="secondary">{name}</Badge>
                  ))}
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
    </>
  );
}
