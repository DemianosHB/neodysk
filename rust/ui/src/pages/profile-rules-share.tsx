import { Copy, Download, Upload } from "lucide-react";
import { useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import type { ProfileRules } from "../api/fork";
import type { MessageKey } from "../i18n";
import { changedRules, describeRule, exportRules, readRules, type ImportProblem } from "../lib/rules-share";
import { copyText } from "../settings";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Textarea } from "@/components/ui/textarea";

// t("search.left_out.group") t("settings.profiles.rules.share.movie_size") t("settings.profiles.rules.share.episode_size")
const LABELS: Record<keyof ProfileRules, MessageKey> = {
  resolution: "settings.profiles.rules.resolution",
  source: "settings.profiles.rules.source",
  hdr: "settings.profiles.rules.hdr",
  videoCodec: "settings.profiles.rules.video_codec",
  audio: "settings.profiles.rules.audio",
  group: "search.left_out.group",
  movieSize: "settings.profiles.rules.share.movie_size",
  episodeSize: "settings.profiles.rules.share.episode_size",
  sortOrder: "settings.profiles.rules.sort.title",
  maxPerResolution: "settings.profiles.rules.per_resolution",
  patterns: "settings.profiles.rules.patterns.title",
  minScore: "settings.profiles.rules.patterns.minimum",
};

// t("settings.profiles.rules.share.problem.json") t("settings.profiles.rules.share.problem.kind") t("settings.profiles.rules.share.problem.version") t("settings.profiles.rules.share.problem.fields")
const PROBLEMS: Record<ImportProblem, MessageKey> = {
  json: "settings.profiles.rules.share.problem.json",
  kind: "settings.profiles.rules.share.problem.kind",
  version: "settings.profiles.rules.share.problem.version",
  fields: "settings.profiles.rules.share.problem.fields",
};

/** The text pasted or loaded, and what taking it over would change. */
function Import({ rules, onImport, onClose }: { rules: ProfileRules; onImport: (next: ProfileRules) => void; onClose: () => void }) {
  const { t } = useTranslation();
  const [text, setText] = useState("");
  const file = useRef<HTMLInputElement>(null);
  const read = text.trim() ? readRules(text) : null;
  const changes = read?.ok ? changedRules(rules, read.rules) : [];
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent className="max-h-[85vh] overflow-y-auto">
        <DialogHeader>
          <DialogTitle>{t("settings.profiles.rules.share.import_title")}</DialogTitle>
          <DialogDescription>{t("settings.profiles.rules.share.import_hint")}</DialogDescription>
        </DialogHeader>
        <Textarea className="max-h-48 font-mono text-xs" aria-label={t("settings.profiles.rules.share.document")} value={text} onChange={(e) => setText(e.target.value)} />
        <input
          ref={file}
          type="file"
          accept="application/json,.json"
          className="hidden"
          onChange={() => {
            const chosen = file.current?.files?.[0];
            if (chosen) void chosen.text().then(setText);
          }}
        />
        <Button type="button" variant="outline" size="sm" onClick={() => file.current?.click()}>
          <Upload /> {t("settings.profiles.rules.share.choose_file")}
        </Button>
        {read && !read.ok && (
          <p role="alert" className="text-destructive text-sm">
            {t(PROBLEMS[read.problem])}
          </p>
        )}
        {read?.ok && (
          <div className="text-sm">
            <p>{changes.length === 0 ? t("settings.profiles.rules.share.same") : t("settings.profiles.rules.share.changes", { name: read.name })}</p>
            <ul className="mt-2 space-y-2">
              {changes.map((key) => (
                <li key={key} className="rounded-md border px-3 py-2">
                  <div className="font-medium">{t(LABELS[key])}</div>
                  <div className="text-muted-foreground break-all">
                    {describeRule(key, rules) || t("settings.profiles.rules.share.unset")} → {describeRule(key, read.rules) || t("settings.profiles.rules.share.unset")}
                  </div>
                </li>
              ))}
            </ul>
          </div>
        )}
        <DialogFooter>
          <Button type="button" variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button
            type="button"
            disabled={!read?.ok || changes.length === 0}
            onClick={() => {
              if (read?.ok) onImport(read.rules);
              onClose();
            }}
          >
            {t("settings.profiles.rules.share.apply")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** Export and import of a profile's rules (#1382). An import fills the editor; saving stores it. */
export function ProfileRulesShare({ name, rules, onImport }: { name: string; rules: ProfileRules; onImport: (next: ProfileRules) => void }) {
  const { t } = useTranslation();
  const [importing, setImporting] = useState(false);
  const download = () => {
    const a = document.createElement("a");
    a.href = URL.createObjectURL(new Blob([exportRules(name, rules)], { type: "application/json" }));
    a.download = "search-rules.json";
    a.click();
    URL.revokeObjectURL(a.href);
  };
  return (
    <div className="flex flex-wrap gap-2">
      <Button type="button" variant="outline" size="sm" onClick={download}>
        <Download /> {t("settings.profiles.rules.share.download")}
      </Button>
      <Button
        type="button"
        variant="outline"
        size="sm"
        onClick={() =>
          void copyText(exportRules(name, rules))
            .then(() => toast.success(t("common.copied")))
            .catch((e: Error) => toast.error(e.message))
        }
      >
        <Copy /> {t("settings.profiles.rules.share.copy")}
      </Button>
      <Button type="button" variant="outline" size="sm" onClick={() => setImporting(true)}>
        <Upload /> {t("settings.profiles.rules.share.import")}
      </Button>
      {importing && <Import rules={rules} onImport={onImport} onClose={() => setImporting(false)} />}
    </div>
  );
}
