import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Loader2 } from "lucide-react";
import { toast } from "sonner";
import { api, body } from "../../api/client";
import { useAuth } from "../../auth";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Failure, Field, useDiscardGuard } from "../../ui";

export function Password() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const auth = useAuth();
  const [open, setOpen] = useState(false);
  const [current, setCurrent] = useState("");
  const [password, setPassword] = useState("");
  const change = useMutation({
    mutationFn: () => body(api.PUT("/api/v1/auth/password", { body: { current_password: current, password } })),
    onSuccess: () => {
      close();
      toast.success(t("settings.access.password.changed"));
      void client.invalidateQueries({ queryKey: ["auth"] });
    },
  });
  const close = () => {
    setOpen(false);
    setCurrent("");
    setPassword("");
    change.reset();
  };
  const guard = useDiscardGuard(!!(current || password), close);
  if (!auth.data?.account) {
    return (
      <p className="text-muted-foreground text-xs">
        {auth.data?.sso ? t("settings.access.password.no_account_sso") : t("settings.access.password.no_account")}
      </p>
    );
  }
  return (
    <div id="password-change" className="flex items-start justify-between gap-4">
      <div>
        <p className="text-sm font-medium">{t("settings.access.password.label")}</p>
        <p className="text-muted-foreground mt-1 text-xs">{t("settings.access.password.hint")}</p>
      </div>
      <Button type="button" variant="outline" onClick={() => setOpen(true)}>
        {t("settings.access.password.change")}
      </Button>
      <Dialog open={open} onOpenChange={(next) => !next && guard.requestClose()}>
        <DialogContent>
          {/* The dialog renders inside the settings form in React's tree; stop the submit from reaching it. */}
          <form
            className="grid gap-4"
            onSubmit={(e) => {
              e.preventDefault();
              e.stopPropagation();
              change.mutate();
            }}
          >
            <DialogHeader>
              <DialogTitle>{t("settings.access.password.change")}</DialogTitle>
              <DialogDescription>{t("settings.access.password.dialog_description")}</DialogDescription>
            </DialogHeader>
            <Field id="current-password" label={t("settings.access.password.current")}>
              <Input
                id="current-password"
                type="password"
                autoComplete="current-password"
                required
                value={current}
                onChange={(e) => setCurrent(e.target.value)}
              />
            </Field>
            <Field id="new-password" label={t("settings.access.password.new")} hint={t("settings.access.password.new_hint")}>
              <Input
                id="new-password"
                type="password"
                autoComplete="new-password"
                minLength={8}
                required
                value={password}
                onChange={(e) => setPassword(e.target.value)}
              />
            </Field>
            {change.isError && <Failure error={change.error} />}
            <DialogFooter>
              <Button type="button" variant="outline" onClick={guard.requestClose}>
                {t("common.cancel")}
              </Button>
              <Button disabled={change.isPending}>
                {change.isPending && <Loader2 className="animate-spin" />}
                {t("settings.access.password.change")}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
      {guard.dialog}
    </div>
  );
}
