import { Plus, Trash2 } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { MessageKey } from "../i18n";
import type { ProfileRules } from "../api/fork";
import { Field, FieldGroup, IconButton } from "../ui";
import { ProfileRulesShare } from "./profile-rules-share";
import { NumberInput } from "@/components/number-input";
import { Button } from "@/components/ui/button";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Input } from "@/components/ui/input";
import { TagInput } from "@/components/ui/tag-input";

/** One attribute's lists; the server types each with its own values. */
type ValueRule = { require: string[]; prefer: string[]; exclude: string[] };
type Mode = "any" | "prefer" | "require" | "exclude";
type Attribute = "resolution" | "source" | "hdr" | "videoCodec" | "audio";

/** The values of crates/search/src/rules.rs. The labels are format names, the same in every language; "unknown" is a message. */
const ATTRIBUTES: { key: Attribute; label: MessageKey; values: [string, string][] }[] = [
  {
    key: "resolution",
    label: "settings.profiles.rules.resolution",
    values: [["4320p", "4320p"], ["2160p", "2160p"], ["1080p", "1080p"], ["720p", "720p"], ["sd", "SD"], ["unknown", ""]],
  },
  {
    key: "source",
    label: "settings.profiles.rules.source",
    values: [["remux", "REMUX"], ["bluray", "BluRay"], ["webdl", "WEB-DL"], ["webrip", "WEBRip"], ["hdtv", "HDTV"], ["dvd", "DVD"], ["cam", "CAM"]],
  },
  {
    key: "hdr",
    label: "settings.profiles.rules.hdr",
    values: [["dv", "Dolby Vision"], ["hdr10plus", "HDR10+"], ["hdr10", "HDR10"], ["hdr", "HDR"], ["sdr", "SDR"]],
  },
  {
    key: "videoCodec",
    label: "settings.profiles.rules.video_codec",
    values: [["av1", "AV1"], ["hevc", "HEVC / H.265"], ["avc", "AVC / H.264"], ["vc1", "VC-1"], ["mpeg2", "MPEG-2"]],
  },
  {
    key: "audio",
    label: "settings.profiles.rules.audio",
    values: [["atmos", "Atmos"], ["truehd", "TrueHD"], ["dtshd", "DTS-HD"], ["flac", "FLAC"], ["ddp", "DD+"], ["dts", "DTS"], ["dd", "DD"], ["aac", "AAC"]],
  },
];

const MODES: { value: Mode; label: MessageKey }[] = [
  { value: "any", label: "settings.profiles.rules.mode.any" },
  { value: "prefer", label: "settings.profiles.rules.mode.prefer" },
  { value: "require", label: "settings.profiles.rules.mode.require" },
  { value: "exclude", label: "settings.profiles.rules.mode.exclude" },
];

type SortKey = ProfileRules["sortOrder"][number];

// The keys of this table, for the extractor:
// t("settings.profiles.rules.sort.resolution") t("settings.profiles.rules.sort.source") t("settings.profiles.rules.sort.hdr") t("settings.profiles.rules.sort.video_codec") t("settings.profiles.rules.sort.audio") t("settings.profiles.rules.sort.largest") t("settings.profiles.rules.sort.smallest") t("settings.profiles.rules.sort.grabs") t("settings.profiles.rules.sort.newest") t("settings.profiles.rules.sort.group") t("settings.profiles.rules.sort.score")
const SORT_KEYS: { value: SortKey; label: MessageKey }[] = [
  { value: "resolution", label: "settings.profiles.rules.sort.resolution" },
  { value: "source", label: "settings.profiles.rules.sort.source" },
  { value: "hdr", label: "settings.profiles.rules.sort.hdr" },
  { value: "videoCodec", label: "settings.profiles.rules.sort.video_codec" },
  { value: "audio", label: "settings.profiles.rules.sort.audio" },
  { value: "group", label: "settings.profiles.rules.sort.group" },
  { value: "size", label: "settings.profiles.rules.sort.largest" },
  { value: "smallest", label: "settings.profiles.rules.sort.smallest" },
  { value: "grabs", label: "settings.profiles.rules.sort.grabs" },
  { value: "age", label: "settings.profiles.rules.sort.newest" },
  { value: "score", label: "settings.profiles.rules.sort.score" },
];

const modeOf = (rule: ValueRule, value: string): Mode =>
  rule.require.includes(value) ? "require" : rule.exclude.includes(value) ? "exclude" : rule.prefer.includes(value) ? "prefer" : "any";

function withMode(rule: ValueRule, value: string, mode: Mode): ValueRule {
  const without = (list: string[]) => list.filter((v) => v !== value);
  const next = { require: without(rule.require), prefer: without(rule.prefer), exclude: without(rule.exclude) };
  if (mode !== "any") next[mode] = [...next[mode], value];
  return next;
}

