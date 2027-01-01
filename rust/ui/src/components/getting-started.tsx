import { useQuery } from "@tanstack/react-query";
import { Check, ChevronRight, Circle } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { api, body, type Schemas } from "../api/client";
import { Button } from "@/components/ui/button";
import { NotRefreshed, ReadFailure, useReadFailed } from "../ui";

const HIDDEN_KEY = "infinidysk.dismissed-getting-started";

type Step = Schemas["ChecklistStep"];

export function useChecklist() {
  return useQuery({
    queryKey: ["settings", "checklist"],
    queryFn: () => body(api.GET("/api/v1/settings/checklist")),
    // The mount, a provider connection and the first import change without a settings write.
    refetchInterval: (query) => (query.state.data?.used ? false : 30_000),
  });
}

/** The steps from a fresh install to the first file, until something was imported or played. */
export function GettingStarted() {
  const { t } = useTranslation();
  const [hidden, setHidden] = useState(() => localStorage.getItem(HIDDEN_KEY) === "true");
  const checklist = useChecklist();
  const list = checklist.data;
  const failed = useReadFailed(checklist);
  if (hidden) return null;
  if (!list) return failed ? <ReadFailure query={checklist} className="mb-6" /> : null;
  if (list.used) return null;

  const labels: Record<string, string> = {
    "setup.provider_configured": t("overview.start.provider"),
    "setup.provider_reachable": t("overview.start.reachable"),
    "setup.cache_writable": t("overview.start.cache"),
    "setup.mount": t("overview.start.mount"),
    "setup.arr_connected": t("overview.start.arr"),
    "setup.indexer_configured": t("overview.start.indexer"),
    "setup.profile_chosen": t("overview.start.profile"),
    "setup.addon_url_set": t("overview.start.addon_url"),
    "setup.first_success": t("overview.start.first"),
  };
  const row = (step: Step) => {
    const to = step.section ? `/settings/${step.section}` : step.id === "setup.mount" ? "/system" : "/queue";
    const text = labels[step.id] ?? step.id;
    return (
      <li key={step.id}>
        {step.done ? (
          <div className="text-muted-foreground flex items-center gap-3 px-4 py-2">
            <Check className="text-success size-4 shrink-0" aria-hidden />
            <span className="min-w-0 flex-1">{text}</span>
            <span className="sr-only">{t("overview.start.done")}</span>
          </div>
        ) : (
          <Link to={to} className="hover:bg-muted/50 flex items-center gap-3 px-4 py-2">
            <Circle className="text-muted-foreground size-4 shrink-0" aria-hidden />
            <span className="min-w-0 flex-1">{text}</span>
            <ChevronRight className="text-muted-foreground size-4 shrink-0" aria-hidden />
          </Link>
        )}
      </li>
    );
  };
  const arr = list.items.filter((s) => s.path === "arr");
  const streaming = list.items.filter((s) => s.path === "streaming");
  const last = list.items.filter((s) => s.id === "setup.first_success");
  const common = list.items.filter((s) => !s.path && s.id !== "setup.first_success");
  const group = (title: string, steps: Step[]) =>
    steps.length > 0 && (
      <>
        <h3 className="text-muted-foreground border-t px-4 pt-3 pb-1 text-xs font-medium">{title}</h3>
        <ul>{steps.map(row)}</ul>
      </>
    );
  return (
    <section aria-labelledby="getting-started" className="bg-card mb-6 rounded-lg border pb-1 text-sm">
      <div className="flex items-center justify-between gap-3 px-4 py-2.5">
        <h2 id="getting-started" className="font-medium">
          {t("overview.start.title")}
        </h2>
        <Button
          variant="ghost"
          size="sm"
          onClick={() => {
            localStorage.setItem(HIDDEN_KEY, "true");
            setHidden(true);
          }}
        >
          {t("overview.start.hide")}
        </Button>
      </div>
      <NotRefreshed query={checklist} className="px-4 py-2" />
      <ul className="border-t pt-1">{common.map(row)}</ul>
      {arr.some((s) => !s.done) && streaming.some((s) => !s.done) && <p className="border-t px-4 py-2 text-pretty">{t("overview.start.choose")}</p>}
      {group(t("overview.start.with_arr"), arr)}
      {group(t("overview.start.with_streaming"), streaming)}
      <ul className="border-t pt-1">{last.map(row)}</ul>
    </section>
  );
}
