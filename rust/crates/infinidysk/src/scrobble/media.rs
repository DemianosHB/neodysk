//! #1381: the ids Trakt knows a content id by.

use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use infinidysk_profiles::SearchService;

/// A content id as the player asked for it, taken apart.
#[derive(Debug, PartialEq, Eq)]
pub enum Wanted {
    Movie {
        id: Id,
    },
    Episode {
        show: Id,
        season: i32,
        number: i32,
    },
    /// An anime id; the movie or show behind it has to be looked up.
    Anime {
        provider: &'static str,
        id: i64,
        episode: Option<i32>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Id {
    Imdb(String),
    Tmdb(u64),
    Tvdb(u64),
}

impl Id {
    fn json(&self) -> Value {
        match self {
            Self::Imdb(id) => json!({ "imdb": id }),
            Self::Tmdb(id) => json!({ "tmdb": id }),
            Self::Tvdb(id) => json!({ "tvdb": id }),
        }
    }
}

const ANIME: [&str; 3] = ["kitsu", "mal", "anilist"];

fn imdb(raw: &str) -> Option<Id> {
    let digits = raw.strip_prefix("tt")?;
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| Id::Imdb(raw.to_owned()))
}

/// What `content_id` of a `content_type` (`movie` or `series`) names; `None` when it is
/// neither a movie nor one episode.
#[must_use]
pub fn parse(content_type: &str, content_id: &str) -> Option<Wanted> {
    let parts: Vec<&str> = content_id.split(':').collect();
    if let Some((provider, rest)) = parts.split_first()
        && let Some(provider) = ANIME.iter().copied().find(|p| p == provider)
    {
        let (id, episode) = match (content_type, rest) {
            ("series", [id, episode]) => (id, Some(episode.parse().ok()?)),
            ("movie", [id]) => (id, None),
            _ => return None,
        };
        return Some(Wanted::Anime {
            provider,
            id: id.parse().ok()?,
            episode,
        });
    }
    let external = |scheme: &str, n: &str| {
        let n = n.parse().ok()?;
        match scheme {
            "tmdb" => Some(Id::Tmdb(n)),
            "tvdb" => Some(Id::Tvdb(n)),
            _ => None,
        }
    };
    match (content_type, parts.as_slice()) {
        ("movie", [id]) => Some(Wanted::Movie { id: imdb(id)? }),
        ("movie", [scheme, n]) => Some(Wanted::Movie {
            id: external(scheme, n)?,
        }),
        ("series", [show, season, number]) => Some(Wanted::Episode {
            show: imdb(show)?,
            season: season.parse().ok()?,
            number: number.parse().ok()?,
        }),
        ("series", [scheme, n, season, number]) => Some(Wanted::Episode {
            show: external(scheme, n)?,
            season: season.parse().ok()?,
            number: number.parse().ok()?,
        }),
        _ => None,
    }
}

fn movie(id: &Id) -> Value {
    json!({ "movie": { "ids": id.json() } })
}

fn episode(show: &Id, season: i32, number: i32) -> Value {
    json!({
        "show": { "ids": show.json() },
        "episode": { "season": season, "number": number },
    })
}

/// The movie or the show and episode to report for a content id, or `None` when there is no
/// id to report it by.
pub async fn resolve(
    search: &SearchService,
    content_type: &str,
    content_id: &str,
    ct: &CancellationToken,
) -> Option<Value> {
    match parse(content_type, content_id)? {
        Wanted::Movie { id } => Some(movie(&id)),
        Wanted::Episode {
            show,
            season,
            number,
        } => Some(episode(&show, season, number)),
        Wanted::Anime {
            provider,
            id,
            episode: wanted,
        } => {
            let found = search
                .resolvers()
                .external
                .resolve(provider, id, ct)
                .await?;
            let show = found
                .imdb_id
                .as_deref()
                .and_then(|id| imdb(&format!("tt{}", id.trim_start_matches("tt"))))
                .or_else(|| {
                    found
                        .tvdb_id
                        .and_then(|id| u64::try_from(id).ok())
                        .map(Id::Tvdb)
                })?;
            match wanted {
                Some(number) => Some(episode(&show, found.season.max(1), number)),
                None => Some(movie(&show)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movies_and_episodes_are_taken_apart_and_anything_else_is_left_out() {
        assert_eq!(
            parse("movie", "tt0000001"),
            Some(Wanted::Movie {
                id: Id::Imdb("tt0000001".to_owned())
            })
        );
        assert_eq!(
            parse("movie", "tmdb:5"),
            Some(Wanted::Movie { id: Id::Tmdb(5) })
        );
        assert_eq!(
            parse("series", "tt0000001:2:3"),
            Some(Wanted::Episode {
                show: Id::Imdb("tt0000001".to_owned()),
                season: 2,
                number: 3
            })
        );
        assert_eq!(
            parse("series", "tvdb:9:1:4"),
            Some(Wanted::Episode {
                show: Id::Tvdb(9),
                season: 1,
                number: 4
            })
        );
        assert_eq!(
            parse("series", "kitsu:12:7"),
            Some(Wanted::Anime {
                provider: "kitsu",
                id: 12,
                episode: Some(7)
            })
        );
        for (kind, id) in [
            ("series", "tt0000001"),
            ("season", "tt0000001:2"),
            ("movie", "abc"),
            ("movie", "tt"),
            ("series", "tt0000001:x:3"),
        ] {
            assert_eq!(parse(kind, id), None, "{kind} {id}");
        }
    }
}
