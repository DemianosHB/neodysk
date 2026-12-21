// Hand-written search titles and descriptions for the docs pages people land on first.
// The wiki pages keep their short H1; `title` here only replaces the <title> tag (Starlight
// appends " | neodysk"). Every other page keeps the title and first-paragraph description
// that sync-docs.mjs derives. Descriptions must stay between 50 and 160 characters.
export const docsSeo = {
  Home: {
    title: "neodysk docs: Usenet streaming for Plex, Jellyfin and Emby",
    description:
      "Documentation for neodysk, a self-hosted Usenet virtual filesystem for Sonarr, Radarr, Plex, Jellyfin and Emby. Nothing is downloaded to disk.",
  },
  "Quick-Start": {
    title: "Quick start: install neodysk with Docker",
    description:
      "Install neodysk with Docker Compose, create the admin account, add a Usenet provider and mount the library for Plex, Jellyfin or Emby in a few steps.",
  },
  "Connect-Arr-Apps": {
    title: "Connect Sonarr and Radarr to neodysk as a SABnzbd client",
    description:
      "Add neodysk to Sonarr, Radarr and other Arr apps as a SABnzbd download client, set the category folders and import completed releases as streamable files.",
  },
  "Media-Servers": {
    title: "Use neodysk with Plex, Jellyfin and Emby",
    description:
      "Point Plex, Jellyfin or Emby at the neodysk mount, set the permissions, and trigger library scans automatically when new releases arrive.",
  },
  FAQ: {
    title: "neodysk FAQ: Usenet streaming questions answered",
    description:
      "Answers to common questions about neodysk: how streaming without a download works, what it needs, how it differs from rclone and SABnzbd, and its limits.",
  },
  Features: {
    title: "neodysk features: streaming, repair, WebDAV and FUSE",
    description:
      "Everything neodysk does: stream Usenet files on demand over FUSE and WebDAV, health checks, PAR2 repair, provider cascade, watchlists and notifications.",
  },
  "Streaming-Only": {
    title: "Stream Usenet releases in Stremio apps with neodysk",
    description:
      "Use neodysk only for playback in Stremio-based apps, without Sonarr, Radarr or a media server: add the addon, pick a release and press play.",
  },
  "WebDAV-Only": {
    title: "Mount a Usenet library over WebDAV with neodysk",
    description:
      "Run neodysk without FUSE and serve the library over WebDAV for Plex, Jellyfin, Emby or rclone, with the login and path rules you need.",
  },
  Troubleshooting: {
    title: "Troubleshooting neodysk: playback, imports and providers",
    description:
      "Fix common neodysk problems: playback that stalls or fails, imports that do not finish, provider and connection errors, and what the log lines mean.",
  },
  "Upgrade-from-1x": {
    title: "Upgrade to neodysk 2.x from 1.x, Decypharr or altmount",
    description:
      "Move an existing infinidysk 1.x, altmount or Decypharr Usenet library to neodysk 2.x with the one-time importer, and roll back while the old links still work.",
  },
  "Settings-Reference": {
    title: "neodysk settings reference: every option and variable",
    description:
      "Every neodysk setting with its default, its environment variable and what it does, grouped like the Settings pages in the web UI.",
  },
};
