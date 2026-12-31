import { type KeyboardEvent, memo, type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Link, NavLink, useNavigate } from "react-router";
import { Search, X } from "lucide-react";
import { cn } from "@/lib/utils";
import { Select, SelectContent, SelectGroup, SelectItem, SelectLabel, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Input } from "@/components/ui/input";
import { SettingsSection } from "../../ui";
import { categories, categoryDescriptions, categoryTitles, groupLabels, groups, type Category } from "./model";
import { filterCategories, findSettings, type Found } from "./search";
import { type SettingEntry, settingsIndex } from "./settings-index";
import { openAccountMenu } from "../../lib/account-menu";

const resultClass = "hover:bg-accent/60 hover:text-foreground flex min-h-8 w-full items-center rounded-md px-2 py-1 text-left transition-colors";

/** A result's name and, when the name does not say why it was found, the line that does. */
function Result({ name, why }: { name: string; why?: string }) {
  return (
    <span className="min-w-0">
      <span className="block">{name}</span>
      {why && <span className="text-muted-foreground block text-xs wrap-anywhere">{why}</span>}
    </span>
  );
}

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
  const settings = useMemo(() => {
    const english = i18n.getFixedT("en");
    return findSettings(query, settingsIndex, [(key) => t(key), (key) => english(key)]);
  }, [query, t, i18n]);
  const shown = new Set(found.map((c) => c.slug));
  const searching = query.trim() !== "";
  // The matching settings under their category, the categories in the order of their first match.
  const grouped = useMemo(() => {
    const groups = new Map<SettingEntry["slug"], Found[]>();
    for (const found of settings) groups.set(found.entry.slug, [...(groups.get(found.entry.slug) ?? []), found]);
    return groups;
  }, [settings]);
  const results = useRef<HTMLDivElement>(null);
  // Ctrl+K, or ⌘K on a Mac, goes to the search from anywhere on the page.
  useEffect(() => {
    const open = (e: globalThis.KeyboardEvent) => {
      if (e.key.toLowerCase() !== "k" || !(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey) return;
      // A dialog holds the keyboard, and the search is behind it.
      if (document.querySelector('[role="dialog"], [role="alertdialog"]')) return;
      e.preventDefault();
      results.current?.querySelector("input")?.focus();
    };
    document.addEventListener("keydown", open);
    return () => document.removeEventListener("keydown", open);
  }, []);
  /** The category links and setting results on screen, in the order they are read. */
  const items = () => [...(results.current?.querySelectorAll<HTMLElement>("[data-result]") ?? [])].filter((el) => el.offsetParent !== null);
  const arrows = (e: KeyboardEvent<HTMLDivElement>) => {
    if (!searching || (e.key !== "ArrowDown" && e.key !== "ArrowUp")) return;
    const target = e.target as HTMLElement;
    const list = items();
    const at = list.indexOf(target);
    if (at < 0 && target.tagName !== "INPUT") return;
    e.preventDefault();
    const next = e.key === "ArrowDown" ? at + 1 : at - 1;
    if (next < 0) results.current?.querySelector("input")?.focus();
    else list[Math.min(next, list.length - 1)]?.focus();
  };
  const go = (slug: string) => {
    setQuery("");
    void navigate(`/settings/${slug}`);
  };
  return (
    <div ref={results} onKeyDown={arrows} className="flex flex-col gap-3">
      <div className="relative">
        <Search className="text-muted-foreground pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2" aria-hidden />
        <Input
          type="search"
          className="px-8 [&::-webkit-search-cancel-button]:hidden"
          placeholder={t("settings.nav.search")}
          aria-label={t("settings.nav.search")}
          aria-keyshortcuts="Control+K Meta+K"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Escape" && query !== "") {
              // Clears the search first; a second Escape reaches whatever handles it next.
              e.preventDefault();
              e.stopPropagation();
              setQuery("");
            } else if (e.key === "Enter" && searching) {
              e.preventDefault();
              if (found.length > 0) go(found[0]!.slug);
              else items()[0]?.click();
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
      <p role="status" className={cn("text-muted-foreground px-2 text-sm", !searching || found.length + settings.length > 0 ? "sr-only" : "")}>
        {!searching ? (
          ""
        ) : found.length + settings.length === 0 ? (
          <>
            <span className="block">{t("settings.nav.no_results", { query: query.trim() })}</span>
            <span className="block">{t("settings.nav.elsewhere")}</span>
          </>
        ) : (
          <>
            <span className="block">{t("settings.nav.results", { count: found.length })}</span>
            <span className="block">{t("settings.nav.setting_results", { count: settings.length })}</span>
          </>
        )}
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
                  data-result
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
      {settings.length > 0 && (
        <section aria-label={t("settings.nav.single_settings")} className="flex flex-col gap-3 border-t pt-3">
          {[...grouped].map(([slug, entries]) => (
            <div key={slug ?? "elsewhere"} className="flex flex-col gap-0.5">
              <p className="text-muted-foreground px-2 pb-1 text-xs font-medium tracking-wide uppercase">
                {slug ? t(categoryTitles[slug]) : t("settings.nav.in_account_menu")}
              </p>
              <ul className="flex flex-col gap-0.5">
                {entries.map(({ entry: s, why }) => (
                  <li key={`${s.anchor}-${s.label}`}>
                    {slug ? (
                      <Link to={`/settings/${slug}${s.anchor ? `#${s.anchor}` : ""}`} onClick={() => setQuery("")} data-result className={resultClass}>
                        <Result name={t(s.label)} why={why} />
                      </Link>
                    ) : (
                      <button
                        type="button"
                        data-result
                        className={resultClass}
                        onClick={() => {
                          setQuery("");
                          openAccountMenu();
                        }}
                      >
                        <Result name={t(s.label)} why={why} />
                      </button>
                    )}
                  </li>
                ))}
              </ul>
            </div>
          ))}
        </section>
      )}
    </div>
  );
});
