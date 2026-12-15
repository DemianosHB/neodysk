import { memo, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { NavLink, useNavigate } from "react-router";
import { cn } from "@/lib/utils";
import { Select, SelectContent, SelectGroup, SelectItem, SelectLabel, SelectTrigger, SelectValue } from "@/components/ui/select";
import { SettingsSection } from "../../ui";
import { categories, categoryDescriptions, categoryTitles, groupLabels, groups, type Category } from "./model";

export function Section({ category, children }: { category: Category; children: ReactNode }) {
  const { t } = useTranslation();
  return (
    <SettingsSection title={t(categoryTitles[category.slug])} description={t(categoryDescriptions[category.slug])}>
      {children}
    </SettingsSection>
  );
}

/** Memoised: a keystroke in a form changes the draft, never the category, so the list is not rebuilt. */
export const CategoryNav = memo(function CategoryNav({ current }: { current: Category }) {
  const { t } = useTranslation();
  const navigate = useNavigate();
  return (
    <div>
      <Select value={current.slug} onValueChange={(slug) => void navigate(`/settings/${slug}`)}>
        <SelectTrigger aria-label={t("settings.nav.category")} className="w-full md:hidden">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {groups.map((group) => (
            <SelectGroup key={group}>
              <SelectLabel>{t(groupLabels[group])}</SelectLabel>
              {categories
                .filter((c) => c.group === group)
                .map((c) => (
                  <SelectItem key={c.slug} value={c.slug}>
                    {t(categoryTitles[c.slug])}
                  </SelectItem>
                ))}
            </SelectGroup>
          ))}
        </SelectContent>
      </Select>
      <nav aria-label={t("settings.title")} className="hidden flex-col gap-5 md:flex">
        {groups.map((group) => (
          <div key={group} className="flex flex-col gap-0.5">
            <p className="text-muted-foreground px-2 pb-1 text-xs font-medium tracking-wide uppercase">{t(groupLabels[group])}</p>
            {categories
              .filter((c) => c.group === group)
              .map((c) => (
                <NavLink
                  key={c.slug}
                  to={`/settings/${c.slug}`}
                  className={({ isActive }) =>
                    cn(
                      "flex h-8 items-center rounded-md px-2 whitespace-nowrap transition-colors",
                      isActive ? "bg-accent text-accent-foreground font-medium" : "text-muted-foreground hover:bg-accent/60 hover:text-foreground",
                    )
                  }
                >
                  {t(categoryTitles[c.slug])}
                </NavLink>
              ))}
          </div>
        ))}
      </nav>
    </div>
  );
});
