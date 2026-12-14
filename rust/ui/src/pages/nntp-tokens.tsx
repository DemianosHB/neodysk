import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Ban, Copy, Plus, Trash2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { api, body, type Schemas } from "../api/client";
import { ago, stamp } from "../format";
import { copyText, notAPassword } from "../settings";
import { ConfirmDialog, Empty, Failure, Field, Loading, SettingsSection, Status } from "../ui";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table";

type Token = Schemas["TokenView"];

const tokensKey = ["nntp-tokens"] as const;
const LIMIT_MAX = 1000;

/** The scoped tokens external NNTP clients sign in with (`/api/v1/nntp/tokens`). */
export function NntpTokens() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const tokens = useQuery({ queryKey: tokensKey, queryFn: () => body(api.GET("/api/v1/nntp/tokens")) });
  const [adding, setAdding] = useState(false);
  const [created, setCreated] = useState<string | null>(null);
  const [revoking, setRevoking] = useState<Token | null>(null);
  const [deleting, setDeleting] = useState<Token | null>(null);
  const refresh = () => client.invalidateQueries({ queryKey: tokensKey });
  const fail = (e: unknown) => toast.error((e as Error).message);

  const create = useMutation({
    mutationFn: (request: { name: string; max_connections: number }) =>
      body(api.POST("/api/v1/nntp/tokens", { body: request })),
    onSuccess: (made) => {
      setAdding(false);
      setCreated(made.secret);
      void refresh();
    },
    onError: fail,
  });
  const update = useMutation({
    mutationFn: (token: Token) =>
      body(
        api.PUT("/api/v1/nntp/tokens/{id}", {
          params: { path: { id: token.id } },
          body: { name: token.name, enabled: token.enabled, max_connections: token.max_connections },
        }),
      ),
    onSuccess: () => void refresh(),
    onError: fail,
  });
  const revoke = useMutation({
    mutationFn: (id: string) => body(api.POST("/api/v1/nntp/tokens/{id}/revoke", { params: { path: { id } } })),
    onSuccess: () => {
      setRevoking(null);
      toast.success(t("nntp.toast.revoked"));
      void refresh();
    },
    onError: fail,
  });
  const remove = useMutation({
    mutationFn: (id: string) => body(api.DELETE("/api/v1/nntp/tokens/{id}", { params: { path: { id } } })),
    onSuccess: () => {
      setDeleting(null);
      toast.success(t("nntp.toast.deleted"));
      void refresh();
    },
    onError: fail,
  });

  const title = t("nntp.tokens.title");
  const description = t("nntp.tokens.description");
  if (tokens.isPending) {
    return (
      <SettingsSection title={title} description={description}>
        <Loading />
      </SettingsSection>
    );
  }
  if (tokens.isError) {
    return (
      <SettingsSection title={title} description={description}>
        <Failure error={tokens.error as Error} />
      </SettingsSection>
    );
  }
  const rows = tokens.data.tokens;

  return (
    <SettingsSection
      title={title}
      description={description}
      actions={
        <Button size="sm" onClick={() => setAdding(true)}>
          <Plus className="size-4" /> {t("nntp.tokens.add")}
        </Button>
      }
    >
      {rows.length === 0 ? (
        <Empty title={t("nntp.tokens.empty.title")}>{t("nntp.tokens.empty.body")}</Empty>
      ) : (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>{t("nntp.tokens.column.name")}</TableHead>
              <TableHead>{t("nntp.tokens.column.limit")}</TableHead>
              <TableHead>{t("nntp.tokens.column.last_used")}</TableHead>
              <TableHead className="w-0" />
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map((token) => (
              <TableRow key={token.id}>
                <TableCell>
                  <div className="flex items-center gap-2">
                    {token.revoked_at == null ? (
                      <Switch
                        checked={token.enabled}
                        disabled={update.isPending}
                        onCheckedChange={(on) => update.mutate({ ...token, enabled: on })}
                        aria-label={t("nntp.tokens.enable", { name: token.name })}
                      />
                    ) : (
                      <Status tone="destructive" compact>
                        {t("nntp.tokens.revoked")}
                      </Status>
                    )}
                    <div>
                      <div className="font-medium">{token.name}</div>
                      <div className="text-muted-foreground text-xs" title={stamp(token.created_at)}>
                        {t("nntp.tokens.created", { when: ago(token.created_at) })}
                      </div>
                    </div>
                  </div>
                </TableCell>
                <TableCell className="text-sm">
                  {token.max_connections === 0 ? t("nntp.tokens.no_limit") : token.max_connections}
                </TableCell>
                <TableCell className="text-muted-foreground text-xs">
                  {token.last_used_at == null ? (
                    t("nntp.tokens.never_used")
                  ) : (
                    <span title={stamp(token.last_used_at)}>{ago(token.last_used_at)}</span>
                  )}
                </TableCell>
                <TableCell className="w-0">
                  <div className="flex items-center gap-1">
                    {token.revoked_at == null && (
                      <Button size="sm" variant="ghost" onClick={() => setRevoking(token)} title={t("nntp.tokens.revoke")}>
                        <Ban className="size-4" />
                      </Button>
                    )}
                    <Button size="sm" variant="ghost" onClick={() => setDeleting(token)} title={t("nntp.tokens.delete")}>
                      <Trash2 className="size-4" />
                    </Button>
                  </div>
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}

      <AddDialog open={adding} pending={create.isPending} onClose={() => setAdding(false)} onCreate={(r) => create.mutate(r)} />
      <SecretDialog secret={created} onClose={() => setCreated(null)} />
      <ConfirmDialog
        open={revoking !== null}
        onOpenChange={(open) => !open && setRevoking(null)}
        title={t("nntp.tokens.revoke_dialog.title")}
        message={t("nntp.tokens.revoke_dialog.message", { name: revoking?.name ?? "" })}
        confirm={t("nntp.tokens.revoke_dialog.confirm")}
        onConfirm={() => revoking && revoke.mutate(revoking.id)}
      />
      <ConfirmDialog
        open={deleting !== null}
        onOpenChange={(open) => !open && setDeleting(null)}
        title={t("nntp.tokens.delete_dialog.title")}
        message={t("nntp.tokens.delete_dialog.message", { name: deleting?.name ?? "" })}
        confirm={t("nntp.tokens.delete_dialog.confirm")}
        onConfirm={() => deleting && remove.mutate(deleting.id)}
      />
    </SettingsSection>
  );
}

function AddDialog({
  open,
  pending,
  onClose,
  onCreate,
}: {
  open: boolean;
  pending: boolean;
  onClose: () => void;
  onCreate: (request: { name: string; max_connections: number }) => void;
}) {
  const { t } = useTranslation();
  const [name, setName] = useState("");
  const [limit, setLimit] = useState(0);
  return (
    <Dialog open={open} onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("nntp.tokens.add")}</DialogTitle>
          <DialogDescription>{t("nntp.tokens.add_dialog.description")}</DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3">
          <Field id="nntp-token-name" label={t("nntp.tokens.field.name")}>
            <Input
              id="nntp-token-name"
              value={name}
              onChange={(e) => setName(e.target.value)}
              placeholder={t("nntp.tokens.placeholder.name")}
              {...notAPassword}
            />
          </Field>
          <Field id="nntp-token-limit" label={t("nntp.tokens.field.limit")} hint={t("nntp.tokens.hint.limit")}>
            <Input
              id="nntp-token-limit"
              type="number"
              min={0}
              max={LIMIT_MAX}
              className="font-mono"
              value={limit}
              onChange={(e) => setLimit(Math.min(LIMIT_MAX, Math.max(0, Math.trunc(Number(e.target.value)) || 0)))}
            />
          </Field>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button
            disabled={pending || name.trim() === ""}
            onClick={() => {
              onCreate({ name: name.trim(), max_connections: limit });
              setName("");
              setLimit(0);
            }}
          >
            {t("nntp.tokens.create")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

/** Shows a new token once; the server keeps only its hash. */
function SecretDialog({ secret, onClose }: { secret: string | null; onClose: () => void }) {
  const { t } = useTranslation();
  return (
    <Dialog open={secret !== null} onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{t("nntp.tokens.secret.title")}</DialogTitle>
          <DialogDescription>{t("nntp.tokens.secret.description")}</DialogDescription>
        </DialogHeader>
        <Alert>
          <AlertDescription>{t("nntp.tokens.secret.warning")}</AlertDescription>
        </Alert>
        <div className="flex items-center gap-2">
          <Input readOnly className="font-mono" value={secret ?? ""} aria-label={t("nntp.tokens.secret.label")} onFocus={(e) => e.currentTarget.select()} />
          <Button
            variant="outline"
            size="icon"
            title={t("nntp.tokens.secret.copy")}
            onClick={() =>
              secret !== null &&
              void copyText(secret).then(
                () => toast.success(t("common.copied")),
                (e: Error) => toast.error(e.message),
              )
            }
          >
            <Copy className="size-4" />
          </Button>
        </div>
        <DialogFooter>
          <Button onClick={onClose}>{t("nntp.tokens.secret.done")}</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
