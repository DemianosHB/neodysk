//! What a list gives us, whichever service it came from.

use std::fmt;

/// A movie or a show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Media {
    Movie,
    Show,
}

impl Media {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Show => "show",
        }
    }
}

/// One title on a list, with the ids the service knows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListItem {
    pub media: Media,
    pub title: String,
    pub year: Option<u32>,
    /// `tt` followed by digits.
    pub imdb: Option<String>,
    pub tmdb: Option<u64>,
    pub tvdb: Option<u64>,
    /// An anime's `AniList` id.
    pub anilist: Option<u64>,
    /// A request (Overseerr, Jellyseerr) rather than a list entry: its id keys the item, so
    /// a later request for the same title is handled too.
    pub request: Option<u64>,
    /// A 4K request (Overseerr, Jellyseerr): it is searched with the source's 4K profile.
    pub is_4k: bool,
    /// The media id Overseerr/Jellyseerr keeps for the title, which status reports name.
    pub media_id: Option<u64>,
    /// The Overseerr/Jellyseerr user who made the request, which can route it to a profile.
    pub requested_by: Option<u64>,
    /// The one season of a show this item is for; `None` is the first season.
    pub season: Option<u32>,
}

impl ListItem {
    /// The id the item is remembered by: a request's id (and season), else the first id the
    /// list gave. `None` when the list gave no id at all, which leaves nothing to search by.
    #[must_use]
    pub fn key(&self) -> Option<String> {
        if self.imdb.is_none()
            && self.tmdb.is_none()
            && self.tvdb.is_none()
            && self.anilist.is_none()
        {
            return None;
        }
        if let Some(request) = self.request {
            return Some(match self.season {
                Some(season) => format!("seerr:{request}:s{season}"),
                None => format!("seerr:{request}"),
            });
        }
        if let Some(imdb) = &self.imdb {
            return Some(format!("imdb:{imdb}"));
        }
        if let Some(tmdb) = self.tmdb {
            return Some(format!("tmdb:{}:{tmdb}", self.media.as_str()));
        }
        if let Some(tvdb) = self.tvdb {
            return Some(format!("tvdb:{tvdb}"));
        }
        self.anilist.map(|anilist| format!("anilist:{anilist}"))
    }

    /// The search requests for the item, best first: the type and id the search service
    /// takes. A movie is searched by its id. A show is searched for the first episode of its
    /// season (to prepare it), or for the season pack first and that episode after (to queue
    /// it); the season is the requested one or the first.
    #[must_use]
    pub fn searches(&self, season_pack: bool) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        match self.media {
            Media::Movie => {
                if let Some(imdb) = &self.imdb {
                    out.push(("movie", imdb.clone()));
                }
                if let Some(tmdb) = self.tmdb {
                    out.push(("movie", format!("tmdb:{tmdb}")));
                }
                if let Some(anilist) = self.anilist {
                    out.push(("movie", format!("anilist:{anilist}")));
                }
            }
            Media::Show => {
                let ids: Vec<String> = [
                    self.imdb.clone(),
                    self.tvdb.map(|tvdb| format!("tvdb:{tvdb}")),
                    self.tmdb.map(|tmdb| format!("tmdb:{tmdb}")),
                ]
                .into_iter()
                .flatten()
                .collect();
                let season = self.season.unwrap_or(1);
                if season_pack {
                    out.extend(ids.iter().map(|id| ("season", format!("{id}:{season}"))));
                }
                out.extend(ids.iter().map(|id| ("series", format!("{id}:{season}:1"))));
                // An anime entry is one season, so its id takes the episode alone.
                if let Some(anilist) = self.anilist {
                    out.push(("series", format!("anilist:{anilist}:1")));
                }
            }
        }
        out
    }
}

impl fmt::Display for ListItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.year {
            Some(year) => write!(f, "{} ({year})", self.title),
            None => f.write_str(&self.title),
        }
    }
}