/** A size or count where `0` means no limit; an empty field stays `0`. */
function Limit({ id, label, value, onChange }: { id: string; label: string; value: number; onChange: (value: number) => void }) {
  return (
    <Field id={id} label={label}>
      <NumberInput id={id} min={0} required={false} value={value === 0 ? NaN : value} onChange={(v) => onChange(Number.isNaN(v) ? 0 : v)} />
    </Field>
  );
}

type Pattern = NonNullable<ProfileRules["patterns"]>[number];

/** A score from -10000 to 10000; an empty field is no value. */
function Score({ id, label, value, placeholder, zeroIsEmpty = false, onChange }: { id: string; label: string; value: number | null; placeholder?: string; zeroIsEmpty?: boolean; onChange: (value: number | null) => void }) {
  // The text is kept, so that a lone minus sign can be typed.
  const [text, setText] = useState(value == null ? "" : String(value));
  // A value set from outside, such as loaded rules or a removed row, replaces the text.
  const [seen, setSeen] = useState(value);
  if (value !== seen) {
    setSeen(value);
    const typed = text === "" || text === "-" ? null : Number(text);
    // A pattern score of 0 is passed as no value, so a typed 0 stays.
    if (typed !== value && !(zeroIsEmpty && typed === 0 && value === null)) setText(value == null ? "" : String(value));
  }
  return (
    <Input
      id={id}
      aria-label={label}
      inputMode="numeric"
      placeholder={placeholder}
      value={text}
      onChange={(e) => {
        const next = e.target.value.trim();
        if (!/^-?[0-9]{0,5}$/.test(next)) return;
        setText(next);
        const n = Number(next);
        onChange(next === "" || Number.isNaN(n) ? null : n);
      }}
    />
  );
}

/** Name patterns with scores (#1382). */
function Patterns({ rules, onChange }: { rules: ProfileRules; onChange: (patch: Partial<ProfileRules>) => void }) {
  const { t } = useTranslation();
  const patterns = rules.patterns ?? [];
  // Keys that survive removing a row, so each score field keeps its own text.
  const [keys, setKeys] = useState(() => patterns.map((_, i) => i));
  const edit = (at: number, patch: Partial<Pattern>) => onChange({ patterns: patterns.map((p, i) => (i === at ? { ...p, ...patch } : p)) });
  return (
    <FieldGroup title={t("settings.profiles.rules.patterns.title")}>
      <p className="text-muted-foreground text-sm">{t("settings.profiles.rules.patterns.hint")}</p>
      {patterns.map((p, i) => (
        <div key={keys[i] ?? i} className="flex flex-col gap-2 sm:flex-row sm:items-center">
          <Input className="sm:w-40" aria-label={t("settings.profiles.rules.patterns.name", { row: i + 1 })} placeholder={t("settings.profiles.rules.patterns.name_placeholder")} maxLength={100} value={p.name} onChange={(e) => edit(i, { name: e.target.value })} />
          <Input className="font-mono sm:flex-1" aria-label={t("settings.profiles.rules.patterns.pattern", { row: i + 1 })} placeholder={t("settings.profiles.rules.patterns.pattern_placeholder")} maxLength={500} value={p.pattern} onChange={(e) => edit(i, { pattern: e.target.value })} />
          <div className="sm:w-24">
            <Score id={"prof-pattern-score-" + i} label={t("settings.profiles.rules.patterns.score", { row: i + 1 })} value={p.score === 0 ? null : p.score} zeroIsEmpty placeholder={t("settings.profiles.rules.patterns.score_placeholder")} onChange={(score) => edit(i, { score: score ?? 0 })} />
          </div>
          <IconButton
            label={t("settings.profiles.rules.patterns.remove", { row: i + 1 })}
            onClick={() => {
              setKeys(keys.filter((_, j) => j !== i));
              onChange({ patterns: patterns.filter((_, j) => j !== i) });
            }}
          >
            <Trash2 />
          </IconButton>
        </div>
      ))}
      {patterns.length < 100 && (
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => {
            setKeys([...keys, Math.max(-1, ...keys) + 1]);
            onChange({ patterns: [...patterns, { name: "", pattern: "", score: 0 }] });
          }}
        >
          <Plus /> {t("settings.profiles.rules.patterns.add")}
        </Button>
      )}
      <Field id="prof-min-score" label={t("settings.profiles.rules.patterns.minimum")}>
        <Score id="prof-min-score" label={t("settings.profiles.rules.patterns.minimum")} value={rules.minScore ?? null} onChange={(minScore) => onChange({ minScore })} />
      </Field>
    </FieldGroup>
  );
}

