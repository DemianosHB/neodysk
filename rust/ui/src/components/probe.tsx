import { useTranslation } from "react-i18next";
import { Badge } from "@/components/ui/badge";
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
