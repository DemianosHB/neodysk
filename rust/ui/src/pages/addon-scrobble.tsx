import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2, Unplug } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import type { MessageKey } from "../i18n";
import { notAPassword, usePatchSettings, useSettings } from "../settings";
import { Failure, Field, Status } from "../ui";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";

type Token = Schemas["AddonTokenView"];
type Account = Schemas["ScrobbleLinkView"];

/** The services a link can report to, and their names. */
const NAMES = {
  trakt: "addon_access.scrobble.service.trakt",
  simkl: "addon_access.scrobble.service.simkl",
  mdblist: "addon_access.scrobble.service.mdblist",
} as const satisfies Record<string, MessageKey>;
type Service = keyof typeof NAMES;
const SERVICES = Object.keys(NAMES) as Service[];

type ConnectProps = {
  id: string;
  service: Service;
  name: string;
  onClose: () => void;
};

/** The user's own apps at Trakt and Simkl; connecting a link to either needs them. */
export function ScrobbleApps() {
  const { t } = useTranslation();
  const settings = useSettings();
  const patch = usePatchSettings();
  const client = useQueryClient();
  const addon = settings.data?.settings.addon;
  const [edited, setEdited] = useState<{
    trakt_client_id?: string;
    trakt_client_secret?: string;
    simkl_client_id?: string;
  }>({});
  if (!settings.data || !addon) return null;
  const value = (key: keyof typeof edited) => edited[key] ?? addon[key];
  const dirty = (Object.keys(edited) as (keyof typeof edited)[]).some(
    (key) => value(key) !== addon[key],
  );
  const save = () =>
    patch.mutate(
      {
        changes: {
          addon: {
            trakt_client_id: value("trakt_client_id").trim(),
            trakt_client_secret: value("trakt_client_secret").trim(),
            simkl_client_id: value("simkl_client_id").trim(),
          },
        },
        revision: settings.data.revision,
      },
      {
        onSuccess: () => {
          setEdited({});
          void client.invalidateQueries({ queryKey: ["addon-tokens"] });
        },
        onError: (e) => toast.error(e.message),
      },
    );
  const field = (
    key: keyof typeof edited,
    id: string,
    label: string,
    hint?: string,
    type?: string,
  ) => (
    <Field id={id} label={label} hint={hint}>
      <Input
        id={id}
        type={type}
        value={value(key)}
        onChange={(e) => setEdited({ ...edited, [key]: e.target.value })}
        {...notAPassword}
      />
    </Field>
  );
  return (
    <div className="flex flex-col gap-3">
      <div>
        <h3 className="text-sm font-medium">
          {t("addon_access.scrobble.title")}
        </h3>
        <p className="text-muted-foreground text-xs">
          {t("addon_access.scrobble.privacy")}
        </p>
      </div>
      {field(
        "trakt_client_id",
        "addon-trakt-id",
        t("addon_access.scrobble.trakt_id"),
        t("addon_access.scrobble.trakt_hint"),
      )}
      {field(
        "trakt_client_secret",
        "addon-trakt-secret",
        t("addon_access.scrobble.trakt_secret"),
        undefined,
        "password",
      )}
      {field(
        "simkl_client_id",
        "addon-simkl-id",
        t("addon_access.scrobble.simkl_id"),
        t("addon_access.scrobble.simkl_hint"),
      )}
      <div>
        <Button
          size="sm"
          variant="outline"
          disabled={!dirty || patch.isPending}
          onClick={save}
        >
          {t("common.save")}
        </Button>
      </div>
    </div>
  );
}

/** One link's accounts, a line for each service. */
export function ScrobbleCell({
  token,
  available,
}: {
  token: Token;
  available: string[];
}) {
  if (token.revoked_at != null) return null;
  return (
    <div className="flex flex-col gap-1">
      {SERVICES.map((service) => (
        <ServiceLine
          key={service}
          token={token}
          service={service}
          account={token.accounts.find((a) => a.service === service)}
          available={available.includes(service)}
        />
      ))}
    </div>
  );
}

