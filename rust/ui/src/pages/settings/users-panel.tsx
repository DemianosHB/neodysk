import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2, Plus, Trash2 } from "lucide-react";
import { toast } from "sonner";
import { api, body } from "../../api/client";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { ConfirmButton, Failure, Field, Loading } from "../../ui";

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
  const invalidate = () => void client.invalidateQueries({ queryKey: ["auth", "users"] });
  const add = useMutation({
    mutationFn: () => body(api.POST("/api/v1/auth/users", { body: { username, password } })),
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
  return (
    <div className="space-y-4">
      {users.isPending && <Loading />}
      {users.isError && <Failure error={users.error} />}
      {users.data && (
        <ul className="divide-border divide-y">
          {users.data.map((u) => (
            <li key={u.username} className="flex items-center gap-3 py-2">
              <span className="min-w-0 flex-1 truncate font-mono text-sm">{u.username}</span>
              <Badge variant={u.role === "admin" ? "default" : "secondary"}>
                {u.role === "admin" ? t("settings.access.users.role_admin") : t("settings.access.users.role_read_only")}
              </Badge>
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
        className="grid gap-3 sm:grid-cols-[1fr_1fr_auto]"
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
        <div className="flex items-end">
          <Button type="submit" variant="outline" disabled={add.isPending}>
            {add.isPending ? <Loader2 className="animate-spin" /> : <Plus />}
            {t("settings.access.users.add")}
          </Button>
        </div>
      </form>
      {(add.isError || remove.isError) && <Failure error={(add.error ?? remove.error) as Error} />}
      <p className="text-muted-foreground text-xs">{t("settings.access.users.hint")}</p>
    </div>
  );
}
