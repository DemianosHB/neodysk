import { useQuery } from "@tanstack/react-query";
import { Film, Search as SearchIcon, Tv } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Link, useSearchParams } from "react-router";
import type { Schemas } from "../api/client";
import { findTitles, titleReleases } from "../api/fork";
import { withBase } from "../base";
import { useSettings } from "../settings";
import { Empty, Failure, Loading, Panel } from "../ui";
import { Pick, ResultRows, useCategory } from "./search-results";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";

type Title = Schemas["Title"];

/** The Titles mode of the Search page (#1140): name, title, then the profile's releases. */
export function TitleSearch() {
  const { t, i18n } = useTranslation();
  const [sp, setSp] = useSearchParams();
  const q = sp.get("q")?.trim() ?? "";
  const [input, setInput] = useState(q);
  const settings = useSettings().data?.settings;
  const profiles = settings?.profiles.profiles ?? [];
  const profile = sp.get("profile") ?? profiles[0]?.token ?? "";
  const picked = sp.get("id");
  const on = !!settings?.search.tmdb_api_key;

  const found = useQuery({
    queryKey: ["titles", q, i18n.language],
    queryFn: () => findTitles(q, i18n.language),
    enabled: on && q !== "",
    retry: false,
  });

  const set = (changes: Record<string, string>) => {
    const next = new URLSearchParams(sp);
    for (const [key, value] of Object.entries(changes)) {
      if (value) next.set(key, value);
      else next.delete(key);
    }
    setSp(next);
  };

  if (!settings) return <Loading />;
  if (!on) {
    return (
      <Empty
        title={t("titles.off.title")}
        action={
          <Button asChild variant="outline">
            <Link to="/settings/search">{t("titles.off.action")}</Link>
          </Button>
        }
      >
        {t("titles.off.body")}
      </Empty>
    );
  }

  const title = found.data?.titles.find((hit) => String(hit.id) === picked && hit.kind === sp.get("kind"));

  return (
    <>
      <div className="flex flex-col gap-2">
        <form
          className="flex flex-wrap gap-2"
          onSubmit={(e) => {
            e.preventDefault();
            set({ q: input.trim(), id: "", kind: "" });
          }}
        >
          <Input
            value={input}
            onChange={(e) => setInput(e.target.value)}
            placeholder={t("titles.placeholder")}
            aria-label={t("titles.aria")}
            maxLength={200}
            className="min-w-40 flex-1"
            autoFocus
          />
          {profiles.length > 0 && (
            <Pick
              label={t("search.profile.label")}
              value={profile}
              onChange={(v) => set({ profile: v })}
              options={profiles.map((p) => ({ value: p.token, label: p.name || p.token }))}
            />
          )}
          <Button type="submit" disabled={found.isFetching}>
            {found.isFetching ? t("search.searching") : <><SearchIcon /> {t("titles.submit")}</>}
          </Button>
        </form>
        <p className="text-muted-foreground text-xs">{t("titles.privacy")}</p>
      </div>

      {found.isFetching && <Loading />}
      {found.isError && <Failure error={found.error as Error} />}
      {found.data?.titles.length === 0 && <Empty title={t("titles.none")} />}
      {!!found.data?.titles.length && (
        <Panel>
          <ul className="grid gap-px sm:grid-cols-2 xl:grid-cols-3" aria-live="polite">
            {found.data.titles.map((hit) => (
              <li key={`${hit.kind}-${hit.id}`}>
                <TitleCard title={hit} chosen={hit === title} onPick={() => set({ id: String(hit.id), kind: hit.kind })} />
              </li>
            ))}
          </ul>
        </Panel>
      )}
      {title && (profile ? <Releases key={`${title.kind}-${title.id}`} title={title} profile={profile} /> : <Empty title={t("titles.pick_profile")} />)}
    </>
  );
}

function TitleCard({ title, chosen, onPick }: { title: Title; chosen: boolean; onPick: () => void }) {
  const { t } = useTranslation();
  const Icon = title.kind === "movie" ? Film : Tv;
  return (
    <Button
      variant={chosen ? "secondary" : "ghost"}
      aria-pressed={chosen}
      className="h-full w-full justify-start gap-3 rounded-none p-3 text-left whitespace-normal"
      onClick={onPick}
    >
      {title.poster ? (
        // The server fetches the poster, so the browser never contacts TMDB.
        <img src={withBase(`/api/v1/titles/poster/${title.poster}`)} alt="" loading="lazy" className="h-24 w-16 shrink-0 rounded object-cover" />
      ) : (
        <span className="bg-muted flex h-24 w-16 shrink-0 items-center justify-center rounded">
          <Icon aria-hidden />
        </span>
      )}
      <span className="min-w-0">
        <span className="block break-words">{title.name}</span>
        <span className="text-muted-foreground block text-xs">
          {title.kind === "movie" ? t("titles.kind.movie") : t("titles.kind.series")}
          {title.year != null && ` · ${title.year}`}
        </span>
      </span>
    </Button>
  );
}

/** The picked title's releases. A series asks for its season and episode first. */
function Releases({ title, profile }: { title: Title; profile: string }) {
  const { t } = useTranslation();
  const [sp, setSp] = useSearchParams();
  const { categories, chosen, setCategory } = useCategory();
  const series = title.kind === "series";
  const [season, setSeason] = useState(sp.get("season") ?? "1");
  const [episode, setEpisode] = useState(sp.get("episode") ?? "1");
  const asked: Record<string, string> = { kind: title.kind, id: String(title.id), profile };
  const wanted = sp.get("season");
  if (series && wanted) {
    asked.season = wanted;
    const number = sp.get("episode");
    if (number) asked.episode = number;
  }
  const releases = useQuery({
    queryKey: ["title-releases", asked],
    queryFn: () => titleReleases(asked),
    enabled: !series || !!wanted,
    retry: false,
  });

  return (
    <section className="flex flex-col gap-3" aria-label={title.name}>
      <div className="flex flex-wrap items-end gap-3">
        {series && (
          <form
            className="flex flex-wrap items-end gap-3"
            onSubmit={(e) => {
              e.preventDefault();
              const next = new URLSearchParams(sp);
              next.set("season", season);
              if (episode) next.set("episode", episode);
              else next.delete("episode");
              setSp(next);
            }}
          >
            <Label className="flex flex-col items-start gap-1">
              {t("titles.season")}
              <Input type="number" min={0} required value={season} onChange={(e) => setSeason(e.target.value)} className="w-24" />
            </Label>
            <Label className="flex flex-col items-start gap-1">
              {t("titles.episode")}
              <Input type="number" min={1} value={episode} onChange={(e) => setEpisode(e.target.value)} className="w-24" />
            </Label>
            <Button type="submit">{t("titles.show_releases")}</Button>
          </form>
        )}
        {categories.length > 0 && (
          <Pick label={t("search.category")} value={chosen ?? ""} onChange={setCategory} options={categories.map((c) => ({ value: c, label: c }))} />
        )}
      </div>
      {series && <p className="text-muted-foreground text-xs">{t("titles.whole_season")}</p>}
      {releases.isFetching && <Loading />}
      {releases.isError && <Failure error={releases.error as Error} />}
      {releases.data && <ResultRows results={releases.data.results} category={chosen} empty={<Empty title={t("search.no_match")} />} />}
    </section>
  );
}
