import { Trans, useTranslation } from "react-i18next";
import { NumberInput } from "@/components/number-input";
import { num, pct } from "../../format";
import { Slider } from "@/components/ui/slider";
import { AdvancedSettings, Field, SettingsPanel, TextList, Toggle } from "../../ui";
import { useTuning } from "./advanced";
import { Section } from "./nav";
import { useSettingsForm } from "./form";

export function ImportsSettings() {
  const { t } = useTranslation();
  const { category, draft, fieldError, label, locked, patch } = useSettingsForm();
  const advanced = useTuning({
    "health-import-percent": "health.import_check_percent",
    "queue-verify-offsets": "queue.verify_article_offsets",
    "queue-history-retention": "queue.history_retention_days",
    "queue-retention": "queue.nzb_retention_days",
  });
  return (
    <Section category={category}>
      <SettingsPanel title={t("settings.imports.panel")}>
        <Field
          id="queue-concurrency"
          layout="row"
          label={
            <span className="flex w-full justify-between">
              {label(t("settings.imports.concurrency"), "queue.concurrency", {
                about: t("settings.imports.concurrency_about"),
                text: t("settings.imports.concurrency_tip"),
              })}
              <span className="font-mono tabular-nums">{num(draft.queue.concurrency)}</span>
            </span>
          }
          hint={t("settings.imports.concurrency_hint")}
          error={fieldError("queue.concurrency")}
        >
          <Slider
            id="queue-concurrency"
            aria-label={t("settings.imports.concurrency")}
            aria-valuetext={num(draft.queue.concurrency)}
            min={1}
            max={10}
            step={1}
            disabled={locked("queue.concurrency")}
            value={[draft.queue.concurrency]}
            onValueChange={([concurrency]) => patch("queue", { concurrency })}
          />
        </Field>
        <div id="queue-blocklist">
          <Field
            label={label(t("settings.imports.blocklist"), "queue.extra_blocklist")}
            hint={<Trans i18nKey="settings.imports.blocklist_hint" components={{ code: <code /> }} />}
          >
            <TextList
              value={draft.queue.extra_blocklist}
              locked={locked("queue.extra_blocklist")}
              onChange={(extra_blocklist) => patch("queue", { extra_blocklist })}
              item={(n) => t("settings.imports.blocklist_item", { index: n })}
              remove={(n) => t("settings.imports.blocklist_remove", { index: n })}
              add={t("settings.imports.blocklist_add")}
              // A filename pattern is the same in every language. i18next-instrument-ignore-next-line
              placeholder="*.txt"
              empty={t("settings.imports.blocklist_empty")}
            />
          </Field>
        </div>
      </SettingsPanel>
      <SettingsPanel title={t("settings.imports.arr_queue")}>
        <Toggle
          id="queue-management"
          label={label(t("settings.imports.clear_stuck"), "arr.queue_management", {
            about: t("settings.imports.clear_stuck_about"),
            text: t("settings.imports.clear_stuck_tip"),
          })}
          hint={t("settings.imports.clear_stuck_hint")}
          disabled={locked("arr.queue_management")}
          checked={draft.arr.queue_management}
          onChange={(queue_management) => patch("arr", { queue_management })}
        />
        <Toggle
          id="remove-unimportable"
          label={label(t("settings.imports.remove_unimportable"), "arr.remove_unimportable", {
            about: t("settings.imports.remove_unimportable_about"),
            text: t("settings.imports.remove_unimportable_tip"),
          })}
          hint={t("settings.imports.remove_unimportable_hint")}
          disabled={locked("arr.remove_unimportable")}
          checked={draft.arr.remove_unimportable}
          onChange={(remove_unimportable) => patch("arr", { remove_unimportable })}
        />
      </SettingsPanel>
      <AdvancedSettings summary={t("settings.imports.advanced")} {...advanced}>
        <SettingsPanel>
          <Field
            id="health-import-percent"
            layout="row"
            label={
              <span className="flex w-full flex-wrap items-center justify-between gap-2">
                {label(t("settings.imports.sample"), "health.import_check_percent")}
                <span className="font-mono tabular-nums">
                  {draft.health.import_check_percent === 100 ? t("settings.every_segment") : pct(draft.health.import_check_percent)}
                </span>
              </span>
            }
            hint={t("settings.imports.availability_hint")}
            error={fieldError("health.import_check_percent")}
          >
            <Slider
              id="health-import-percent"
              aria-label={t("settings.imports.sample")}
              aria-valuetext={draft.health.import_check_percent === 100 ? t("settings.every_segment") : pct(draft.health.import_check_percent)}
              min={5}
              max={100}
              step={5}
              disabled={locked("health.import_check_percent")}
              value={[draft.health.import_check_percent]}
              onValueChange={([import_check_percent]) => patch("health", { import_check_percent })}
            />
          </Field>
          <Toggle
            id="queue-verify-offsets"
            label={label(t("settings.imports.verify_offsets"), "queue.verify_article_offsets")}
            hint={t("settings.imports.verify_offsets_hint")}
            disabled={locked("queue.verify_article_offsets")}
            checked={draft.queue.verify_article_offsets}
            onChange={(verify_article_offsets) => patch("queue", { verify_article_offsets })}
          />
          <Field
            id="queue-retention"
            layout="row"
            label={label(t("settings.imports.retention"), "queue.nzb_retention_days", {
              about: t("settings.imports.retention_about"),
              text: t("settings.imports.retention_tip"),
            })}
            hint={t("settings.imports.retention_hint")}
            error={fieldError("queue.nzb_retention_days")}
          >
            <NumberInput
              id="queue-retention"
              className="w-28"
              min={0}
              max={3650}
              disabled={locked("queue.nzb_retention_days")}
              value={draft.queue.nzb_retention_days}
              onChange={(next) => patch("queue", { nzb_retention_days: next })}
            />
          </Field>
          <Field
            id="queue-history-retention"
            layout="row"
            label={label(t("settings.imports.history_retention"), "queue.history_retention_days", {
              about: t("settings.imports.history_retention_about"),
              text: t("settings.imports.history_retention_tip"),
            })}
            hint={t("settings.imports.history_retention_hint")}
            error={fieldError("queue.history_retention_days")}
          >
            <NumberInput
              id="queue-history-retention"
              className="w-28"
              min={1}
              max={3650}
              disabled={
                locked("queue.history_retention_days") ||
                draft.queue.history_retention_days == null
              }
              value={draft.queue.history_retention_days ?? 30}
              onChange={(next) =>
                patch("queue", { history_retention_days: next })
              }
            />
          </Field>
          <Toggle
            id="queue-history-forever"
            label={label(t("settings.imports.history_forever"), "queue.history_retention_days", {
              about: t("settings.imports.history_forever_about"),
              text: t("settings.imports.history_forever_tip"),
            })}
            hint={t("settings.imports.history_forever_hint")}
            checked={draft.queue.history_retention_days == null}
            disabled={locked("queue.history_retention_days")}
            onChange={(checked) =>
              patch("queue", { history_retention_days: checked ? null : 30 })
            }
          />
        </SettingsPanel>
      </AdvancedSettings>
    </Section>
  );
}
