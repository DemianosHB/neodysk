import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { Schemas } from "../api/client";
import { bytes, day } from "../format";
import { notAPassword } from "../settings";
import { Field } from "../ui";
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

type Token = Schemas["AddonTokenView"];
export type Limits = Schemas["UpdateAddonToken"];

/** Whether the link is past its end date. */
export const expired = (token: Token) =>
  token.expires_at != null && token.expires_at <= Date.now();

/** What one link used this month, and the limits it has. */
export function LimitsCell({ token }: { token: Token }) {
  const { t } = useTranslation();
  const limits = [
    token.max_streams > 0 &&
      t("addon_access.limits.streams_value", { count: token.max_streams }),
    token.max_mb_per_sec > 0 &&
      t("addon_access.limits.speed_value", { value: token.max_mb_per_sec }),
    token.monthly_gb > 0 &&
      t("addon_access.limits.data_value", { value: token.monthly_gb }),
    token.expires_at != null &&
      t("addon_access.limits.until_value", {
        // The last day the link works.
        day: day(token.expires_at - 1),
      }),
  ].filter(Boolean);
  return (
    <div className="text-xs">
      <div>
        {t("addon_access.limits.used", { bytes: bytes(token.used_bytes) })}
      </div>
      <div className="text-muted-foreground">
        {limits.length > 0 ? limits.join(" · ") : t("addon_access.limits.none")}
      </div>
    </div>
  );
}

const pad = (n: number) => String(n).padStart(2, "0");

/** The last day a link that ends at `ms` works, as a date input holds it. */
const lastDay = (ms: number) => {
  const d = new Date(ms - 1);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
};

/** The moment a link whose last day is `value` ends: the next local midnight. */
const endOfDay = (value: string) => {
  const [y = 0, m = 1, d = 1] = value.split("-").map(Number);
  return new Date(y, m - 1, d + 1).getTime();
};

export function LimitsDialog({
  token,
  pending,
  onClose,
  onSave,
}: {
  token: Token;
  pending: boolean;
  onClose: () => void;
  onSave: (limits: Limits) => void;
}) {
  const { t } = useTranslation();
  const text = (n: number) => (n > 0 ? String(n) : "");
  const [label, setLabel] = useState(token.label);
  const [streams, setStreams] = useState(text(token.max_streams));
  const [speed, setSpeed] = useState(text(token.max_mb_per_sec));
  const [data, setData] = useState(text(token.monthly_gb));
  const [until, setUntil] = useState(
    token.expires_at == null ? "" : lastDay(token.expires_at),
  );
  const whole = (value: string) => Math.max(0, Math.trunc(Number(value) || 0));
  const number = (
    id: string,
    name: string,
    value: string,
    set: (v: string) => void,
  ) => (
    <Field id={id} label={name}>
      <Input
        id={id}
        type="number"
        min={0}
        step={1}
        value={value}
        placeholder={t("addon_access.limits.unlimited")}
        onChange={(e) => set(e.target.value)}
      />
    </Field>
  );
  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {t("addon_access.limits.title", { name: token.label })}
          </DialogTitle>
          <DialogDescription>
            {t("addon_access.limits.description")}
          </DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3">
          <Field id="addon-limit-label" label={t("addon_access.field.label")}>
            <Input
              id="addon-limit-label"
              value={label}
              maxLength={100}
              onChange={(e) => setLabel(e.target.value)}
              {...notAPassword}
            />
          </Field>
          {number(
            "addon-limit-streams",
            t("addon_access.limits.streams"),
            streams,
            setStreams,
          )}
          {number(
            "addon-limit-speed",
            t("addon_access.limits.speed"),
            speed,
            setSpeed,
          )}
          {number(
            "addon-limit-data",
            t("addon_access.limits.data"),
            data,
            setData,
          )}
          <Field id="addon-limit-until" label={t("addon_access.limits.until")}>
            <Input
              id="addon-limit-until"
              type="date"
              value={until}
              onChange={(e) => setUntil(e.target.value)}
            />
          </Field>
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button
            disabled={pending || label.trim() === ""}
            onClick={() =>
              onSave({
                label: label.trim(),
                max_streams: whole(streams),
                max_mb_per_sec: whole(speed),
                monthly_gb: whole(data),
                expires_at: until === "" ? null : endOfDay(until),
              })
            }
          >
            {t("common.save")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
