import { useTranslation } from "react-i18next";
import { Plus, Trash2 } from "lucide-react";
import { type Schemas } from "../../api/client";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { IconButton } from "../../ui";

export type LibraryDir = Schemas["LibraryDir"];

/** Library folders as seen here, each with the path the Arrs see it under. */
export function LibraryDirs({ value, locked, onChange }: { value: LibraryDir[]; locked: boolean; onChange: (value: LibraryDir[]) => void }) {
  const { t } = useTranslation();
  const set = (i: number, dir: Partial<LibraryDir>) => onChange(value.map((d, j) => (j === i ? { ...d, ...dir } : d)));
  return (
    <div className="@container space-y-2">
      {value.length === 0 && <p className="text-muted-foreground text-xs">{t("settings.library.dirs.empty")}</p>}
      {value.length > 0 && (
        <div className="text-muted-foreground hidden grid-cols-[1fr_1fr_2rem] gap-2 text-xs @xl:grid" aria-hidden>
          <span>{t("settings.library.dirs.here")}</span>
          <span>{t("settings.library.dirs.arr")}</span>
        </div>
      )}
      {value.map((d, i) => (
        <div key={i} className="grid grid-cols-[1fr_auto] gap-x-2 gap-y-1.5 pb-2 @xl:grid-cols-[1fr_1fr_auto] @xl:pb-0">
          <span aria-hidden className="text-muted-foreground col-span-2 text-xs @xl:hidden">
            {t("settings.library.dirs.here")}
          </span>
          <Input
            aria-label={t("settings.library.dirs.here")}
            className="col-span-2 font-mono @xl:col-span-1"
            // A path is the same in every language. i18next-instrument-ignore-next-line
            placeholder="/media/tv"
            pattern="/.*"
            required
            disabled={locked}
            value={d.path}
            onChange={(e) => set(i, { path: e.target.value })}
          />
          <span aria-hidden className="text-muted-foreground col-span-2 text-xs @xl:hidden">
            {t("settings.library.dirs.arr")}
          </span>
          <Input
            aria-label={t("settings.library.dirs.arr_label")}
            className="font-mono"
            // Empty means the same path, so the folder here is the example.
            placeholder={d.path || "/tv"}
            pattern="/.*"
            disabled={locked}
            value={d.arr_path}
            onChange={(e) => set(i, { arr_path: e.target.value })}
          />
          <IconButton
            size="icon"
            label={t("settings.library.dirs.remove", { index: i + 1 })}
            disabled={locked}
            onClick={() => onChange(value.filter((_, j) => j !== i))}
          >
            <Trash2 />
          </IconButton>
        </div>
      ))}
      <Button type="button" variant="outline" size="sm" disabled={locked} onClick={() => onChange([...value, { path: "", arr_path: "" }])}>
        <Plus /> {t("settings.library.dirs.add")}
      </Button>
    </div>
  );
}
