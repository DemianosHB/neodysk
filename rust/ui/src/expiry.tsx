// The end date of an indexer or provider subscription (`expiresOn` / `expires_on`).

import { useTranslation } from "react-i18next";

/** Whole days from today (UTC, as the reminders count them) to `date` (`YYYY-MM-DD`). */
function daysUntil(date: string): number {
  return Math.round((Date.parse(date) - Date.parse(new Date().toISOString().slice(0, 10))) / 86_400_000);
}

/** How long a subscription still runs; nothing without an end date. */
export function EndsIn({ date }: { date: string | null | undefined }) {
  const { t } = useTranslation();
  if (!date) return null;
  const days = daysUntil(date);
  return (
    <div className={days <= 14 ? "text-warning-text text-xs font-normal" : "text-muted-foreground text-xs font-normal"}>
      {days < 0 ? t("subscription.ended", { date }) : days === 0 ? t("subscription.today") : t("subscription.ends_in", { count: days })}
    </div>
  );
}
