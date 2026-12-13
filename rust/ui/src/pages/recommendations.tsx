import { useQueryClient } from "@tanstack/react-query";
import { Check, ExternalLink, Loader2, RefreshCw } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { toast } from "sonner";
import { HttpError, type Schemas } from "../api/client";
import type { MessageKey } from "../i18n";
import { openFindings, usePatchSettings, useRecommendations, useSettings } from "../settings";
import { Button } from "@/components/ui/button";
import { Empty, Failure, Loading, PageHeader, SettingsPanel, Status } from "../ui";

type Finding = Schemas["Recommendation"];

/** Rule id → message: the server-sent ids stay data, the shown text stays translated. */
const rules: Record<string, MessageKey> = {
  "arr.remove_unimportable.off": "recommendations.rules.arr.remove_unimportable.off",
  "imports.strm_probe.off": "recommendations.rules.imports.strm_probe.off",
  "network.max_connections.high": "recommendations.rules.network.max_connections.high",
  "network.max_connections.unset": "recommendations.rules.network.max_connections.unset",
  "numeric.value_below_default": "recommendations.rules.numeric.value_below_default",
  "numeric.value_too_high": "recommendations.rules.numeric.value_too_high",
  "performance.memory_budget": "recommendations.rules.performance.memory_budget",
  "provider.max_connections.high": "recommendations.rules.provider.max_connections.high",
  "provider.pipeline_depth.high": "recommendations.rules.provider.pipeline_depth.high",
  "provider.tls.off": "recommendations.rules.provider.tls.off",
  "providers.no_backup": "recommendations.rules.providers.no_backup",
  "providers.same_backbone": "recommendations.rules.providers.same_backbone",
  "providers.same_priority": "recommendations.rules.providers.same_priority",
  "security.auth_api_key.empty": "recommendations.rules.security.auth_api_key.empty",
  "security.auth_mode.open": "recommendations.rules.security.auth_mode.open",
  "security.local_login.off": "recommendations.rules.security.local_login.off",
  "security.sab_api_key.empty": "recommendations.rules.security.sab_api_key.empty",
  "security.webdav_password.empty": "recommendations.rules.security.webdav_password.empty",
  "setup.addon_url_set": "recommendations.rules.setup.addon_url_set",
  "setup.cache_writable": "recommendations.rules.setup.cache_writable",
  "setup.indexer_configured": "recommendations.rules.setup.indexer_configured",
  "setup.profile_chosen": "recommendations.rules.setup.profile_chosen",
  "setup.provider_configured": "recommendations.rules.setup.provider_configured",
  "setup.provider_reachable": "recommendations.rules.setup.provider_reachable",
};

/** The button text of each action, so "Reset to default" never reads "Enable". */
const actions: Record<Finding["action"], MessageKey> = {
  enable: "recommendations.action.enable",
  reset: "recommendations.action.reset",
  set: "recommendations.action.set",
  open: "recommendations.action.open",
};

/** The groups in page order. */
const areas: { area: Finding["area"]; title: MessageKey }[] = [
  { area: "setup", title: "recommendations.area.setup" },
  { area: "security", title: "recommendations.area.security" },
  { area: "providers", title: "recommendations.area.providers" },
  { area: "performance", title: "recommendations.area.performance" },
  { area: "other", title: "recommendations.area.other" },
];

/** `maintenance.unread_days` → `maintenance › unread days`: a setting path read as words. */
function readablePath(path: unknown): unknown {
  return typeof path === "string" ? path.replaceAll("_", " ").split(".").join(" › ") : path;
}

/**
 * The server-computed best-practice recommendations, on a page of their own so they never
 * cover the settings. Applying one is a deliberate, revision-checked `PATCH`; a stale
 * revision reloads.
 */