/// Why a source could not be read. The text never names a URL or a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceError {
    /// The service refused the stored login; the user has to connect again.
    NeedsReconnect,
    /// The service asked us to slow down; try again after this many seconds.
    RateLimited(u64),
    /// Anything else, in words.
    Failed(String),
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NeedsReconnect => f.write_str("Needs reconnect: the service refused the login"),
            Self::RateLimited(secs) => write!(f, "The service is rate limiting; retry in {secs} s"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

/// A valid `IMDb` id: `tt` and digits.
#[must_use]
pub fn imdb_id(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let digits = raw.strip_prefix("tt")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then(|| raw.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show() -> ListItem {
        ListItem {
            media: Media::Show,
            title: "Show".to_owned(),
            year: Some(2020),
            imdb: Some("tt1".to_owned()),
            tmdb: Some(2),
            tvdb: Some(3),
            anilist: None,
            request: None,
            is_4k: false,
            media_id: None,
            requested_by: None,
            season: None,
        }
    }

    #[test]
    fn the_key_is_the_first_id_the_list_gave() {
        assert_eq!(show().key().as_deref(), Some("imdb:tt1"));
        let mut item = show();
        item.imdb = None;
        assert_eq!(item.key().as_deref(), Some("tmdb:show:2"));
        item.tmdb = None;
        assert_eq!(item.key().as_deref(), Some("tvdb:3"));
        item.tvdb = None;
        assert_eq!(item.key(), None);
    }

    #[test]
    fn an_anime_with_only_an_anilist_id_is_searched_by_it() {
        let item = ListItem {
            imdb: None,
            tmdb: None,
            tvdb: None,
            anilist: Some(9),
            ..show()
        };
        assert_eq!(item.key().as_deref(), Some("anilist:9"));
        assert_eq!(item.searches(true), [("series", "anilist:9:1".to_owned())]);
        let movie = ListItem {
            media: Media::Movie,
            ..item
        };
        assert_eq!(movie.searches(false), [("movie", "anilist:9".to_owned())]);
    }

    #[test]
    fn a_request_is_keyed_by_its_id_and_season() {
        let mut item = ListItem {
            request: Some(7),
            ..show()
        };
        assert_eq!(item.key().as_deref(), Some("seerr:7"));
        item.season = Some(2);
        assert_eq!(item.key().as_deref(), Some("seerr:7:s2"));
        item.imdb = None;
        item.tmdb = None;
        item.tvdb = None;
        assert_eq!(item.key(), None, "nothing to search by");
    }

    #[test]
    fn a_requested_season_is_searched_by_every_id() {
        let item = ListItem {
            imdb: None,
            season: Some(3),
            ..show()
        };
        assert_eq!(
            item.searches(true),
            [
                ("season", "tvdb:3:3".to_owned()),
                ("season", "tmdb:2:3".to_owned()),
                ("series", "tvdb:3:3:1".to_owned()),
                ("series", "tmdb:2:3:1".to_owned()),
            ]
        );
        assert_eq!(
            item.searches(false),
            [
                ("series", "tvdb:3:3:1".to_owned()),
                ("series", "tmdb:2:3:1".to_owned()),
            ]
        );
    }

    #[test]
    fn a_show_is_searched_by_season_to_queue_and_by_episode_to_prepare() {
        assert_eq!(
            show().searches(true),
            [
                ("season", "tt1:1".to_owned()),
                ("season", "tvdb:3:1".to_owned()),
                ("season", "tmdb:2:1".to_owned()),
                ("series", "tt1:1:1".to_owned()),
                ("series", "tvdb:3:1:1".to_owned()),
                ("series", "tmdb:2:1:1".to_owned()),
            ]
        );
        assert_eq!(show().searches(false)[0], ("series", "tt1:1:1".to_owned()));
    }

    #[test]
    fn a_movie_is_searched_by_its_id() {
        let movie = ListItem {
            media: Media::Movie,
            tvdb: None,
            ..show()
        };
        assert_eq!(
            movie.searches(true),
            [("movie", "tt1".to_owned()), ("movie", "tmdb:2".to_owned())]
        );
    }

    #[test]
    fn imdb_ids_are_checked() {
        assert_eq!(imdb_id(" tt0111161 ").as_deref(), Some("tt0111161"));
        assert_eq!(imdb_id("tt"), None);
        assert_eq!(imdb_id("nm0000001"), None);
        assert_eq!(imdb_id("tt12a"), None);
    }
}