/** One service of one link: connect it, switch reporting, or forget the login. */
function ServiceLine({
  token,
  service,
  account,
  available,
}: {
  token: Token;
  service: Service;
  account: Account | undefined;
  available: boolean;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [connecting, setConnecting] = useState(false);
  const refresh = () =>
    client.invalidateQueries({ queryKey: ["addon-tokens"] });
  const fail = (e: unknown) => toast.error((e as Error).message);
  const path = { id: token.id, service };
  const named = { name: token.label, service: t(NAMES[service]) };
  const toggle = useMutation({
    mutationFn: (enabled: boolean) =>
      body(
        api.PUT("/api/v1/addon/tokens/{id}/{service}", {
          params: { path },
          body: { enabled },
        }),
      ),
    onSuccess: () => void refresh(),
    onError: fail,
  });
  const forget = useMutation({
    mutationFn: () =>
      body(
        api.DELETE("/api/v1/addon/tokens/{id}/{service}", { params: { path } }),
      ),
    onSuccess: () => void refresh(),
    onError: fail,
  });
  const Connect = service === "mdblist" ? KeyConnect : DeviceConnect;
  return (
    <div className="flex items-center gap-2">
      <span className="w-16 text-xs">{t(NAMES[service])}</span>
      {account?.disconnected && (
        <Status tone="destructive" compact>
          {t("addon_access.scrobble.disconnected")}
        </Status>
      )}
      {account && !account.disconnected && (
        <Switch
          aria-label={t("addon_access.scrobble.report_named", named)}
          checked={account.enabled}
          disabled={toggle.isPending}
          onCheckedChange={(on) => toggle.mutate(on)}
        />
      )}
      {(!account || account.disconnected) && (
        <Button
          size="sm"
          variant="outline"
          aria-label={t("addon_access.scrobble.connect_title", named)}
          disabled={!available}
          onClick={() => setConnecting(true)}
        >
          {t("addon_access.scrobble.connect")}
        </Button>
      )}
      {account && (
        <Button
          size="sm"
          variant="ghost"
          aria-label={t("addon_access.scrobble.forget_named", named)}
          title={t("addon_access.scrobble.forget", named)}
          disabled={forget.isPending}
          onClick={() => forget.mutate()}
        >
          <Unplug className="size-4" />
        </Button>
      )}
      {connecting && (
        <Connect
          id={token.id}
          service={service}
          name={token.label}
          onClose={() => setConnecting(false)}
        />
      )}
    </div>
  );
}

/** MDBList has no device flow: the person's own API key. */
function KeyConnect({ id, service, name, onClose }: ConnectProps) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const [key, setKey] = useState("");
  const connect = useMutation({
    mutationFn: () =>
      body(
        api.POST("/api/v1/addon/tokens/{id}/mdblist/key", {
          params: { path: { id } },
          body: { api_key: key },
        }),
      ),
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: ["addon-tokens"] });
      toast.success(
        t("addon_access.scrobble.done", { name, service: t(NAMES[service]) }),
      );
      onClose();
    },
  });
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {t("addon_access.scrobble.connect_title", {
              name,
              service: t(NAMES[service]),
            })}
          </DialogTitle>
          <DialogDescription>
            {t("addon_access.scrobble.privacy")}
          </DialogDescription>
        </DialogHeader>
        <Field
          id="addon-mdblist-key"
          label={t("addon_access.scrobble.mdblist_key")}
          hint={t("addon_access.scrobble.mdblist_hint")}
        >
          <Input
            id="addon-mdblist-key"
            type="password"
            value={key}
            onChange={(e) => setKey(e.target.value)}
            {...notAPassword}
          />
        </Field>
        {connect.isError && <Failure error={connect.error} />}
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button
            disabled={key.trim() === "" || connect.isPending}
            onClick={() => connect.mutate()}
          >
            {t("addon_access.scrobble.connect")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** A device flow: a code to type at the service, then waiting for the approval. */
function DeviceConnect({ id, service, name, onClose }: ConnectProps) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const start = useQuery({
    // Its own root: refreshing the link list must not ask for a new code.
    queryKey: ["addon-scrobble-connect", id, service],
    queryFn: () =>
      body(
        api.POST("/api/v1/addon/tokens/{id}/{service}/connect", {
          params: { path: { id, service } },
        }),
      ),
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
      void body(
        api.POST("/api/v1/addon/tokens/{id}/{service}/connect/poll", {
          params: { path: { id, service } },
        }),
      ).then(
        (answer) => {
          setState(answer.state);
          if (answer.state === "connected") {
            void client.invalidateQueries({ queryKey: ["addon-tokens"] });
            toast.success(
              t("addon_access.scrobble.done", {
                name,
                service: t(NAMES[service]),
              }),
            );
            close.current();
          }
        },
        () => undefined,
      );
    }, interval * 1000);
    return () => window.clearInterval(timer);
  }, [start.data, state, id, service, interval, client, name, t]);
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {t("addon_access.scrobble.connect_title", {
              name,
              service: t(NAMES[service]),
            })}
          </DialogTitle>
          <DialogDescription>
            {t("addon_access.scrobble.privacy")}
          </DialogDescription>
        </DialogHeader>
        {start.isPending && (
          <Loader2 className="text-muted-foreground mx-auto animate-spin" />
        )}
        {start.isError && <Failure error={start.error} />}
        {start.data && (
          <div className="grid justify-items-center gap-2">
            <a
              className="text-primary underline"
              href={start.data.verification_url}
              target="_blank"
              rel="noreferrer"
            >
              {start.data.verification_url}
            </a>
            <code className="bg-muted rounded px-3 py-2 font-mono text-lg tracking-widest select-all">
              {start.data.user_code}
            </code>
            <p className="text-muted-foreground text-xs" role="status">
              {state === "pending" && t("watchlists.connect_dialog.waiting")}
              {state === "denied" && t("watchlists.connect_dialog.denied")}
              {(state === "expired" || state === "no_code") &&
                t("watchlists.connect_dialog.expired")}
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