export function Recommendations() {
  const { t, i18n } = useTranslation();
  const client = useQueryClient();
  const recs = useRecommendations();
  const settings = useSettings();
  const patch = usePatchSettings();
  const [applying, setApplying] = useState<string>();

  if (recs.isPending) return <Loading />;
  if (recs.isError) return <Failure error={recs.error as Error} />;

  const refresh = () => client.invalidateQueries({ queryKey: ["settings", "recommendations"] });

  const apply = (rec: Finding) => {
    if (!settings.data) return;
    setApplying(rec.key);
    patch.mutate(
      { revision: settings.data.revision, changes: rec.changes },
      {
        onSuccess: () => {
          toast.success(t("recommendations.applied"));
          void refresh();
        },
        onError: (error) => {
          if (error instanceof HttpError && error.status === 409) {
            toast.error(t("recommendations.stale"));
            void refresh();
          } else {
            // The server says which value it refused; show it instead of a bare failure.
            toast.error(t("recommendations.failed", { message: error.message }));
          }
        },
        onSettled: () => setApplying(undefined),
      },
    );
  };

  const text = (rec: Finding) => {
    const params = { ...rec.params, path: readablePath(rec.params.path) };
    return t(rules[rec.id] ?? "recommendations.rules.unknown", params);
  };

  const open = openFindings(recs.data);
  const checked = new Date(recs.dataUpdatedAt).toLocaleTimeString(i18n.language, { timeStyle: "short" });
  const checkAgain = (
    <div className="flex items-center gap-3">
      <span className="text-xs text-muted-foreground">{t("recommendations.checked", { time: checked })}</span>
      <Button type="button" variant="outline" size="sm" disabled={recs.isFetching} onClick={() => void refresh()}>
        {recs.isFetching ? <Loader2 className="animate-spin" /> : <RefreshCw />}
        {t("recommendations.check_again")}
      </Button>
    </div>
  );

  return (
    <>
      <PageHeader title={t("recommendations.title")} description={t("recommendations.description")}>
        {checkAgain}
      </PageHeader>
      {recs.data.length === 0 && (
        <Empty
          title={t("recommendations.empty.title")}
          action={
            <Button variant="outline" size="sm" asChild>
              <Link to="/settings">{t("recommendations.empty.action")}</Link>
            </Button>
          }
        >
          {t("recommendations.empty.hint", { time: checked })}
        </Empty>
      )}
      <div className="max-w-3xl space-y-6">
        {areas.map(({ area, title }) => {
          const group = recs.data.filter((rec) => rec.area === area);
          if (group.length === 0) return null;
          return (
            <section key={area} aria-labelledby={`recommendations-${area}`} className="space-y-2">
              <h2 id={`recommendations-${area}`} className="text-sm font-medium text-muted-foreground">
                {t(title)}
              </h2>
              <SettingsPanel>
                {group.map((rec) => {
                  const finding = text(rec);
                  return (
                    <div key={rec.key} className="flex flex-wrap items-start justify-between gap-x-6 gap-y-2">
                      <div className="min-w-0 space-y-1">
                        {rec.satisfied ? (
                          <Status compact tone="success">
                            <Check className="size-3.5" aria-hidden />
                            {t("recommendations.severity.done")}
                          </Status>
                        ) : (
                          <Status compact tone={rec.severity === "warning" ? "warning" : "primary"}>
                            {t(rec.severity === "warning" ? "recommendations.severity.warning" : "recommendations.severity.info")}
                          </Status>
                        )}
                        <p className="text-sm">{finding}</p>
                      </div>
                      <div className="flex shrink-0 flex-wrap gap-2">
                        {rec.section && (
                          <Button variant="ghost" size="sm" asChild>
                            <Link to={`/settings/${rec.section}`} aria-label={t("recommendations.open_aria", { finding })}>
                              <ExternalLink />
                              {t("recommendations.action.open")}
                            </Link>
                          </Button>
                        )}
                        {!rec.satisfied && rec.action !== "open" && (
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            aria-label={t("recommendations.apply_aria", { finding })}
                            disabled={patch.isPending || !settings.data}
                            onClick={() => apply(rec)}
                          >
                            {applying === rec.key && <Loader2 className="animate-spin" />}
                            {t(actions[rec.action], rec.params)}
                          </Button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </SettingsPanel>
            </section>
          );
        })}
      </div>
    </>
  );
}
