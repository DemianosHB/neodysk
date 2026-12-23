import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { KeyRound, Loader2, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { api, body } from "../../api/client";
import { useAuth } from "../../auth";
import { ago, stamp } from "../../format";
import { cancelled, createPasskey, passkeysSupported } from "../../passkey";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { ConfirmButton, Failure, Field } from "../../ui";

/** Settings → Access → Passkeys, for the signed-in local account. */
export function Passkeys() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const auth = useAuth();
  const [adding, setAdding] = useState(false);
  const local = auth.data?.method === "password";
  const list = useQuery({
    queryKey: ["auth", "passkeys"],
    queryFn: () => body(api.GET("/api/v1/auth/passkeys")),
    enabled: local,
  });
  const remove = useMutation({
    mutationFn: (id: string) => body(api.DELETE("/api/v1/auth/passkeys/{id}", { params: { path: { id } } })),
    onSuccess: () => {
      toast.success(t("settings.access.passkeys.removed"));
      void client.invalidateQueries({ queryKey: ["auth"] });
    },
  });
  // Passkeys belong to a local account; an SSO session, or none, has nothing to set.
  if (!local) return null;
  const host = list.data?.rp_id;
  const supported = passkeysSupported();
  return (
    <div id="passkeys" className="space-y-3">
      <div className="flex items-start justify-between gap-4">
        <div>
          <p className="text-sm font-medium">{t("settings.access.passkeys.label")}</p>
          <p className="text-muted-foreground mt-1 text-xs">
            {!supported
              ? t("settings.access.passkeys.insecure")
              : list.data && !host
                ? t("settings.access.passkeys.no_host")
                : t("settings.access.passkeys.hint", { host: host ?? "" })}
          </p>
        </div>
        <Button type="button" variant="outline" disabled={!supported || !host} onClick={() => setAdding(true)}>
          <KeyRound />
          {t("settings.access.passkeys.add")}
        </Button>
      </div>
      {list.isError && <Failure error={list.error} />}
      {list.data && list.data.passkeys.length > 0 && (
        <ul className="divide-border divide-y rounded-md border" aria-label={t("settings.access.passkeys.label")}>
          {list.data.passkeys.map((p) => (
            <li key={p.id} className="flex items-center gap-3 px-3 py-2">
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm">{p.label}</p>
                <p className="text-muted-foreground text-xs">
                  <span title={stamp(p.created_at)}>{t("settings.access.passkeys.created", { when: ago(p.created_at) })}</span>
                  {" · "}
                  {p.last_used_at == null ? (
                    t("settings.access.passkeys.never_used")
                  ) : (
                    <span title={stamp(p.last_used_at)}>{t("settings.access.passkeys.last_used", { when: ago(p.last_used_at) })}</span>
                  )}
                </p>
              </div>
              <ConfirmButton
                label={t("settings.access.passkeys.remove", { name: p.label })}
                icon={<Trash2 />}
                variant="destructive"
                size="icon-sm"
                title={t("settings.access.passkeys.remove_title", { name: p.label })}
                message={t("settings.access.passkeys.remove_message")}
                confirm={t("settings.access.passkeys.remove_confirm")}
                onConfirm={() => remove.mutate(p.id)}
              />
            </li>
          ))}
        </ul>
      )}
      {remove.isError && <Failure error={remove.error} />}
      {adding && (
        <Add
          onClose={(done) => {
            setAdding(false);
            if (done) {
              toast.success(t("settings.access.passkeys.added"));
              void client.invalidateQueries({ queryKey: ["auth"] });
            }
          }}
        />
      )}
    </div>
  );
}

function Add({ onClose }: { onClose: (done: boolean) => void }) {
  const { t } = useTranslation();
  const [label, setLabel] = useState("");
  const [password, setPassword] = useState("");
  const add = useMutation({
    mutationFn: async () => {
      const start = await body(api.POST("/api/v1/auth/passkeys/register/start", { body: { label, password } }));
      let credential: unknown;
      try {
        credential = await createPasskey(start.options);
      } catch (error) {
        if (cancelled(error)) return false;
        throw new Error(t("settings.access.passkeys.browser_failed"));
      }
      await body(
        api.POST("/api/v1/auth/passkeys/register/finish", {
          body: { ceremony: start.ceremony, credential: credential as Record<string, never> },
        }),
      );
      return true;
    },
    onSuccess: (done) => {
      if (done) onClose(true);
    },
  });
  return (
    <Dialog open onOpenChange={(open) => !open && onClose(false)}>
      <DialogContent>
        {/* The dialog renders inside the settings form in React's tree; stop the submit from reaching it. */}
        <form
          className="grid gap-4"
          onSubmit={(e) => {
            e.preventDefault();
            e.stopPropagation();
            add.mutate();
          }}
        >
          <DialogHeader>
            <DialogTitle>{t("settings.access.passkeys.add")}</DialogTitle>
            <DialogDescription>{t("settings.access.passkeys.add_description")}</DialogDescription>
          </DialogHeader>
          <Field id="passkey-name" label={t("settings.access.passkeys.name")} hint={t("settings.access.passkeys.name_hint")}>
            <Input id="passkey-name" autoComplete="off" required maxLength={64} value={label} onChange={(e) => setLabel(e.target.value)} />
          </Field>
          <Field id="passkey-password" label={t("settings.access.password.current")}>
            <Input
              id="passkey-password"
              type="password"
              autoComplete="current-password"
              required
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          </Field>
          {add.isError && <Failure error={add.error} />}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => onClose(false)}>
              {t("common.cancel")}
            </Button>
            <Button disabled={add.isPending || label.trim() === "" || password === ""}>
              {add.isPending && <Loader2 className="animate-spin" />}
              {t("settings.access.passkeys.create")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
