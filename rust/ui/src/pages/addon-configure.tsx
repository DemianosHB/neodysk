import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { appOrigin, withBase } from "../base";
import { Check, Copy, Loader2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { useParams } from "react-router";
import { toast } from "sonner";
import { configureProfiles, saveConfigureSelection } from "../api/fork";
import { copyText } from "../settings";
import { useTitle } from "../ui";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";

/**
 * The addon's configure page (#316), opened by Stremio while the addon is installed:
 * `/adapters/addon/:token/configure`. It sits outside the app shell and needs no sign-in,
 * because the token in the URL is what authenticates the request, so it shows the profiles
 * the user can search with and nothing else.
 */
export function AddonConfigure() {
  const { t } = useTranslation();
  const { token = "" } = useParams();
  useTitle(t("addon_configure.tab"));
  const client = useQueryClient();
  const profiles = useQuery({
    queryKey: ["addon-configure", token],
    queryFn: () => configureProfiles(token),
  });
  const [picked, setPicked] = useState<string | null>();
  const [saved, setSaved] = useState(false);
  const selected = picked === undefined ? (profiles.data?.selected ?? null) : picked;
  const save = useMutation({
    mutationFn: (profile: string | null) => saveConfigureSelection(token, profile),
    onSuccess: (data) => {
      setPicked(data.selected);
      setSaved(true);
      void client.invalidateQueries({ queryKey: ["addon-configure", token] });
    },
    onError: (error) => toast.error((error as Error).message),
  });
  const manifest = appOrigin() + "/adapters/addon/" + token + "/manifest.json";

  return (
    <main className="grid min-h-screen place-items-center p-4">
      <div className="w-full max-w-sm space-y-6">
        <div className="flex flex-col items-center gap-3 text-center">
          <img src={withBase("/mark.svg")} alt="" className="size-12" />
          <div>
            <h1 className="text-xl font-medium tracking-tight">{t("addon_configure.title")}</h1>
            <p className="text-muted-foreground mt-1">{t("addon_configure.description")}</p>
          </div>
        </div>
        <div className="bg-card space-y-4 rounded-lg border p-5">
          {profiles.isPending && (
            <p className="text-muted-foreground flex items-center gap-2 text-sm">
              <Loader2 className="size-4 animate-spin" /> {t("addon_configure.loading")}
            </p>
          )}
          {profiles.isError && (
            <Alert variant="destructive">
              <AlertTitle>{t("addon_configure.failed")}</AlertTitle>
              <AlertDescription lang="en">{profiles.error.message}</AlertDescription>
            </Alert>
          )}
          {profiles.data && (
            <>
              <fieldset className="space-y-2">
                <legend className="sr-only">{t("addon_configure.legend")}</legend>
                {profiles.data.profiles.length === 0 && (
                  <p className="text-muted-foreground text-sm">{t("addon_configure.empty")}</p>
                )}
                {profiles.data.profiles.map((profile) => (
                  <label
                    key={profile.token}
                    className="hover:bg-muted/50 flex cursor-pointer items-start gap-3 rounded-md border p-3 text-sm"
                  >
                    <input
                      type="radio"
                      name="addon-profile"
                      className="accent-primary mt-0.5 size-4"
                      checked={selected === (profile.token === token ? null : profile.token)}
                      onChange={() => {
                        setSaved(false);
                        setPicked(profile.token === token ? null : profile.token);
                      }}
                    />
                    <span className="min-w-0">
                      <span className="block truncate font-medium">
                        {profile.name.trim() === "" ? t("addon_configure.unnamed") : profile.name}
                      </span>
                      <span className="text-muted-foreground block truncate text-xs">
                        {profile.token === token
                          ? t("addon_configure.own_profile")
                          : profile.indexerNames.length
                            ? t("addon_configure.indexers", { indexers: profile.indexerNames.join(", ") })
                            : t("addon_configure.all_indexers")}
                      </span>
                    </span>
                  </label>
                ))}
              </fieldset>
              <Button
                className="w-full"
                disabled={save.isPending || selected === (profiles.data.selected ?? null)}
                onClick={() => save.mutate(selected)}
              >
                {save.isPending ? <Loader2 className="animate-spin" /> : <Check />}
                {save.isPending ? t("addon_configure.saving") : t("addon_configure.save")}
              </Button>
              {saved && (
                <Alert>
                  <AlertTitle>{t("addon_configure.saved")}</AlertTitle>
                  <AlertDescription>{t("addon_configure.saved_hint")}</AlertDescription>
                </Alert>
              )}
              <Button
                variant="outline"
                className="w-full"
                onClick={() =>
                  void copyText(manifest).then(
                    () => toast.success(t("addon_configure.copied")),
                    () => toast.error(t("addon_configure.copy_failed")),
                  )
                }
              >
                <Copy /> {t("addon_configure.copy_manifest")}
              </Button>
            </>
          )}
        </div>
      </div>
    </main>
  );
}