/** The release rules of one search profile (#1256). */
export function ProfileRulesFields({ name, rules, onChange }: { name: string; rules: ProfileRules; onChange: (next: ProfileRules) => void }) {
  // An import replaces the rules under the fields that keep their own text.
  const [imports, setImports] = useState(0);
  const { t } = useTranslation();
  const set = (patch: Partial<ProfileRules>) => onChange({ ...rules, ...patch });
  const unused = SORT_KEYS.filter((k) => !rules.sortOrder.includes(k.value));

  return (
    <>
      <FieldGroup title={t("settings.profiles.rules.title")}>
        <p className="text-muted-foreground text-sm">{t("settings.profiles.rules.hint")}</p>
        <ProfileRulesShare
          name={name}
          rules={rules}
          onImport={(next) => {
            onChange(next);
            setImports((n) => n + 1);
          }}
        />
        {ATTRIBUTES.map((a) => {
          const rule: ValueRule = rules[a.key];
          const chosen = a.values.filter(([v]) => modeOf(rule, v) !== "any").length;
          return (
            <details key={a.key} className="rounded-md border px-3 py-2">
              <summary className="cursor-pointer text-sm font-medium">
                {t(a.label)}
                {chosen > 0 && <span className="text-muted-foreground ml-2 text-xs">{t("settings.profiles.rules.set", { count: chosen })}</span>}
              </summary>
              <div className="mt-3 grid grid-cols-1 gap-2 sm:grid-cols-2">
                {a.values.map(([value, name]) => (
                  <div key={value} className="flex items-center justify-between gap-2 text-sm">
                    <span>{value === "unknown" ? t("settings.profiles.rules.unknown") : name}</span>
                    <Select value={modeOf(rule, value)} onValueChange={(m) => set({ [a.key]: withMode(rule, value, m as Mode) } as Partial<ProfileRules>)}>
                      <SelectTrigger className="w-32" aria-label={t("settings.profiles.rules.value", { attribute: t(a.label), value: value === "unknown" ? t("settings.profiles.rules.unknown") : name })}>
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        {MODES.map((m) => (
                          <SelectItem key={m.value} value={m.value}>
                            {t(m.label)}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </div>
                ))}
              </div>
            </details>
          );
        })}
        {(["require", "prefer", "exclude"] as const).map((mode) => (
          <Field key={mode} id={"prof-group-" + mode} label={t(`settings.profiles.rules.group.${mode}`)}>
            <TagInput id={"prof-group-" + mode} value={rules.group[mode]} disabled={false} onChange={(v) => set({ group: { ...rules.group, [mode]: v } })} />
          </Field>
        ))}
      </FieldGroup>
      <Patterns key={imports} rules={rules} onChange={set} />
      <FieldGroup title={t("settings.profiles.rules.limits")}>
        <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
          <Limit id="prof-movie-min" label={t("settings.profiles.rules.movie_min")} value={rules.movieSize.minMb} onChange={(minMb) => set({ movieSize: { ...rules.movieSize, minMb } })} />
          <Limit id="prof-movie-max" label={t("settings.profiles.rules.movie_max")} value={rules.movieSize.maxMb} onChange={(maxMb) => set({ movieSize: { ...rules.movieSize, maxMb } })} />
          <Limit id="prof-episode-min" label={t("settings.profiles.rules.episode_min")} value={rules.episodeSize.minMb} onChange={(minMb) => set({ episodeSize: { ...rules.episodeSize, minMb } })} />
          <Limit id="prof-episode-max" label={t("settings.profiles.rules.episode_max")} value={rules.episodeSize.maxMb} onChange={(maxMb) => set({ episodeSize: { ...rules.episodeSize, maxMb } })} />
          <Limit id="prof-per-resolution" label={t("settings.profiles.rules.per_resolution")} value={rules.maxPerResolution} onChange={(maxPerResolution) => set({ maxPerResolution })} />
        </div>
      </FieldGroup>
      <FieldGroup title={t("settings.profiles.rules.sort.title")}>
        <p className="text-muted-foreground text-sm">{t("settings.profiles.rules.sort.hint")}</p>
        {rules.sortOrder.map((key, i) => (
          <div key={key} className="flex items-center gap-2">
            <Select value={key} onValueChange={(v) => set({ sortOrder: rules.sortOrder.map((k, j) => (j === i ? (v as SortKey) : k)) })}>
              <SelectTrigger className="w-full sm:w-72" aria-label={t("settings.profiles.rules.sort.step", { step: i + 1 })}>
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {SORT_KEYS.filter((k) => k.value === key || !rules.sortOrder.includes(k.value)).map((k) => (
                  <SelectItem key={k.value} value={k.value}>
                    {t(k.label)}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            <IconButton label={t("settings.profiles.rules.sort.remove", { step: i + 1 })} onClick={() => set({ sortOrder: rules.sortOrder.filter((_, j) => j !== i) })}>
              <Trash2 />
            </IconButton>
          </div>
        ))}
        {unused.length > 0 && (
          <Button type="button" variant="outline" size="sm" onClick={() => set({ sortOrder: [...rules.sortOrder, unused[0]!.value] })}>
            <Plus /> {t("settings.profiles.rules.sort.add")}
          </Button>
        )}
      </FieldGroup>
    </>
  );
}
