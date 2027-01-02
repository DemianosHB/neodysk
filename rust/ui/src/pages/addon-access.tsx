import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Ban, Copy, Gauge, Plus, Trash2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import { appOrigin } from "../base";
import { ago, stamp } from "../format";
import {
  copyText,
  notAPassword,
  usePatchSettings,
  useSettings,
} from "../settings";
import {
  ConfirmDialog,
  Empty,
  Field,
  Loading,
  NotRefreshed,
  ReadFailure,
  SettingsSection,
  Status,
} from "../ui";
import {
  expired,
  LimitsCell,
  LimitsDialog,
  type Limits,
} from "./addon-limits";
import { ScrobbleApps, ScrobbleCell } from "./addon-scrobble";
import { Alert, AlertDescription } from "@/components/ui/alert";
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
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";

type Token = Schemas["AddonTokenView"];

const tokensKey = ["addon-tokens"] as const;

/** The addon install URL of one access token; `secret` is shown once, when it is created. */
const installUrl = (secret: string) =>
  appOrigin() + "/adapters/addon/" + secret + "/manifest.json";

/** Per-person addon access links (`/api/v1/addon/tokens`): one URL each, revoked alone. */
export function AddonAccess() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const settings = useSettings();
  const patch = usePatchSettings();
  const tokens = useQuery({
    queryKey: tokensKey,
    queryFn: () => body(api.GET("/api/v1/addon/tokens")),
  });
  const [adding, setAdding] = useState(false);
  const [created, setCreated] = useState<string | null>(null);
  const [revoking, setRevoking] = useState<Token | null>(null);
  const [deleting, setDeleting] = useState<Token | null>(null);
  const [limiting, setLimiting] = useState<Token | null>(null);
  const refresh = () => client.invalidateQueries({ queryKey: tokensKey });
  const fail = (e: unknown) => toast.error((e as Error).message);

  const create = useMutation({
    mutationFn: (request: { label: string; profile_token: string }) =>
      body(api.POST("/api/v1/addon/tokens", { body: request })),
    onSuccess: (made) => {
      setAdding(false);
      setCreated(made.secret);
      void refresh();
    },
    onError: fail,
  });
  const revoke = useMutation({
    mutationFn: (id: string) =>
      body(
        api.POST("/api/v1/addon/tokens/{id}/revoke", {
          params: { path: { id } },
        }),
      ),
    onSuccess: () => {
      setRevoking(null);
      toast.success(t("addon_access.toast.revoked"));
      void refresh();
    },
    onError: fail,
  });
  const remove = useMutation({
    mutationFn: (id: string) =>
      body(
        api.DELETE("/api/v1/addon/tokens/{id}", { params: { path: { id } } }),
      ),
    onSuccess: () => {
      setDeleting(null);
      toast.success(t("addon_access.toast.deleted"));
      void refresh();
    },
    onError: fail,
  });

  const limit = useMutation({
    mutationFn: ({ id, limits }: { id: string; limits: Limits }) =>
      body(
        api.PUT("/api/v1/addon/tokens/{id}", {
          params: { path: { id } },
          body: limits,
        }),
      ),
    onSuccess: () => {
      setLimiting(null);
      toast.success(t("addon_access.toast.saved"));
      void refresh();
    },
    onError: fail,
  });

  const title = t("addon_access.title");
  const description = t("addon_access.description");
  if (!tokens.data || !settings.data) {
    return (
      <SettingsSection title={title} description={description}>
        <ReadFailure query={[tokens, settings]} />
        {!tokens.error && !settings.error && <Loading />}
      </SettingsSection>
    );
  }
  const rows = tokens.data.tokens;
  const view = settings.data;
  const profiles = view.settings.profiles.profiles;
  const required = view.settings.addon.require_access_tokens;

  return (
    <SettingsSection
      title={title}
      description={description}
      actions={
        <Button
          size="sm"
          onClick={() => setAdding(true)}
          disabled={profiles.length === 0}
        >
          <Plus className="size-4" /> {t("addon_access.add")}
        </Button>
      }
    >
      <NotRefreshed query={[tokens, settings]} />
      <div className="flex flex-col gap-4">
        <Field
          id="addon-require-access"
          label={t("addon_access.require")}
          hint={t("addon_access.require_hint")}
        >
          <Switch
            id="addon-require-access"
            checked={required}
            disabled={patch.isPending}
            onCheckedChange={(on) =>
              patch.mutate(
                {
                  changes: { addon: { require_access_tokens: on } },
                  revision: view.revision,
                },
                { onError: fail },
              )
            }
          />
        </Field>
        {rows.length === 0 ? (
          <Empty title={t("addon_access.empty.title")}>
            {t("addon_access.empty.body")}
          </Empty>
        ) : (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{t("addon_access.column.label")}</TableHead>
                <TableHead>{t("addon_access.column.profile")}</TableHead>
                <TableHead>{t("addon_access.column.last_used")}</TableHead>
                <TableHead>{t("addon_access.column.limits")}</TableHead>
                <TableHead>{t("addon_access.column.scrobble")}</TableHead>
                <TableHead className="w-0" />
              </TableRow>
            </TableHeader>
            <TableBody>
              {rows.map((token) => (
                <TableRow key={token.id}>
                  <TableCell>
                    <div className="flex items-center gap-2">
                      {token.revoked_at != null && (
                        <Status tone="destructive" compact>
                          {t("addon_access.revoked")}
                        </Status>
                      )}
                      {token.revoked_at == null && expired(token) && (
                        <Status tone="warning" compact>
                          {t("addon_access.expired")}
                        </Status>
                      )}
                      <div>
                        <div className="font-medium">{token.label}</div>
                        <div
                          className="text-muted-foreground text-xs"
                          title={stamp(token.created_at)}
                        >
                          {t("addon_access.created", {
                            when: ago(token.created_at),
                          })}
                        </div>
                      </div>
                    </div>
                  </TableCell>
                  <TableCell className="text-sm">
                    {token.profile_missing
                      ? t("addon_access.profile_missing")
                      : token.profile_name}
                  </TableCell>
                  <TableCell className="text-muted-foreground text-xs">
                    {token.last_used_at == null ? (
                      t("addon_access.never_used")
                    ) : (
                      <span title={stamp(token.last_used_at)}>
                        {ago(token.last_used_at)}
                      </span>
                    )}
                  </TableCell>
                  <TableCell>
                    <LimitsCell token={token} />
                  </TableCell>
                  <TableCell>
                    <ScrobbleCell
                      token={token}
                      available={tokens.data.services}
                    />
                  </TableCell>
                  <TableCell className="w-0">
                    <div className="flex items-center gap-1">
                      {token.revoked_at == null && (
                        <Button
                          size="sm"
                          variant="ghost"
                          aria-label={t("addon_access.limits.edit_named", {
                            name: token.label,
                          })}
                          title={t("addon_access.limits.edit")}
                          onClick={() => setLimiting(token)}
                        >
                          <Gauge className="size-4" />
                        </Button>
                      )}
                      {token.revoked_at == null && (
                        <Button
                          size="sm"
                          variant="ghost"
                          aria-label={t("addon_access.revoke_named", {
                            name: token.label,
                          })}
                          title={t("addon_access.revoke")}
                          onClick={() => setRevoking(token)}
                        >
                          <Ban className="size-4" />
                        </Button>
                      )}
                      <Button
                        size="sm"
                        variant="ghost"
                        aria-label={t("addon_access.delete_named", {
                          name: token.label,
                        })}
                        title={t("addon_access.delete")}
                        onClick={() => setDeleting(token)}
                      >
                        <Trash2 className="size-4" />
                      </Button>
                    </div>
                  </TableCell>
                </TableRow>
              ))}
            </TableBody>
          </Table>
        )}
        <ScrobbleApps />
      </div>

      <AddDialog
        open={adding}
        pending={create.isPending}
        profiles={profiles.map((p) => ({ token: p.token, name: p.name }))}
        onClose={() => setAdding(false)}
        onCreate={(r) => create.mutate(r)}
      />
      {limiting && (
        <LimitsDialog
          key={limiting.id}
          token={limiting}
          pending={limit.isPending}
          onClose={() => setLimiting(null)}
          onSave={(limits) => limit.mutate({ id: limiting.id, limits })}
        />
      )}
      <SecretDialog secret={created} onClose={() => setCreated(null)} />
      <ConfirmDialog
        open={revoking !== null}
        onOpenChange={(open) => !open && setRevoking(null)}
        title={t("addon_access.revoke_dialog.title")}
        message={t("addon_access.revoke_dialog.message", {
          name: revoking?.label ?? "",
        })}
        confirm={t("addon_access.revoke_dialog.confirm")}
        onConfirm={() => revoking && revoke.mutate(revoking.id)}
      />
      <ConfirmDialog
        open={deleting !== null}
        onOpenChange={(open) => !open && setDeleting(null)}
        title={t("addon_access.delete_dialog.title")}
        message={t("addon_access.delete_dialog.message", {
          name: deleting?.label ?? "",
        })}
        confirm={t("addon_access.delete_dialog.confirm")}
        onConfirm={() => deleting && remove.mutate(deleting.id)}
      />
    </SettingsSection>
  );
}

