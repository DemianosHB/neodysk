//! The compose template is the first-install path, so it may not lose what the container
//! needs. A file-level test instead of a YAML dependency: the template is small and stays
//! plain, and only *active* lines count — commenting a volume out must fail the test.

/// The template's active lines: blank lines and comments (commented-out settings included)
/// are dropped, so a disabled volume or device cannot pass as configured.
fn active(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

#[test]
fn the_compose_template_keeps_what_the_container_needs() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/docker-compose.yml"
    );
    let text = std::fs::read_to_string(path).expect("the compose template ships with the repo");
    let lines = active(&text);
    for entry in [
        "ghcr.io/demianoshb/neodysk-rust:${NEODYSK_TAG:-latest}",
        "container_name: neodysk",
        "restart: unless-stopped",
        "PUID: 1000",
        "PGID: 1000",
        "TZ: Etc/UTC",
        "\"3000:3000\"",
        "./config:/config",
        "/mnt:/mnt:rshared",
        "/sys/devices/virtual/bdi:/sys/devices/virtual/bdi:rw",
        "/dev/fuse:/dev/fuse",
        "SYS_ADMIN",
        "apparmor:unconfined",
    ] {
        assert!(
            lines.iter().any(|line| line.contains(entry)),
            "deploy/docker-compose.yml lost an active {entry}"
        );
    }
    // The pin example and the run command are guidance, so they live in the comments.
    for note in ["NEODYSK_TAG=v", "docker compose up -d"] {
        assert!(
            text.contains(note),
            "the template no longer explains {note}"
        );
    }
}
