import { useQuery } from "@tanstack/react-query";
import { withBase } from "../base";
import { Download } from "lucide-react";
import { useTranslation } from "react-i18next";
import { api, body } from "../api/client";
import { stamp } from "../format";
import { Failure, Loading, Panel } from "../ui";
import { Button } from "@/components/ui/button";

/** The certificate HTTPS and the NNTP listener present, with its fingerprint and a download. */
export function TlsCertificate() {
  const { t } = useTranslation();
  const info = useQuery({ queryKey: ["tls"], queryFn: () => body(api.GET("/api/v1/tls")) });
  if (info.isPending) return <Loading />;
  if (info.isError) return <Failure error={info.error as Error} />;
  const c = info.data;
  return (
    <Panel className="space-y-3 p-4 text-sm">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-medium">{t("settings.tls.certificate.title")}</h3>
        <Button asChild size="sm" variant="outline">
          <a href={withBase("/api/v1/tls/certificate")} download="neodysk.pem">
            <Download className="size-4" /> {t("settings.tls.certificate.download")}
          </a>
        </Button>
      </div>
      <p className="text-muted-foreground">
        {c.source === "files" ? t("settings.tls.certificate.from_files") : t("settings.tls.certificate.generated")}
      </p>
      {c.error ? (
        <p className="text-destructive">
          {t("settings.tls.certificate.error")} <span lang="en">{c.error}</span>
        </p>
      ) : null}
      <dl className="grid gap-x-4 gap-y-2 sm:grid-cols-[max-content_1fr]">
        <dt className="text-muted-foreground">{t("settings.tls.certificate.fingerprint")}</dt>
        <dd className="font-mono text-xs break-all">{c.fingerprint_sha256}</dd>
        {c.names.length > 0 && (
          <>
            <dt className="text-muted-foreground">{t("settings.tls.certificate.names")}</dt>
            <dd className="font-mono text-xs break-all">{c.names.join(", ")}</dd>
          </>
        )}
        {c.not_after_ms != null && (
          <>
            <dt className="text-muted-foreground">{t("settings.tls.certificate.expires")}</dt>
            <dd>{stamp(c.not_after_ms)}</dd>
          </>
        )}
      </dl>
    </Panel>
  );
}
