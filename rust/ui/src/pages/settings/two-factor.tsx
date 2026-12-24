import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { Loader2 } from "lucide-react";
import qrcode from "qrcode-generator";
import { toast } from "sonner";
import { api, body, type Schemas } from "../../api/client";
import { useAuth } from "../../auth";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Failure, Field } from "../../ui";

/** The `otpauth://` link as a QR code. Drawn dark on white whatever the theme, so apps can read it. */
function Qr({ uri, label }: { uri: string; label: string }) {
  const code = qrcode(0, "M");
  code.addData(uri);
  code.make();
  const size = code.getModuleCount();
  const quiet = 4;
  let path = "";
  for (let row = 0; row < size; row++) {
    for (let col = 0; col < size; col++) {
      if (code.isDark(row, col)) path += `M${col + quiet} ${row + quiet}h1v1h-1z`;
    }
  }
  const side = size + quiet * 2;
  return (
    <svg
      role="img"
      aria-label={label}
      viewBox={`0 0 ${side} ${side}`}
      shapeRendering="crispEdges"
      className="size-48 rounded-md border bg-white"
    >
      <path d={path} fill="#000" />
    </svg>
  );
}

/** Settings → Password → Two-factor authentication, for the signed-in local account. */
export function TwoFactor() {
  const { t } = useTranslation();
  const client = useQueryClient();
  const auth = useAuth();
  const [enrol, setEnrol] = useState(false);
  const [disable, setDisable] = useState(false);
  const enabled = !!auth.data?.totp;
  const status = useQuery({
    queryKey: ["auth", "totp"],
    queryFn: () => body(api.GET("/api/v1/auth/totp")),
    enabled: enabled && auth.data?.method === "password",
  });
  // Two-factor belongs to a local account; an SSO session, or none, has nothing to set.
  if (auth.data?.method !== "password") return null;
  const refresh = () => void client.invalidateQueries({ queryKey: ["auth"] });
  return (
    <div id="two-factor" className="flex flex-wrap items-start justify-between gap-4">
      <div>
        <p className="text-sm font-medium">{t("settings.access.totp.label")}</p>
        <p className="text-muted-foreground mt-1 text-xs">
          {enabled
            ? t("settings.access.totp.on", { count: status.data?.recovery_codes_left ?? 0 })
            : t("settings.access.totp.hint")}
        </p>
      </div>
      {enabled ? (
        <Button type="button" variant="outline" onClick={() => setDisable(true)}>
          {t("settings.access.totp.turn_off")}
        </Button>
      ) : (
        <Button type="button" variant="outline" onClick={() => setEnrol(true)}>
          {t("settings.access.totp.turn_on")}
        </Button>
      )}
      {enrol && (
        <Enrol
          onClose={() => {
            setEnrol(false);
            refresh();
          }}
        />
      )}
      {disable && (
        <TurnOff
          onClose={(done) => {
            setDisable(false);
            if (done) {
              toast.success(t("settings.access.totp.turned_off"));
              refresh();
            }
          }}
        />
      )}
    </div>
  );
}

