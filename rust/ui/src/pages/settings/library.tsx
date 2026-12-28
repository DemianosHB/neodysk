import { Trans, useTranslation } from "react-i18next";
import { ArrowRight, CircleAlert, KeyRound, TriangleAlert } from "lucide-react";
import { Link } from "react-router";
import { cn } from "@/lib/utils";
import { LibraryPanel } from "../../library";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { choiceCard, Field, SettingsPanel, Toggle } from "../../ui";
import { inlineLink } from "./model";
import type { Schemas } from "../../api/client";
import type { MessageKey } from "../../i18n";
import { Section } from "./nav";
import { SecretField } from "../../components/secret-field";
import { LibraryDirs } from "./library-dirs";
import { useSettingsForm } from "./form";

const strategies: { value: Schemas["ImportStrategy"]; title: MessageKey; blurb: MessageKey; switchTo: MessageKey }[] = [
  {
    value: "symlinks",
    title: "settings.library.strategy.symlinks.title",
    blurb: "settings.library.strategy.symlinks.blurb",
    switchTo: "settings.library.strategy.symlinks.switch",
  },
  {
    value: "strm",
    title: "settings.library.strategy.strm.title",
    blurb: "settings.library.strategy.strm.blurb",
    switchTo: "settings.library.strategy.strm.switch",
  },
  {
    value: "both",
    title: "settings.library.strategy.both.title",
    blurb: "settings.library.strategy.both.blurb",
    switchTo: "settings.library.strategy.both.switch",
  },
];

