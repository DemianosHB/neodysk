import { memo, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Loader2, TriangleAlert } from "lucide-react";
import { toast } from "sonner";
import { useOutdated } from "../../connection";
import { useLive } from "../../live-sample";
import { useRestart } from "../../settings";
import { Alert, AlertAction, AlertDescription } from "@/components/ui/alert";
import { AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription, AlertDialogFooter, AlertDialogHeader, AlertDialogTitle } from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Failure } from "../../ui";

/** Offers a restart when a save starts needing one, and keeps offering it until then. */
export const RestartBanner = memo(function RestartBanner({ required }: { required: boolean }) {
  const { t } = useTranslation();
  const [open, setOpen] = useState(false);
  const was = useRef(required);
  useEffect(() => {
    if (required && !was.current) setOpen(true);
    was.current = required;
  }, [required]);
  const restart = useRestart();
  // Kept fresh by the `live` server-sent event.
  const live = useLive().data;
  const outdated = useOutdated();
  // Without a current answer nobody knows what a restart would interrupt.
  const known = live !== undefined && !outdated;
  const reads = known ? live.reads.length : 0;
  const imports = known ? live.imports.length : 0;
  const run = () =>
    restart.mutate(undefined, {
      onSuccess: () => {
        toast.success(t("settings.restart.done"));
        setOpen(false);
      },
    });

  return (
    <>
      {required && (
        <Alert className="mb-6">
          <TriangleAlert className="text-warning-text" />
          <AlertDescription>{t("settings.restart.banner")}</AlertDescription>
          <AlertAction>
            <Button type="button" variant="outline" size="xs" disabled={restart.isPending} onClick={() => setOpen(true)}>
              {t("settings.restart.open")}
            </Button>
          </AlertAction>
        </Alert>
      )}
      <AlertDialog open={open} onOpenChange={(o) => !restart.isPending && setOpen(o)}>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>{t("settings.restart.title")}</AlertDialogTitle>
            <AlertDialogDescription>
              {/* Whole sentences, each its own message, shown one after another. */}
              {[
                t("settings.restart.description"),
                !known && t("settings.restart.activity_unknown"),
                known && reads + imports === 0 && t("settings.restart.idle"),
                reads > 0 && t("settings.restart.streams", { count: reads }),
                imports > 0 && t("settings.restart.imports", { count: imports }),
              ]
                .filter(Boolean)
                .join(" ")}
            </AlertDialogDescription>
          </AlertDialogHeader>
          {restart.isError && <Failure error={restart.error} />}
          <AlertDialogFooter>
            <AlertDialogCancel disabled={restart.isPending}>{t("common.cancel")}</AlertDialogCancel>
            <AlertDialogAction
              disabled={restart.isPending}
              onClick={(e) => {
                e.preventDefault();
                run();
              }}
            >
              {restart.isPending ? (
                <>
                  <Loader2 className="animate-spin" /> {t("settings.restart.restarting")}
                </>
              ) : (
                t("settings.restart.confirm")
              )}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  );
});
