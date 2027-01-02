//! #1381: the services playback can be reported to, and where they live.

/// A service an access link can be connected to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Service {
    Trakt,
    Simkl,
    Mdblist,
}

impl Service {
    pub const ALL: [Self; 3] = [Self::Trakt, Self::Simkl, Self::Mdblist];

    /// The name in the database, the routes and the logs.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Trakt => "trakt",
            Self::Simkl => "simkl",
            Self::Mdblist => "mdblist",
        }
    }

    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == name)
    }
}

/// The addresses of the services' APIs; the tests point them at a local server.
#[derive(Clone, Debug)]
pub struct Bases {
    pub trakt: String,
    pub simkl: String,
    pub mdblist: String,
}

impl Default for Bases {
    fn default() -> Self {
        Self {
            trakt: "https://api.trakt.tv".to_owned(),
            simkl: "https://api.simkl.com".to_owned(),
            mdblist: "https://api.mdblist.com".to_owned(),
        }
    }
}

impl Bases {
    /// Every service at one address.
    #[must_use]
    pub fn all(base: &str) -> Self {
        Self {
            trakt: base.to_owned(),
            simkl: base.to_owned(),
            mdblist: base.to_owned(),
        }
    }
}
