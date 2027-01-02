import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2, Unplug } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import { notAPassword, usePatchSettings, useSettings } from "../settings";
import { Failure, Field, Status } from "../ui";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";

type Token = Schemas["AddonTokenView"];

/** The client id and secret of the user's own Trakt app; connecting a link needs them. */
export function TraktApp() {
  const { t } = useTranslation();
  const settings = useSettings();
  const patch = usePatchSettings();
  const client = useQueryClient();
  const addon = settings.data?.settings.addon;
  const [id, setId] = useState<string | null>(null);
  const [secret, setSecret] = useState<string | null>(null);
  if (!settings.data || !addon) return null;
  const clientId = id ?? addon.trakt_client_id;
  const clientSecret = secret ?? addon.trakt_client_secret;
  const dirty = clientId !== addon.trakt_client_id || clientSecret !== addon.trakt_client_secret;
  const save = () =>
    patch.mutate(
      {
        changes: { addon: { trakt_client_id: clientId.trim(), trakt_client_secret: clientSecret.trim() } },
        revision: settings.data.revision,
      },
      {
        onSuccess: () => {
          setId(null);
          setSecret(null);
          void client.invalidateQueries({ queryKey: ["addon-tokens"] });
        },
        onError: (e) => toast.error(e.message),
      },
    );
  return (
    <div className="flex flex-col gap-3">
      <div>
        <h3 className="text-sm font-medium">{t("addon_access.trakt.title")}</h3>
        <p className="text-muted-foreground text-xs">{t("addon_access.trakt.privacy")}</p>
      </div>
      <Field id="addon-trakt-id" label={t("addon_access.trakt.client_id")} hint={t("addon_access.trakt.client_hint")}>
        <Input id="addon-trakt-id" value={clientId} onChange={(e) => setId(e.target.value)} {...notAPassword} />
      </Field>
      <Field id="addon-trakt-secret" label={t("addon_access.trakt.client_secret")}>
        <Input
          id="addon-trakt-secret"
          type="password"
          value={clientSecret}
          onChange={(e) => setSecret(e.target.value)}
          {...notAPassword}
        />
      </Field>
      <div>
        <Button size="sm" variant="outline" disabled={!dirty || patch.isPending} onClick={save}>
          {t("common.save")}
        </Button>
      </div>
    </div>
  );
}

/** One link's Trakt account: connect it, switch reporting, or forget the login. */
export function TraktCell({ token, available }: { token: Token; available: boolean }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [connecting, setConnecting] = useState(false);
  const refresh = () => client.invalidateQueries({ queryKey: ["addon-tokens"] });
  const fail = (e: unknown) => toast.error((e as Error).message);
  const toggle = useMutation({
    mutationFn: (enabled: boolean) =>
      body(api.PUT("/api/v1/addon/tokens/{id}/trakt", { params: { path: { id: token.id } }, body: { enabled } })),
    onSuccess: () => void refresh(),
    onError: fail,
  });
  const forget = useMutation({
    mutationFn: () => body(api.DELETE("/api/v1/addon/tokens/{id}/trakt", { params: { path: { id: token.id } } })),
    onSuccess: () => void refresh(),
    onError: fail,
  });
  if (token.revoked_at != null) return null;
  const account = token.trakt;
  return (
    <div className="flex items-center gap-2">
      {account?.disconnected && (
        <Status tone="destructive" compact>
          {t("addon_access.trakt.disconnected")}
        </Status>
      )}
      {account && !account.disconnected && (
        <Switch
          aria-label={t("addon_access.trakt.report_named", { name: token.label })}
          checked={account.enabled}
          disabled={toggle.isPending}
          onCheckedChange={(on) => toggle.mutate(on)}
        />
      )}
      {(!account || account.disconnected) && (
        <Button size="sm" variant="outline" disabled={!available} onClick={() => setConnecting(true)}>
          {t("addon_access.trakt.connect")}
        </Button>
      )}
      {account && (
        <Button
          size="sm"
          variant="ghost"
          aria-label={t("addon_access.trakt.forget_named", { name: token.label })}
          title={t("addon_access.trakt.forget")}
          disabled={forget.isPending}
          onClick={() => forget.mutate()}
        >
          <Unplug className="size-4" />
        </Button>
      )}
      {connecting && <TraktConnect id={token.id} name={token.label} onClose={() => setConnecting(false)} />}
    </div>
  );
}

/** The Trakt device flow: a code to type at Trakt, then waiting for the approval. */
function TraktConnect({ id, name, onClose }: { id: string; name: string; onClose: () => void }) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const start = useQuery({
    queryKey: ["addon-tokens", id, "connect"],
    queryFn: () => body(api.POST("/api/v1/addon/tokens/{id}/trakt/connect", { params: { path: { id } } })),
    // A code is made once per dialog; refetching would replace it under the user.
    staleTime: Infinity,
    gcTime: 0,
    retry: false,
  });
  const [state, setState] = useState<string>("pending");
  const interval = Math.max(5, start.data?.interval ?? 5);
  const close = useRef(onClose);
  useEffect(() => {
    close.current = onClose;
  });
  useEffect(() => {
    if (!start.data || state !== "pending") return;
    const timer = window.setInterval(() => {
      void body(api.POST("/api/v1/addon/tokens/{id}/trakt/connect/poll", { params: { path: { id } } })).then(
        (answer) => {
          setState(answer.state);
          if (answer.state === "connected") {
            void client.invalidateQueries({ queryKey: ["addon-tokens"] });
            toast.success(t("addon_access.trakt.done", { name }));
            close.current();
          }
        },
        () => undefined,
      );
    }, interval * 1000);
    return () => window.clearInterval(timer);
  }, [start.data, state, id, interval, client, name, t]);
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("addon_access.trakt.connect_title", { name })}</DialogTitle>
          <DialogDescription>{t("addon_access.trakt.privacy")}</DialogDescription>
        </DialogHeader>
        {start.isPending && <Loader2 className="text-muted-foreground mx-auto animate-spin" />}
        {start.isError && <Failure error={start.error} />}
        {start.data && (
          <div className="grid justify-items-center gap-2">
            <a className="text-primary underline" href={start.data.verification_url} target="_blank" rel="noreferrer">
              {start.data.verification_url}
            </a>
            <code className="bg-muted rounded px-3 py-2 font-mono text-lg tracking-widest select-all">{start.data.user_code}</code>
            <p className="text-muted-foreground text-xs" role="status">
              {state === "pending" && t("watchlists.connect_dialog.waiting")}
              {state === "denied" && t("watchlists.connect_dialog.denied")}
              {(state === "expired" || state === "no_code") && t("watchlists.connect_dialog.expired")}
            </p>
          </div>
        )}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
