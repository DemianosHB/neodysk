import { Plus, Trash2 } from "lucide-react";
import { useTranslation } from "react-i18next";
import type { MessageKey } from "../../i18n";
import type { Settings as Doc } from "../../settings";
import { Field, IconButton } from "../../ui";
import { NumberInput } from "@/components/number-input";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";

type Rule = Doc["health"]["categories"][number];

/** A select value that leaves the global setting in place. */
const GLOBAL = "global";

// The keys of these tables, for the extractor:
// t("settings.health.categories.repair_on") t("settings.health.categories.report_only") t("settings.health.categories.off") t("settings.health.categories.recheck_days") t("settings.health.categories.repair")
const CHOICES: { field: "auto_repair" | "par2_repair" | "unowned_action"; label: MessageKey; options: [string, MessageKey][] }[] = [
  {
    field: "auto_repair",
    label: "settings.health.categories.repair",
    options: [["true", "settings.health.categories.repair_on"], ["false", "settings.health.categories.report_only"]],
  },
  {
    field: "unowned_action",
    label: "settings.health.unowned",
    options: [["delete", "settings.health.unowned_delete"], ["action_needed", "settings.health.unowned_keep"]],
  },
  {
    field: "par2_repair",
    label: "settings.health.par2_repair",
    options: [["false", "settings.health.categories.off"]],
  },
];

const NEW_RULE: Rule = { category: "", check_percent: null, auto_repair: null, par2_repair: null, unowned_action: null, recheck_days: null };

/** The health rules of single categories (#1263). */
export function CategoryHealthRules({ categories, rules, disabled, onChange }: { categories: string[]; rules: Rule[]; disabled: boolean; onChange: (rules: Rule[]) => void }) {
  const { t } = useTranslation();
  const set = (at: number, patch: Partial<Rule>) => onChange(rules.map((rule, i) => (i === at ? { ...rule, ...patch } : rule)));
  const free = categories.filter((c) => !rules.some((r) => r.category.toLowerCase() === c.toLowerCase()));
  const number = (at: number, field: "check_percent" | "recheck_days", label: MessageKey, min: number, max: number) => {
    const id = `health-rule-${at}-${field}`;
    return (
      <Field id={id} label={t(label)}>
        <NumberInput
          id={id}
          min={min}
          max={max}
          required={false}
          disabled={disabled}
          placeholder={t("settings.health.categories.global")}
          value={rules[at]![field] ?? NaN}
          onChange={(v) => set(at, { [field]: Number.isNaN(v) ? null : v })}
        />
      </Field>
    );
  };

  return (
    <div className="space-y-4">
      <p className="text-muted-foreground text-sm">{t("settings.health.categories.hint")}</p>
      {rules.map((rule, at) => (
        <div key={rule.category} className="space-y-3 rounded-md border p-3">
          <div className="flex items-center justify-between gap-2">
            <span className="text-sm font-medium break-all">{rule.category}</span>
            <IconButton label={t("settings.health.categories.remove", { category: rule.category })} disabled={disabled} onClick={() => onChange(rules.filter((_, i) => i !== at))}>
              <Trash2 />
            </IconButton>
          </div>
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
            {CHOICES.map((choice) => {
              const id = `health-rule-${at}-${choice.field}`;
              const value = rule[choice.field];
              return (
                <Field key={choice.field} id={id} label={t(choice.label)}>
                  <Select
                    disabled={disabled}
                    value={value === null ? GLOBAL : String(value)}
                    onValueChange={(v) => set(at, { [choice.field]: v === GLOBAL ? null : choice.field === "unowned_action" ? v : v === "true" } as Partial<Rule>)}
                  >
                    <SelectTrigger id={id} className="w-full">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value={GLOBAL}>{t("settings.health.categories.global")}</SelectItem>
                      {choice.options.map(([option, label]) => (
                        <SelectItem key={option} value={option}>
                          {t(label)}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                </Field>
              );
            })}
            {number(at, "check_percent", "settings.health.sample", 5, 100)}
            {number(at, "recheck_days", "settings.health.categories.recheck_days", 1, 3650)}
          </div>
        </div>
      ))}
      {free.length > 0 ? (
        <Select value="" disabled={disabled} onValueChange={(category) => onChange([...rules, { ...NEW_RULE, category }])}>
          <SelectTrigger className="w-full sm:w-72" aria-label={t("settings.health.categories.add")}>
            <span className="flex items-center gap-2">
              <Plus className="size-4" /> {t("settings.health.categories.add")}
            </span>
          </SelectTrigger>
          <SelectContent>
            {free.map((c) => (
              <SelectItem key={c} value={c}>
                {c}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      ) : (
        <Button type="button" variant="outline" size="sm" disabled>
          <Plus /> {t("settings.health.categories.add")}
        </Button>
      )}
    </div>
  );
}