function AddDialog({
  open,
  pending,
  profiles,
  onClose,
  onCreate,
}: {
  open: boolean;
  pending: boolean;
  profiles: { token: string; name: string }[];
  onClose: () => void;
  onCreate: (request: { label: string; profile_token: string }) => void;
}) {
  const { t } = useTranslation();
  const [label, setLabel] = useState("");
  const [chosen, setChosen] = useState("");
  const profile = profiles.some((p) => p.token === chosen)
    ? chosen
    : (profiles[0]?.token ?? "");
  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("addon_access.add")}</DialogTitle>
          <DialogDescription>
            {t("addon_access.add_dialog.description")}
          </DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3">
          <Field id="addon-access-label" label={t("addon_access.field.label")}>
            <Input
              id="addon-access-label"
              value={label}
              onChange={(e) => setLabel(e.target.value)}
              placeholder={t("addon_access.placeholder.label")}
              maxLength={100}
              {...notAPassword}
            />
          </Field>
          <Field
            id="addon-access-profile"
            label={t("addon_access.field.profile")}
            hint={t("addon_access.hint.profile")}
          >
            <Select value={profile} onValueChange={setChosen}>
              <SelectTrigger id="addon-access-profile">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {profiles.map((p) => (
                  <SelectItem key={p.token} value={p.token}>
                    {p.name}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </Field>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button
            disabled={pending || label.trim() === "" || profile === ""}
            onClick={() => {
              onCreate({ label: label.trim(), profile_token: profile });
              setLabel("");
            }}
          >
            {t("addon_access.create")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** Shows the new install URL once; the server keeps only the token's hash. */
function SecretDialog({
  secret,
  onClose,
}: {
  secret: string | null;
  onClose: () => void;
}) {
  const { t } = useTranslation();
  const url = secret === null ? "" : installUrl(secret);
  return (
    <Dialog open={secret !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("addon_access.secret.title")}</DialogTitle>
          <DialogDescription>
            {t("addon_access.secret.description")}
          </DialogDescription>
        </DialogHeader>
        <Alert>
          <AlertDescription>
            {t("addon_access.secret.warning")}
          </AlertDescription>
        </Alert>
        <div className="flex items-center gap-2">
          <Input
            readOnly
            className="font-mono"
            value={url}
            aria-label={t("addon_access.secret.label")}
            onFocus={(e) => e.currentTarget.select()}
          />
          <Button
            variant="outline"
            size="icon"
            title={t("addon_access.secret.copy")}
            onClick={() =>
              void copyText(url).then(
                () => toast.success(t("common.copied")),
                (e: Error) => toast.error(e.message),
              )
            }
          >
            <Copy className="size-4" />
          </Button>
        </div>
        <DialogFooter>
          <Button onClick={onClose}>{t("addon_access.secret.done")}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
