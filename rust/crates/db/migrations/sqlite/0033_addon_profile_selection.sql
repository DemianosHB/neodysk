-- #316: the search profile a Stremio addon installation searches with, picked on the
-- addon's `/configure` page. `profile_token` is the token in the addon URL; no row means
-- the installation searches with its own profile.
CREATE TABLE IF NOT EXISTS addon_profile_selections (
    profile_token TEXT PRIMARY KEY NOT NULL,
    selected_profile_token TEXT NOT NULL,
    updated_at BIGINT NOT NULL
);