function Enrol({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation();
  const [code, setCode] = useState("");
  const [recovery, setRecovery] = useState<string[] | null>(null);
  const setup = useQuery({
    queryKey: ["auth", "totp", "setup"],
    queryFn: () => body(api.POST("/api/v1/auth/totp/setup")),
    // A secret is made once per dialog; refetching would replace it under the user's phone.
    staleTime: Infinity,
    gcTime: 0,
    retry: false,
  });
  const confirm = useMutation({
    mutationFn: () => body(api.POST("/api/v1/auth/totp/confirm", { body: { code } })),
    onSuccess: (data) => setRecovery(data.recovery_codes),
  });
  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent>
        {recovery ? (
          <div className="grid gap-4">
            <DialogHeader>
              <DialogTitle>{t("settings.access.totp.recovery_title")}</DialogTitle>
              <DialogDescription>{t("settings.access.totp.recovery_description")}</DialogDescription>
            </DialogHeader>
            <ul className="bg-muted grid grid-cols-2 gap-2 rounded-md p-3 font-mono text-sm" aria-label={t("settings.access.totp.recovery_title")}>
              {recovery.map((c) => (
                <li key={c}>{c}</li>
              ))}
            </ul>
            <DialogFooter>
              <Button type="button" onClick={onClose}>
                {t("settings.access.totp.recovery_saved")}
              </Button>
            </DialogFooter>
          </div>
        ) : (
          // The dialog renders inside the settings form in React's tree; stop the submit from reaching it.
          <form
            className="grid gap-4"
            onSubmit={(e) => {
              e.preventDefault();
              e.stopPropagation();
              confirm.mutate();
            }}
          >
            <DialogHeader>
              <DialogTitle>{t("settings.access.totp.turn_on")}</DialogTitle>
              <DialogDescription>{t("settings.access.totp.enrol_description")}</DialogDescription>
            </DialogHeader>
            {setup.isPending && <Loader2 className="text-muted-foreground mx-auto animate-spin" />}
            {setup.isError && <Failure error={setup.error} />}
            {setup.data && <Secret setup={setup.data} />}
            <Field id="totp-confirm-code" label={t("settings.access.totp.code")} hint={t("settings.access.totp.code_hint")}>
              <Input
                id="totp-confirm-code"
                inputMode="numeric"
                autoComplete="one-time-code"
                pattern="[0-9 ]*"
                required
                value={code}
                onChange={(e) => setCode(e.target.value)}
              />
            </Field>
            {confirm.isError && <Failure error={confirm.error} />}
            <DialogFooter>
              <Button type="button" variant="outline" onClick={onClose}>
                {t("common.cancel")}
              </Button>
              <Button disabled={!setup.data || confirm.isPending || code.trim() === ""}>
                {confirm.isPending && <Loader2 className="animate-spin" />}
                {t("settings.access.totp.confirm")}
              </Button>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
    </Dialog>
  );
}

function Secret({ setup }: { setup: Schemas["TotpSetup"] }) {
  const { t } = useTranslation();
  return (
    <div className="grid justify-items-center gap-2">
      <Qr uri={setup.uri} label={t("settings.access.totp.qr")} />
      <p className="text-muted-foreground text-xs">{t("settings.access.totp.secret")}</p>
      <code className="bg-muted rounded px-2 py-1 font-mono text-xs break-all select-all">{setup.secret}</code>
    </div>
  );
}

function TurnOff({ onClose }: { onClose: (done: boolean) => void }) {
  const { t } = useTranslation();
  const [password, setPassword] = useState("");
  const [code, setCode] = useState("");
  const off = useMutation({
    mutationFn: () => body(api.DELETE("/api/v1/auth/totp", { body: { password, code } })),
    onSuccess: () => onClose(true),
  });
  return (
    <Dialog open onOpenChange={(open) => !open && onClose(false)}>
      <DialogContent>
        <form
          className="grid gap-4"
          onSubmit={(e) => {
            e.preventDefault();
            e.stopPropagation();
            off.mutate();
          }}
        >
          <DialogHeader>
            <DialogTitle>{t("settings.access.totp.turn_off")}</DialogTitle>
            <DialogDescription>{t("settings.access.totp.off_description")}</DialogDescription>
          </DialogHeader>
          <Field id="totp-off-password" label={t("settings.access.password.current")}>
            <Input
              id="totp-off-password"
              type="password"
              autoComplete="current-password"
              required
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          </Field>
          <Field id="totp-off-code" label={t("settings.access.totp.code")} hint={t("settings.access.totp.off_code_hint")}>
            <Input
              id="totp-off-code"
              autoComplete="one-time-code"
              autoCapitalize="none"
              spellCheck={false}
              required
              value={code}
              onChange={(e) => setCode(e.target.value)}
            />
          </Field>
          {off.isError && <Failure error={off.error} />}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => onClose(false)}>
              {t("common.cancel")}
            </Button>
            <Button variant="destructive" disabled={off.isPending}>
              {off.isPending && <Loader2 className="animate-spin" />}
              {t("settings.access.totp.turn_off")}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