export function LibrarySettings() {
  const { t } = useTranslation();
  const { category, draft, fieldError, label, locked, patch, previewChange, saved, secrets } = useSettingsForm();
  return (
    <Section category={category}>
      <div id="import-strategy" className="space-y-1.5">
        <Label>{label(t("settings.library.strategy.label"), "imports.strategy")}</Label>
        <div className="grid gap-2 sm:grid-cols-3">
          {strategies.map(({ value, title, blurb, switchTo }) =>
            saved.imports.strategy === value ? (
              <div key={value} className={cn(choiceCard, "border-primary ring-primary ring-1")}>
                <span className="flex items-center gap-1.5 font-medium">
                  {t(title)}
                  <Badge variant="secondary">{t("settings.library.strategy.current")}</Badge>
                </span>
                <span className="text-muted-foreground mt-1 block text-xs">{t(blurb)}</span>
              </div>
            ) : (
              <button
                key={value}
                type="button"
                disabled={locked("imports.strategy")}
                onClick={() => previewChange({ strategy: value })}
                className={cn(choiceCard, "hover:bg-accent/60")}
              >
                <span className="font-medium">{t(title)}</span>
                <span className="text-muted-foreground mt-1 block text-xs">{t(blurb)}</span>
                <span className="text-primary mt-2 flex items-center gap-1 text-xs font-medium">
                  {t(switchTo)}
                  <ArrowRight className="size-3.5" />
                </span>
              </button>
            ),
          )}
        </div>
        <p className="text-muted-foreground text-xs">
          {saved.imports.strategy === "symlinks" ? (
            <Trans
              i18nKey="settings.library.strategy.note_symlinks"
              components={{ settings_link: <Link to="/settings/mount" className={inlineLink} /> }}
            />
          ) : saved.imports.strategy === "both" ? (
            t("settings.library.strategy.note_both")
          ) : (
            t("settings.library.strategy.note_strm")
          )}
        </p>
      </div>
      <LibraryPanel onPreview={previewChange} />
      {saved.imports.strategy === "strm" &&
        draft.arr_instances.some((a) => a.enabled && (a.profile === "lidarr" || a.profile === "chaptarr")) && (
          <Alert>
            <TriangleAlert className="text-warning-text" />
            <AlertDescription>{t("settings.library.no_strm_arrs")}</AlertDescription>
          </Alert>
        )}
      <SettingsPanel title={t("settings.library.dirs.panel")}>
        <div id="library-dirs">
          <Field
            label={label(t("settings.library.dirs.label"), "imports.library_dirs", {
              about: t("settings.library.dirs.about"),
              text: t("settings.library.dirs.tip"),
            })}
            hint={t("settings.library.dirs.hint")}
            error={fieldError("imports.library_dirs")}
          >
            <LibraryDirs
              value={draft.imports.library_dirs}
              locked={locked("imports.library_dirs")}
              onChange={(library_dirs) => patch("imports", { library_dirs })}
            />
          </Field>
        </div>
      </SettingsPanel>
      <SettingsPanel title={t("settings.library.season_packs.panel")}>
        <Toggle
          id="season-pack-split"
          label={label(t("settings.library.season_packs.split"), "imports.season_pack_split", {
            about: t("settings.library.season_packs.split_about"),
            text: t("settings.library.season_packs.split_tip"),
          })}
          hint={t("settings.library.season_packs.split_hint")}
          disabled={locked("imports.season_pack_split")}
          checked={draft.imports.season_pack_split}
          onChange={(season_pack_split) => patch("imports", { season_pack_split })}
        />
      </SettingsPanel>
      <SettingsPanel title={t("settings.library.permissions.panel")}>
        <Field
          id="imports-umask"
          label={label(t("settings.library.permissions.umask"), "imports.umask", {
            about: t("settings.library.permissions.umask_about"),
            text: t("settings.library.permissions.umask_tip"),
          })}
          hint={t("settings.library.permissions.umask_hint")}
          error={fieldError("imports.umask")}
        >
          <Input
            id="imports-umask"
            className="font-mono"
            placeholder="022"
            disabled={locked("imports.umask")}
            value={draft.imports.umask ?? ""}
            onChange={(e) => patch("imports", { umask: e.target.value.trim() || null })}
          />
        </Field>
      </SettingsPanel>
      {saved.imports.strategy !== "symlinks" && (
        <SettingsPanel title={t("settings.library.strm.panel")}>
          <Field
            id="strm-dir"
            label={label(t("settings.library.strm.dir"), "imports.strm_dir")}
            hint={t("settings.library.strm.dir_hint")}
            error={fieldError("imports.strm_dir")}
          >
            <Input
              id="strm-dir"
              className="font-mono"
              required
              pattern="/.*"
              disabled={locked("imports.strm_dir")}
              value={draft.imports.strm_dir}
              onChange={(e) => patch("imports", { strm_dir: e.target.value })}
            />
          </Field>
          <Toggle
            id="strm-probe"
            label={label(t("settings.library.strm.probe"), "imports.strm_probe", {
              about: t("settings.library.strm.probe_about"),
              text: t("settings.library.strm.probe_tip"),
            })}
            hint={
              <Trans
                i18nKey="settings.library.strm.probe_hint"
                components={{ code: <code className="font-mono" /> }}
              />
            }
            disabled={locked("imports.strm_probe")}
            checked={draft.imports.strm_probe}
            onChange={(strm_probe) => patch("imports", { strm_probe })}
          />
          <Field
            label={t("settings.library.strm.address")}
            hint={
              <Trans
                i18nKey="settings.library.strm.address_hint"
                components={{ settings_link: <Link to="/settings/network" className={inlineLink} /> }}
              />
            }
          >
            {draft.network.public_url ? (
              <p className="bg-muted/50 truncate rounded-md border px-2.5 py-1.5 font-mono text-sm">
                {draft.network.public_url}
              </p>
            ) : (
              <Alert variant="destructive">
                <CircleAlert />
                <AlertDescription>{t("settings.library.strm.no_address")}</AlertDescription>
              </Alert>
            )}
          </Field>
          <SecretField
            {...secrets}
            id="strm-key"
            label={t("settings.library.strm.key")}
            copyLabel={t("settings.library.strm.key_copy")}
            value={draft.imports.strm_key}
            saved={saved.imports.strm_key}
            locked={locked("imports.strm_key")}
            readOnly
            reveal={{ path: "imports.strm_key", label: t("settings.library.strm.key_reveal"), hide: t("settings.library.strm.key_hide") }}
            hint={t("settings.library.strm.key_hint")}
            tip={{ about: t("settings.library.strm.key_about"), text: t("settings.library.strm.key_tip") }}
            action={
              <Button type="button" variant="outline" onClick={() => previewChange({ new_key: true })}>
                <KeyRound />
                {t("settings.library.strm.new_key")}
              </Button>
            }
            onChange={(strm_key) => patch("imports", { strm_key })}
          />
        </SettingsPanel>
      )}
    </Section>
  );
}
