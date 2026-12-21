import { useTranslation } from "react-i18next";
import { Lightbulb } from "lucide-react";
import { Link } from "react-router";
import { cn } from "@/lib/utils";
import { num } from "../../format";
import { openFindings, useRecommendations } from "../../settings";
import { Button } from "@/components/ui/button";

/**
 * The way from any settings category to the recommendations page, with how many findings
 * are open there. The page carries them, so they never cover the settings themselves.
 */
export function RecommendationsLink() {
  const { t } = useTranslation();
  const recs = openFindings(useRecommendations().data ?? []);
  const count = recs.length;
  return (
    <Button variant="outline" size="sm" asChild>
      <Link to="/recommendations">
        <Lightbulb />
        {t("recommendations.title")}
        {count > 0 && (
          <>
            <span
              aria-hidden
              className={cn(
                "min-w-5 rounded-full px-1.5 text-center text-xs leading-5 tabular-nums",
                recs.some((rec) => rec.severity === "warning")
                  ? "bg-warning/10 text-warning-text"
                  : "bg-foreground/10 text-muted-foreground",
              )}
            >
              {num(count)}
            </span>
            <span className="sr-only">, {t("recommendations.count", { count })}</span>
          </>
        )}
      </Link>
    </Button>
  );
}
