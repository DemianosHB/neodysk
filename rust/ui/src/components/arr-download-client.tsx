import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Loader2, Plug } from "lucide-react";
import { useState, type KeyboardEvent } from "react";
import { useTranslation } from "react-i18next";
import { api, body, type Schemas } from "../api/client";
import { BASE_PATH } from "../base";
import { usePatchSettings, useSettings } from "../settings";
import { Field, Status, Toggle } from "../ui";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";

type Profile = Schemas["ArrProfile"];

const categories: Record<Profile, string> = {
  sonarr: "tv",
  radarr: "movies",
  lidarr: "audio",
  chaptarr: "books",
  whisparr: "movies",
  sportarr: "tv",
  holyarrs: "movies",
};

/** Where this page reaches the server: the best first guess for where the Arr does. */
function suggestion(publicUrl: string) {
  let url: URL | undefined;
  try {
    url = publicUrl.trim() ? new URL(publicUrl) : undefined;
  } catch {
    url = undefined;
  }
  const { protocol, hostname, port, pathname } = url ?? new URL(`${location.origin}${BASE_PATH}`);
  return {
    host: hostname,
    port: port || (protocol === "https:" ? "443" : "80"),
    useSsl: protocol === "https:",
    urlBase: pathname.replace(/\/+$/, ""),
  };
}

/**
 * Adds this install to a saved Arr as its SABnzbd download client. Not a `form`: it sits
 * inside the Arr sheet's and the wizard's, so Enter is handled here.
 */
export function AddDownloadClient({ id, profile, onAdded }: { id: string; profile: Profile; onAdded?: () => void }) {
  const settings = useSettings();
  if (!settings.data) return null;
  return <Fields key={id} id={id} profile={profile} onAdded={onAdded} view={settings.data} />;
}

function Fields({
  id,
  profile,
  view,
  onAdded,
}: {
  id: string;
  profile: Profile;
  view: NonNullable<ReturnType<typeof useSettings>["data"]>;
  onAdded?: () => void;
}) {
  const { t } = useTranslation();
  const client = useQueryClient();
  const save = usePatchSettings();
  const [form, setForm] = useState(() => ({ ...suggestion(view.settings.network.public_url), category: categories[profile] }));
  const category = form.category.trim();
  const missing = category !== "" && !view.settings.sab.categories.includes(category);
  const add = useMutation({
    mutationFn: async () => {
      if (missing) {
        await save.mutateAsync({ changes: { sab: { categories: [...view.settings.sab.categories, category] } }, revision: view.revision });
      }
      return body(
        api.POST("/api/v1/arr/{id}/download-client", {
          params: { path: { id } },
          body: { host: form.host.trim(), port: Number(form.port), use_ssl: form.useSsl, url_base: form.urlBase.trim(), category },
        }),
      );
    },
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: ["arr-status"] });
      onAdded?.();
    },
  });
  const submit = () => {
    if (!add.isPending) add.mutate();
  };
  const enter = (event: KeyboardEvent) => {
    if (event.key === "Enter" && (event.target as HTMLElement).tagName === "INPUT") {
      event.preventDefault();
      submit();
    }
  };
  const set = (changes: Partial<typeof form>) => {
    add.reset();
    setForm({ ...form, ...changes });
  };
  if (add.data) {
    return (
      <Status tone="success" wrap>
        {add.data.created ? t("arr.client.added", { name: add.data.name }) : t("arr.client.exists", { name: add.data.name })}
      </Status>
    );
  }
  return (
    <div className="flex flex-col gap-3" onKeyDown={enter}>
      <Field id="arr-client-host" label={t("arr.client.host")} hint={t("arr.client.host_hint")}>
        <Input id="arr-client-host" value={form.host} onChange={(e) => set({ host: e.target.value })} />
      </Field>
      <div className="flex flex-wrap gap-3">
        <Field id="arr-client-port" label={t("arr.client.port")}>
          <Input id="arr-client-port" type="number" className="w-28" value={form.port} onChange={(e) => set({ port: e.target.value })} />
        </Field>
        <Field id="arr-client-category" label={t("arr.client.category")}>
          <Input id="arr-client-category" className="w-40" value={form.category} onChange={(e) => set({ category: e.target.value })} />
        </Field>
      </div>
      <Field id="arr-client-base" label={t("arr.client.url_base")}>
        <Input id="arr-client-base" value={form.urlBase} onChange={(e) => set({ urlBase: e.target.value })} />
      </Field>
      <Toggle id="arr-client-ssl" label={t("arr.client.ssl")} checked={form.useSsl} onChange={(useSsl) => set({ useSsl })} />
      {missing && <p className="text-muted-foreground text-xs">{t("arr.client.new_category", { category })}</p>}
      {(add.error ?? save.error) && (
        // The Arr and the server write the reason.
        <Status tone="destructive" wrap>
          <span lang="en">{(add.error ?? save.error)?.message}</span>
        </Status>
      )}
      <Button type="button" className="h-auto min-h-8 self-start whitespace-normal" disabled={add.isPending} onClick={submit}>
        {add.isPending ? <Loader2 className="animate-spin" /> : <Plug />} {t("arr.client.add")}
      </Button>
      <a
        className="text-primary self-start text-xs underline"
        href="https://github.com/DemianosHB/neodysk/wiki/Connect-Arr-Apps"
        target="_blank"
        rel="noreferrer"
      >
        {t("arr.client.manual")}
      </a>
    </div>
  );
}
