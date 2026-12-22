import { Upload } from "lucide-react";
import { useEffect, useEffectEvent, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";

/** What the Add NZB dialog accepts, by name. */
const ACCEPTED = /\.(nzb|gz|bz2|zip|rar|7z)$/i;

/** Text and links dragged over the page are left to the browser. */
const carriesFiles = (e: DragEvent) => e.dataTransfer?.types.includes("Files") ?? false;

/**
 * Makes the whole page a drop target for files. `refused` says why nothing can be added now.
 */
export function NzbDrop({
  category,
  refused,
  onFiles,
}: {
  category?: string;
  refused?: string;
  onFiles: (files: File[]) => void;
}) {
  const { t } = useTranslation();
  const [over, setOver] = useState(false);
  const drop = useEffectEvent((files: File[]) => {
    if (refused) {
      toast.error(refused);
      return;
    }
    const accepted = files.filter((f) => ACCEPTED.test(f.name));
    const ignored = files.filter((f) => !ACCEPTED.test(f.name));
    if (ignored.length > 0)
      toast.warning(t("queue.drop.ignored", { count: ignored.length, names: ignored.map((f) => f.name).join(", ") }));
    if (accepted.length > 0) onFiles(accepted);
  });
  useEffect(() => {
    // Entering a child fires before leaving its parent, so the depth says when the drag left.
    let depth = 0;
    const enter = (e: DragEvent) => {
      if (!carriesFiles(e)) return;
      e.preventDefault();
      depth++;
      setOver(true);
    };
    const move = (e: DragEvent) => {
      // Without this the browser would open a dropped file and leave the page.
      if (carriesFiles(e)) e.preventDefault();
    };
    const leave = (e: DragEvent) => {
      if (!carriesFiles(e)) return;
      depth = Math.max(0, depth - 1);
      if (depth === 0) setOver(false);
    };
    const end = (e: DragEvent) => {
      if (!carriesFiles(e)) return;
      e.preventDefault();
      depth = 0;
      setOver(false);
      drop(Array.from(e.dataTransfer?.files ?? []));
    };
    addEventListener("dragenter", enter);
    addEventListener("dragover", move);
    addEventListener("dragleave", leave);
    addEventListener("drop", end);
    return () => {
      removeEventListener("dragenter", enter);
      removeEventListener("dragover", move);
      removeEventListener("dragleave", leave);
      removeEventListener("drop", end);
    };
  }, []);
  if (!over) return null;
  return (
    <div className="bg-background/80 pointer-events-none fixed inset-0 z-50 flex items-center justify-center p-6" role="status">
      <p className="border-primary bg-background flex max-w-md items-center gap-3 rounded-lg border-2 border-dashed px-6 py-8 font-medium">
        <Upload className="size-5 shrink-0" />
        {refused ?? t("queue.drop.here", { category })}
      </p>
    </div>
  );
}
