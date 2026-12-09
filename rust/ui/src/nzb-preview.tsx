import { useQuery } from "@tanstack/react-query";
import { Loader2, ScanSearch } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { api, body, type Schemas } from "./api/client";
import { bytes } from "./format";
import type { MessageKey } from "./i18n";
import { Failure, Panel } from "./ui";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

/** An NZB to preview: an uploaded file, or an NZB URL to fetch as `addurl` would. */
export type PreviewSource = { file: File } | { url: string; name?: string };

const encryptionLabels: Record<Schemas["InspectEncryption"], MessageKey> = {
  none: "preview.encryption.none",
  data: "preview.encryption.data",
  headers: "preview.encryption.headers",
  unknown: "preview.encryption.unknown",
};

const accessLabels: Record<Schemas["InspectAccess"], MessageKey> = {
  plain: "preview.access.plain",
  password_required: "preview.access.password_required",
  password_validated: "preview.access.password_validated",
  unsupported: "preview.access.unsupported",
  unknown: "preview.access.unknown",
};

const warningLabels: Record<Schemas["InspectWarning"], MessageKey> = {
  password_not_validated: "preview.warnings.password_not_validated",
  limit_exceeded: "preview.warnings.limit_exceeded",
  nested_archive_opaque: "preview.warnings.nested_archive_opaque",
};

/** Reads `source`; `probe` also samples article availability over the providers. */
function read(source: PreviewSource, probe: boolean): Promise<Schemas["NzbPreview"]> {
  const form = new FormData();
  if ("file" in source) form.append("nzb", source.file);
  else {
    form.append("url", source.url);
    if (source.name) form.append("name", source.name);
  }
  return body(
    api.POST("/api/v1/nzb/preview", {
      params: { query: probe ? { probe: "1" } : {} },
      body: {} as Schemas["PreviewUpload"],
      bodySerializer: () => form,
    }),
  );
}

/** What the report says about one NZB, without queueing it. */
function Report({ report }: { report: Schemas["NzbPreview"] }) {
  const { t } = useTranslation();
  const availability = report.availability;
  return (
    <div className="space-y-4">
      <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-sm">
        <dt className="text-muted-foreground">{t("preview.name")}</dt>
        <dd className="min-w-0 truncate" title={report.name}>
          {report.name}
        </dd>
        <dt className="text-muted-foreground">{t("preview.declared_bytes")}</dt>
        <dd>{bytes(report.declared_bytes)}</dd>
        <dt className="text-muted-foreground">{t("preview.files")}</dt>
        <dd>{t("preview.file.count", { count: report.files.length })}</dd>
      </dl>
      {report.diagnostics.failure && (
        <p className="text-destructive text-xs">
          {t("preview.failure", { message: report.diagnostics.failure.message })}
        </p>
      )}
      {!report.manifest_complete && <p className="text-warning-text text-xs">{t("preview.incomplete")}</p>}
      {report.diagnostics.warnings.map((warning) => (
        <p key={warning} className="text-warning-text text-xs">
          {t(warningLabels[warning])}
        </p>
      ))}
      {report.diagnostics.missing_first_segments.length > 0 && (
        <p className="text-warning-text text-xs">
          {t("preview.missing_first_segments", { files: report.diagnostics.missing_first_segments.join(", ") })}
        </p>
      )}
      <Panel>
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>{t("preview.file.name")}</TableHead>
              <TableHead className="text-right">{t("preview.file.size")}</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {report.files.map((file) => (
              <TableRow key={`${file.raw_path}-${file.archive_set_id ?? "posted"}`}>
                <TableCell className="max-w-0 truncate" title={file.raw_path}>
                  {file.planned_name}
                </TableCell>
                <TableCell className="text-right whitespace-nowrap">
                  {file.size_bytes === null ? "—" : bytes(file.size_bytes)}
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      </Panel>
      <div className="space-y-1">
        <p className="text-sm font-medium">{t("preview.archives.title")}</p>
        {report.archives.length === 0 ? (
          <p className="text-muted-foreground text-xs">{t("preview.archives.none")}</p>
        ) : (
          <Panel>
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>{t("preview.archives.type")}</TableHead>
                  <TableHead>{t("preview.archives.encryption")}</TableHead>
                  <TableHead>{t("preview.archives.access")}</TableHead>
                  <TableHead>{t("preview.archives.streamable")}</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {report.archives.map((archive) => (
                  <TableRow key={archive.archive_set_id}>
                    <TableCell>{archive.archive_type}</TableCell>
                    <TableCell>{t(encryptionLabels[archive.encryption])}</TableCell>
                    <TableCell>{t(accessLabels[archive.content_access])}</TableCell>
                    <TableCell>
                      {archive.stream_supported === null
                        ? t("preview.value.unknown")
                        : archive.stream_supported
                          ? t("preview.value.yes")
                          : t("preview.value.no")}
                    </TableCell>
                  </TableRow>
                ))}
              </TableBody>
            </Table>
          </Panel>
        )}
      </div>
      {availability && (
        <div className="space-y-1 text-xs">
          <p className="text-sm font-medium">{t("preview.availability.title")}</p>
          <p>{t("preview.availability.articles", { count: availability.articles })}</p>
          {availability.missing_files.length === 0 && availability.unanswered_files.length === 0 && (
            <p className="text-success-text">{t("preview.availability.complete")}</p>
          )}
          {availability.missing_files.length > 0 && (
            <p className="text-destructive">
              {t("preview.availability.missing", { files: availability.missing_files.join(", ") })}
            </p>
          )}
          {availability.unanswered_files.length > 0 && (
            <p className="text-warning-text">
              {t("preview.availability.unanswered", { files: availability.unanswered_files.join(", ") })}
            </p>
          )}
          {availability.truncated && <p className="text-warning-text">{t("preview.availability.truncated")}</p>}
        </div>
      )}
    </div>
  );
}

/** The report of `source`, or nothing while it is closed. The availability sample runs only when asked. */
export function NzbPreviewDialog({ source, onClose }: { source: PreviewSource | null; onClose: () => void }) {
  const { t } = useTranslation();
  const [probe, setProbe] = useState(false);
  const preview = useQuery({
    queryKey: ["nzb-preview", source, probe],
    queryFn: () => read(source as PreviewSource, probe),
    enabled: source !== null,
    retry: false,
    staleTime: 300_000,
  });
  const report = preview.data;
  return (
    <Dialog open={source !== null} onOpenChange={(open) => !open && onClose()}>
      <DialogContent className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t("preview.title")}</DialogTitle>
          <DialogDescription>{t("preview.description")}</DialogDescription>
        </DialogHeader>
        <div className="max-h-[60vh] overflow-y-auto">
          {preview.isPending && (
            <p className="text-muted-foreground flex items-center gap-2 text-sm">
              <Loader2 className="animate-spin" />
              {t("preview.loading")}
            </p>
          )}
          {preview.isError && <Failure error={preview.error as Error} />}
          {report && <Report report={report} />}
          {report && !report.availability && (
            <p className="text-muted-foreground mt-4 text-xs">{t("preview.availability.hint")}</p>
          )}
        </div>
        <DialogFooter>
          {report && !report.availability && (
            <Button variant="outline" disabled={preview.isFetching} onClick={() => setProbe(true)}>
              {preview.isFetching ? <Loader2 className="animate-spin" /> : <ScanSearch />}
              {t("preview.availability.probe")}
            </Button>
          )}
          <Button onClick={onClose}>{t("common.close")}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
