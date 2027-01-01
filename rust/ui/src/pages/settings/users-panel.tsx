import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2, Plus, ShieldOff, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { api, body } from "../../api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { ConfirmButton, Failure, Field, Loading, ReadFailure } from "../../ui";

const roleLabels = {
  admin: "settings.access.users.role_admin",
  user: "settings.access.users.role_user",
  read_only: "settings.access.users.role_read_only",
} as const;

/** The sign-in accounts and their roles. Admin-only: read-only accounts cannot list or change users. */
export function UsersPanel() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const users = useQuery({
    queryKey: ["auth", "users"],
    queryFn: () => body(api.GET("/api/v1/auth/users")),
  });
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [role, setRole] = useState<"read_only" | "user">("read_only");
  const invalidate = () => void client.invalidateQueries({ queryKey: ["auth", "users"] });
  const add = useMutation({
    mutationFn: () => body(api.POST("/api/v1/auth/users", { body: { username, password, role } })),
    onSuccess: () => {
      setUsername("");
      setPassword("");
      toast.success(t("settings.access.users.created"));
      invalidate();
    },
  });
  const remove = useMutation({
    mutationFn: (name: string) =>
      body(api.DELETE("/api/v1/auth/users/{username}", { params: { path: { username: name } } })),
    onSuccess: () => {
      toast.success(t("settings.access.users.deleted"));
      invalidate();
    },
  });
  const resetTotp = useMutation({
    mutationFn: (name: string) =>
      body(api.DELETE("/api/v1/auth/users/{username}/totp", { params: { path: { username: name } } })),
    onSuccess: () => {
      toast.success(t("settings.access.users.totp_reset_done"));
      invalidate();
    },
  });
  return (
    <div className="space-y-4">
      {!users.data && !users.error && <Loading />}
      <ReadFailure query={users} />
      {users.data && (
        <ul className="divide-border divide-y">
          {users.data.map((u) => (
            <li key={u.username} className="flex items-center gap-3 py-2">
              <span className="min-w-0 flex-1 truncate font-mono text-sm">{u.username}</span>
              <Badge variant={u.role === "admin" ? "default" : "secondary"}>
                {t(roleLabels[u.role])}
              </Badge>
              {u.totp && <Badge variant="outline">{t("settings.access.users.totp")}</Badge>}
              {u.passkeys > 0 && <Badge variant="outline">{t("settings.access.users.passkeys", { count: u.passkeys })}</Badge>}
              {(u.totp || u.passkeys > 0) && (
                <ConfirmButton
                  label={t("settings.access.users.totp_reset", { name: u.username })}
                  icon={<ShieldOff />}
                  variant="outline"
                  size="icon-sm"
                  title={t("settings.access.users.totp_reset_title", { name: u.username })}
                  message={t("settings.access.users.totp_reset_message")}
                  confirm={t("settings.access.users.totp_reset_confirm")}
                  onConfirm={() => resetTotp.mutate(u.username)}
                />
              )}
              {u.role !== "admin" && (
                <ConfirmButton
                  label={t("settings.access.users.delete", { name: u.username })}
                  icon={<Trash2 />}
                  variant="destructive"
                  size="icon-sm"
                  title={t("settings.access.users.delete_title", { name: u.username })}
                  message={t("settings.access.users.delete_message")}
                  confirm={t("settings.access.users.delete_confirm")}
                  onConfirm={() => remove.mutate(u.username)}
                />
              )}
            </li>
          ))}
        </ul>
      )}
      <form
        className="grid gap-3 sm:grid-cols-[1fr_1fr_auto_auto]"
        onSubmit={(e) => {
          e.preventDefault();
          e.stopPropagation();
          add.mutate();
        }}
      >
        <Field id="new-user-name" label={t("settings.access.users.new")}>
          <Input
            id="new-user-name"
            autoComplete="off"
            required
            placeholder={t("settings.access.users.username")}
            value={username}
            onChange={(e) => setUsername(e.target.value)}
          />
        </Field>
        <Field
          id="new-user-password"
          label={t("settings.access.users.password")}
          hint={t("settings.access.password.new_hint")}
        >
          <Input
            id="new-user-password"
            type="password"
            autoComplete="new-password"
            minLength={8}
            required
            value={password}
            onChange={(e) => setPassword(e.target.value)}
          />
        </Field>
        <div className="space-y-1.5">
          <Label htmlFor="new-user-role">{t("settings.access.users.role")}</Label>
          <Select value={role} onValueChange={(v) => setRole(v as typeof role)}>
            <SelectTrigger id="new-user-role" className="w-40">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="read_only">{t("settings.access.users.role_read_only")}</SelectItem>
              <SelectItem value="user">{t("settings.access.users.role_user")}</SelectItem>
            </SelectContent>
          </Select>
        </div>
        <div className="flex items-end">
          <Button type="submit" variant="outline" disabled={add.isPending}>
            {add.isPending ? <Loader2 className="animate-spin" /> : <Plus />}
            {t("settings.access.users.add")}
          </Button>
        </div>
      </form>
      {(add.isError || remove.isError || resetTotp.isError) && (
        <Failure error={(add.error ?? remove.error ?? resetTotp.error) as Error} />
      )}
      <p className="text-muted-foreground text-xs">{t("settings.access.users.hint")}</p>
    </div>
  );
}
