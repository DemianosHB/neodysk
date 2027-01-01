import { useQueryClient } from "@tanstack/react-query";
import { Check, ExternalLink, Loader2, RefreshCw, Undo2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { toast } from "sonner";
import { HttpError, type Schemas } from "../api/client";
import type { MessageKey } from "../i18n";
import { combineFindings, mergeChanges } from "../recommendations";
import { openFindings, type SettingsView, useIgnoreFinding, usePatchSettings, useRecommendations, useSettings, useUnignoreFinding } from "../settings";
import { Button } from "@/components/ui/button";
import { Empty, Loading, NotRefreshed, PageHeader, ReadFailure, SettingsPanel, Status } from "../ui";

type Finding = Schemas["Recommendation"];

/** Rule id → message: the server-sent ids stay data, the shown text stays translated. */
const rules: Record<string, MessageKey> = {
  "arr.remove_unimportable.off": "recommendations.rules.arr.remove_unimportable.off",
  "imports.strm_probe.off": "recommendations.rules.imports.strm_probe.off",
  "media_servers.full_scan": "recommendations.rules.media_servers.full_scan",
  "media_servers.incomplete": "recommendations.rules.media_servers.incomplete",
  "network.max_connections.high": "recommendations.rules.network.max_connections.high",
  "network.max_connections.unset": "recommendations.rules.network.max_connections.unset",
  "notifications.webhook_incomplete": "recommendations.rules.notifications.webhook_incomplete",
  "numeric.value_too_high": "recommendations.rules.numeric.value_too_high",
  "numeric.value_too_low": "recommendations.rules.numeric.value_too_low",
  "performance.memory_budget": "recommendations.rules.performance.memory_budget",
  "provider.max_connections.high": "recommendations.rules.provider.max_connections.high",
  "provider.pipeline_depth.high": "recommendations.rules.provider.pipeline_depth.high",
  "provider.quota.low": "recommendations.rules.provider.quota.low",
  "provider.tls.off": "recommendations.rules.provider.tls.off",
  "providers.no_backup": "recommendations.rules.providers.no_backup",
  "providers.same_backbone": "recommendations.rules.providers.same_backbone",
  "providers.same_priority": "recommendations.rules.providers.same_priority",
  "security.addon_profile_tokens.shared": "recommendations.rules.security.addon_profile_tokens.shared",
  "security.admin_totp.off": "recommendations.rules.security.admin_totp.off",
  "security.backup_remote.unencrypted": "recommendations.rules.security.backup_remote.unencrypted",
  "security.auth_api_key.empty": "recommendations.rules.security.auth_api_key.empty",
  "security.auth_mode.local": "recommendations.rules.security.auth_mode.local",
  "security.auth_mode.open": "recommendations.rules.security.auth_mode.open",
  "security.headers.off": "recommendations.rules.security.headers.off",
  "security.ip_block.off": "recommendations.rules.security.ip_block.off",
  "security.login_alert.off": "recommendations.rules.security.login_alert.off",
  "security.local_login.off": "recommendations.rules.security.local_login.off",
  "security.oidc_user_role.same": "recommendations.rules.security.oidc_user_role.same",
  "security.nntp_plaintext.on": "recommendations.rules.security.nntp_plaintext.on",
  "security.sab_api_key.empty": "recommendations.rules.security.sab_api_key.empty",
  "security.webdav_password.empty": "recommendations.rules.security.webdav_password.empty",
  "setup.addon_url_set": "recommendations.rules.setup.addon_url_set",
  "search.merge_identical_releases.off": "recommendations.rules.search.merge_identical_releases.off",
  "setup.cache_writable": "recommendations.rules.setup.cache_writable",
  "setup.indexer_configured": "recommendations.rules.setup.indexer_configured",
  "setup.profile_chosen": "recommendations.rules.setup.profile_chosen",
  "setup.provider_configured": "recommendations.rules.setup.provider_configured",
  "setup.provider_reachable": "recommendations.rules.setup.provider_reachable",
  "watchlists.decline_given_up.on": "recommendations.rules.watchlists.decline_given_up.on",
  "watchlists.user_profile.missing": "recommendations.rules.watchlists.user_profile.missing",
  "watchlists.preflight.off": "recommendations.rules.watchlists.preflight.off",
  "watchlists.profile_4k.same": "recommendations.rules.watchlists.profile_4k.same",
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
  const ignore = useIgnoreFinding();
  const unignore = useUnignoreFinding();
  const [applying, setApplying] = useState<string>();

  if (!recs.data)
    return (
      <>
        <PageHeader title={t("recommendations.title")} description={t("recommendations.description")} />
        <ReadFailure query={recs} />
        {!recs.error && <Loading />}
      </>
    );

  const refresh = () => client.invalidateQueries({ queryKey: ["settings", "recommendations"] });

  /** Saves `changes` at the current revision; `undo` puts the old values back from the toast. */
  const save = (key: string, changes: Finding["changes"], undo?: Finding["undo"]) => {
    // Read at click time: an undo runs after the apply it undoes saved a new revision.
    const latest = client.getQueryData<SettingsView>(["settings"]) ?? settings.data;
    if (!latest) return;
    setApplying(key);
    patch.mutate(
      { revision: latest.revision, changes },
      {
        onSuccess: (view) => {
          if (undo) {
            toast.success(t("recommendations.applied"), {
              action: {
                label: (
                  <span className="inline-flex items-center gap-1">
                    <Undo2 className="size-3.5" aria-hidden />
                    {t("recommendations.undo")}
                  </span>
                ),
                onClick: () => save(`undo:${key}`, undo),
              },
            });
          } else {
            toast.success(t("recommendations.undone"));
          }
          // The view just saved carries the revision the undo needs.
          client.setQueryData(["settings"], view);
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
  const apply = (rec: Finding) => save(rec.key, rec.changes, rec.undo);

  const text = (rec: Finding) => {
    const params = { ...rec.params, path: readablePath(rec.params.path) };
    return t(rules[rec.id] ?? "recommendations.rules.unknown", params);
  };

  const safe = openFindings(recs.data).filter((rec) => rec.safe && rec.action !== "open");
  const applySafe = () =>
    save(
      "safe",
      combineFindings(safe),
      mergeChanges(safe.map((rec) => rec.undo).reverse()),
    );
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
      <NotRefreshed query={recs} className="mb-4" />
      {safe.length > 1 && (
        <div className="mb-4 flex max-w-3xl flex-wrap items-center justify-between gap-3 rounded-lg border px-4 py-3">
          <p className="text-sm">{t("recommendations.safe.hint", { count: safe.length })}</p>
          <Button type="button" size="sm" className="h-auto min-h-7 max-w-full whitespace-normal" disabled={patch.isPending || !settings.data} onClick={applySafe}>
            {applying === "safe" && <Loader2 className="animate-spin" />}
            {t("recommendations.safe.apply", { count: safe.length })}
          </Button>
        </div>
      )}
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
                        {rec.preview.length > 0 && (
                          <ul className="space-y-0.5 text-xs text-muted-foreground">
                            {rec.preview.map((change) => (
                              <li key={change.path} className="font-mono">
                                {change.path}: {String(change.before)} → {String(change.after)}
                              </li>
                            ))}
                          </ul>
                        )}
                      </div>
                      <div className="flex flex-wrap gap-2 sm:shrink-0">
                        {rec.section && (
                          <Button variant="ghost" size="sm" asChild>
                            <Link to={`/settings/${rec.section}`} aria-label={t("recommendations.open_aria", { finding })}>
                              <ExternalLink />
                              {t("recommendations.action.open")}
                            </Link>
                          </Button>
                        )}
                        {rec.ignored && (
                          <Button
                            type="button"
                            variant="ghost"
                            size="sm"
                            disabled={unignore.isPending}
                            aria-label={t("recommendations.unignore_aria", { finding })}
                            onClick={() => unignore.mutate(rec.key)}
                          >
                            {t("recommendations.unignore")}
                          </Button>
                        )}
                        {!rec.satisfied && !rec.ignored && (
                          <>
                            <Button
                              type="button"
                              variant="ghost"
                              size="sm"
                              disabled={ignore.isPending}
                              aria-label={t("recommendations.snooze_aria", { finding })}
                              onClick={() => ignore.mutate({ key: rec.key, days: 7 })}
                            >
                              {t("recommendations.snooze")}
                            </Button>
                            <Button
                              type="button"
                              variant="ghost"
                              size="sm"
                              disabled={ignore.isPending}
                              aria-label={t("recommendations.ignore_aria", { finding })}
                              onClick={() => ignore.mutate({ key: rec.key })}
                            >
                              {t("recommendations.ignore")}
                            </Button>
                          </>
                        )}
                        {!rec.satisfied && !rec.ignored && rec.action !== "open" && (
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
