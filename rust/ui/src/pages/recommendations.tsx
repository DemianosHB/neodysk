import { useQueryClient } from "@tanstack/react-query";
import { Loader2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { toast } from "sonner";
import { HttpError, type Schemas } from "../api/client";
import type { MessageKey } from "../i18n";
import { usePatchSettings, useRecommendations, useSettings } from "../settings";
import { Button } from "@/components/ui/button";
import { Empty, Failure, Loading, PageHeader, SettingsPanel, Status } from "../ui";

/** Rule id → message: the server-sent ids stay data, the shown text stays translated. */
const rules: Record<string, MessageKey> = {
  "arr.remove_unimportable.off": "recommendations.rules.arr.remove_unimportable.off",
  "imports.strm_probe.off": "recommendations.rules.imports.strm_probe.off",
  "network.max_connections.high": "recommendations.rules.network.max_connections.high",
  "network.max_connections.unset": "recommendations.rules.network.max_connections.unset",
  "numeric.value_below_default": "recommendations.rules.numeric.value_below_default",
  "numeric.value_too_high": "recommendations.rules.numeric.value_too_high",
  "provider.max_connections.high": "recommendations.rules.provider.max_connections.high",
};

/**
 * The server-computed best-practice recommendations, on a page of their own so they never
 * cover the settings. Enabling one is a deliberate, revision-checked `PATCH`; a stale
 * revision reloads.
 */
export function Recommendations() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const recs = useRecommendations();
  const settings = useSettings();
  const patch = usePatchSettings();
  const [applying, setApplying] = useState<number>();

  if (recs.isPending) return <Loading />;
  if (recs.isError) return <Failure error={recs.error as Error} />;

  const apply = (rec: Schemas["Recommendation"], index: number) => {
    if (!settings.data) return;
    setApplying(index);
    patch.mutate(
      { revision: settings.data.revision, changes: rec.changes },
      {
        onSuccess: () => {
          toast.success(t("recommendations.applied"));
          void client.invalidateQueries({ queryKey: ["settings", "recommendations"] });
        },
        onError: (error) => {
          if (error instanceof HttpError && error.status === 409) {
            toast.error(t("recommendations.stale"));
            void client.invalidateQueries({ queryKey: ["settings", "recommendations"] });
          } else {
            toast.error(t("recommendations.failed"));
          }
        },
        onSettled: () => setApplying(undefined),
      },
    );
  };

  return (
    <>
      <PageHeader title={t("recommendations.title")} description={t("recommendations.description")} />
      {recs.data.length === 0 ? (
        <Empty
          title={t("recommendations.empty.title")}
          action={
            <Button variant="outline" size="sm" asChild>
              <Link to="/settings">{t("recommendations.empty.action")}</Link>
            </Button>
          }
        >
          {t("recommendations.empty.hint")}
        </Empty>
      ) : (
        <div className="max-w-3xl">
          <SettingsPanel>
            {recs.data.map((rec, index) => (
              <div key={`${rec.id}-${index}`} className="flex flex-wrap items-start justify-between gap-x-6 gap-y-2">
                <div className="min-w-0 space-y-1">
                  <Status compact tone={rec.severity === "warning" ? "warning" : "primary"}>
                    {t(rec.severity === "warning" ? "recommendations.severity.warning" : "recommendations.severity.info")}
                  </Status>
                  <p className="text-sm">{t(rules[rec.id] ?? "recommendations.rules.unknown", rec.params)}</p>
                </div>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  disabled={patch.isPending || !settings.data}
                  onClick={() => apply(rec, index)}
                >
                  {applying === index && <Loader2 className="animate-spin" />}
                  {t("recommendations.enable")}
                </Button>
              </div>
            ))}
          </SettingsPanel>
        </div>
      )}
    </>
  );
}
