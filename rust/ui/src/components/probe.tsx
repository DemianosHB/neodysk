import { ChevronRight } from "lucide-react";
import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";
import { InfoTip } from "../ui";

/** Marks a short read: usually a player checking the file before it plays. */
export function ProbeBadge() {
  const { t } = useTranslation();
  return (
    <span className="inline-flex items-center gap-1 align-middle">
      <Badge variant="outline" className="text-muted-foreground">
        {t("overview.reads.probe")}
      </Badge>
      <InfoTip label={t("overview.reads.probe_about")}>{t("overview.reads.probe_tip")}</InfoTip>
    </span>
  );
}

/** Shows and hides the probes of a playback that also has reads; its text is the probe count. */
export function ProbeToggle({ count, expanded, onClick }: { count: number; expanded: boolean; onClick: () => void }) {
  const { t } = useTranslation();
  return (
    <button type="button" aria-expanded={expanded} onClick={onClick} className="hover:text-foreground inline-flex min-h-6 items-center gap-0.5">
      <ChevronRight className={cn("size-3.5 transition-transform", expanded && "rotate-90")} aria-hidden />
      {t("overview.reads.probes", { count })}
    </button>
  );
}
