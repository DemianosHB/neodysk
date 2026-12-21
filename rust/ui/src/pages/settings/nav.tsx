import { memo, type ReactNode, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { NavLink, useNavigate } from "react-router";
import { Search, X } from "lucide-react";
import { cn } from "@/lib/utils";
import { Select, SelectContent, SelectGroup, SelectItem, SelectLabel, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Input } from "@/components/ui/input";
import { SettingsSection } from "../../ui";
import { categories, categoryDescriptions, categoryTitles, groupLabels, groups, type Category } from "./model";
import { filterCategories } from "./search";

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
  const { t, i18n } = useTranslation();
  const navigate = useNavigate();
  const [query, setQuery] = useState("");
  // The shown language and English, so a term in either finds the category.
  const found = useMemo(() => {
    const english = i18n.getFixedT("en");
    return filterCategories(query, categories, [(key) => t(key), (key) => english(key)]);
  }, [query, t, i18n]);
  const shown = new Set(found.map((c) => c.slug));
  const searching = query.trim() !== "";
  const go = (slug: string) => {
    setQuery("");
    void navigate(`/settings/${slug}`);
  };
  return (
    <div className="flex flex-col gap-3">
      <div className="relative">
        <Search className="text-muted-foreground pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2" aria-hidden />
        <Input
          type="search"
          className="px-8 [&::-webkit-search-cancel-button]:hidden"
          placeholder={t("settings.nav.search")}
          aria-label={t("settings.nav.search")}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape" && query !== "") {
              // Clears the search first; a second Escape reaches whatever handles it next.
              e.preventDefault();
              e.stopPropagation();
              setQuery("");
            } else if (e.key === "Enter" && found.length > 0 && searching) {
              e.preventDefault();
              go(found[0]!.slug);
            }
          }}
        />
        {query !== "" && (
          <button
            type="button"
            aria-label={t("settings.nav.search_clear")}
            className="text-muted-foreground hover:text-foreground absolute top-1/2 right-1.5 inline-flex size-6 -translate-y-1/2 items-center justify-center rounded-sm after:absolute after:-inset-2"
            onClick={() => setQuery("")}
          >
            <X className="size-4" />
          </button>
        )}
      </div>
      <p role="status" className={cn("text-muted-foreground px-2 text-sm", !searching || found.length > 0 ? "sr-only" : "")}>
        {!searching ? "" : found.length > 0 ? t("settings.nav.results", { count: found.length }) : t("settings.nav.no_results", { query: query.trim() })}
      </p>
      <Select value={current.slug} onValueChange={go}>
        <SelectTrigger aria-label={t("settings.nav.category")} className="w-full md:hidden">
          {/* Named here, not by the matching item, so the open category shows even when the search hides it. */}
          <SelectValue>{t(categoryTitles[current.slug])}</SelectValue>
        </SelectTrigger>
        <SelectContent>
          {groups.map((group) => {
            const items = categories.filter((c) => c.group === group && shown.has(c.slug));
            if (items.length === 0) return null;
            return (
              <SelectGroup key={group}>
                <SelectLabel>{t(groupLabels[group])}</SelectLabel>
                {items.map((c) => (
                  <SelectItem key={c.slug} value={c.slug}>
                    {t(categoryTitles[c.slug])}
                  </SelectItem>
                ))}
              </SelectGroup>
            );
          })}
        </SelectContent>
      </Select>
      <nav aria-label={t("settings.title")} className="hidden flex-col gap-5 md:flex">
        {groups.map((group) => {
          const items = categories.filter((c) => c.group === group && shown.has(c.slug));
          if (items.length === 0) return null;
          return (
            <div key={group} className="flex flex-col gap-0.5">
              <p className="text-muted-foreground px-2 pb-1 text-xs font-medium tracking-wide uppercase">{t(groupLabels[group])}</p>
              {items.map((c) => (
                <NavLink
                  key={c.slug}
                  to={`/settings/${c.slug}`}
                  onClick={() => setQuery("")}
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
          );
        })}
      </nav>
    </div>
  );
});
