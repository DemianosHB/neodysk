//! The compose template is the first-install path, so it may not lose what the container
//! needs. A file-level test instead of a YAML dependency: the template is small and stays
//! plain.

#[test]
fn the_compose_template_keeps_what_the_container_needs() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/docker-compose.yml"
    );
    let text = std::fs::read_to_string(path).expect("the compose template ships with the repo");
    for needle in [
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
        "docker compose up -d",
    ] {
        assert!(
            text.contains(needle),
            "deploy/docker-compose.yml lost {needle}"
        );
    }
    assert!(
        text.contains("NEODYSK_TAG=v"),
        "the template names a pinnable release tag, e.g. NEODYSK_TAG=v2.5.0"
    );
}
