//! The compose template is the first-install path, so it may not lose what the container
//! needs. A file-level test instead of a YAML dependency: the template is small and stays
//! plain, and only *active* lines count — commenting a volume out must fail the test. The
//! Unraid template mirrors the same image, port and permissions, so the two files are
//! compared instead of restating the values twice. The two variants carry the same rule:
//! the WebDAV-only template may not gain a permission it exists to avoid (#833), and the
//! update overlay may not lose the labels or the profiles that keep the sidecars opt-in
//! (#832).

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

/// The image reference of the compose service's `image:` line.
fn compose_image<'a>(lines: &[&'a str]) -> &'a str {
    lines
        .iter()
        .find_map(|line| line.strip_prefix("image:"))
        .map(str::trim)
        .expect("deploy/docker-compose.yml names its image on an active line")
}

/// The repository of an image reference, without its tag: `ghcr.io/x/y:${TAG}` keeps the
/// tag's own colon, so the split happens after the last path separator only.
fn image_repository(image: &str) -> &str {
    let after_last_slash = image.rfind('/').map_or(0, |slash| slash + 1);
    match image[after_last_slash..].find(':') {
        Some(offset) => &image[..after_last_slash + offset],
        None => image,
    }
}

#[test]
fn the_image_repository_drops_the_tag() {
    assert_eq!(
        image_repository("ghcr.io/demianoshb/neodysk-rust:${NEODYSK_TAG:-latest}"),
        "ghcr.io/demianoshb/neodysk-rust"
    );
    assert_eq!(image_repository("neodysk:latest"), "neodysk");
    assert_eq!(image_repository("neodysk"), "neodysk");
}

/// The container side of the compose template's first published port, so the Unraid
/// template's port cannot drift from the one the compose file publishes.
fn compose_container_port<'a>(lines: &[&'a str]) -> &'a str {
    let mapping = lines
        .iter()
        .find(|line| line.starts_with("- \"") && line.contains(':'))
        .copied()
        .expect("deploy/docker-compose.yml publishes a port on an active line");
    let mapping = mapping
        .trim_start_matches("- \"")
        .trim_end_matches('"')
        .trim();
    match mapping.split_once(':') {
        Some((_, container)) => container,
        None => panic!("the published port {mapping} is not written host:container"),
    }
}

/// The value of an Unraid template `Config` entry, found by its `Target` attribute.
fn xml_config_value<'a>(xml: &'a str, target: &str) -> &'a str {
    let needle = format!("Target=\"{target}\"");
    let start = xml
        .find(&needle)
        .unwrap_or_else(|| panic!("the Unraid template has no Config entry for {target}"));
    let open = xml[start..]
        .find('>')
        .unwrap_or_else(|| panic!("the Config entry for {target} has no value"))
        + start
        + 1;
    let rest = &xml[open..];
    let end = rest
        .find("</Config>")
        .unwrap_or_else(|| panic!("the Config entry for {target} is not closed"));
    rest[..end].trim()
}

/// The text of an Unraid template element, e.g. `Repository`.
fn xml_field<'a>(xml: &'a str, field: &str) -> &'a str {
    let open = format!("<{field}>");
    let close = format!("</{field}>");
    let start = xml
        .find(&open)
        .unwrap_or_else(|| panic!("the Unraid template has no <{field}> element"))
        + open.len();
    let rest = &xml[start..];
    let end = rest
        .find(&close)
        .unwrap_or_else(|| panic!("the Unraid template's <{field}> element is not closed"));
    &rest[..end]
}

#[test]
fn the_unraid_template_agrees_with_the_compose_template() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy");
    let compose = std::fs::read_to_string(format!("{dir}/docker-compose.yml"))
        .expect("the compose template ships with the repo");
    let compose_lines = active(&compose);
    let repository = image_repository(compose_image(&compose_lines));
    let port = compose_container_port(&compose_lines);

    let xml = std::fs::read_to_string(format!("{dir}/unraid/neodysk.xml"))
        .expect("the Unraid template ships with the repo");

    assert_eq!(xml_field(&xml, "Name"), "neodysk");
    assert_eq!(
        image_repository(xml_field(&xml, "Repository")),
        repository,
        "the Unraid template points at another image than deploy/docker-compose.yml"
    );
    assert_eq!(
        xml_field(&xml, "WebUI"),
        format!("http://[IP]:[PORT:{port}]/"),
        "the Unraid template's WebUI does not open the port deploy/docker-compose.yml publishes"
    );
    assert!(
        xml.contains(&format!(
            "Target=\"{port}\" Default=\"{port}\" Mode=\"tcp\""
        )),
        "the Unraid template has no port entry for the port deploy/docker-compose.yml publishes"
    );
    // The three pass-through settings the container cannot start the mount without. The
    // compose file carries them as a device, a capability and a security option; the
    // template carries the equivalent docker run flags.
    let extra = xml_field(&xml, "ExtraParams");
    for param in [
        "--device=/dev/fuse",
        "--cap-add=SYS_ADMIN",
        "--security-opt=apparmor:unconfined",
    ] {
        assert!(
            extra.contains(param),
            "the Unraid template's ExtraParams lost {param}"
        );
    }
    for target in [
        "/config",
        "/mnt/infinidysk",
        "/sys/devices/virtual/bdi",
        "PUID",
        "PGID",
        "TZ",
    ] {
        assert!(
            xml.contains(&format!("Target=\"{target}\"")),
            "the Unraid template lost its {target} entry"
        );
    }
    assert!(
        xml.contains("Mode=\"rw,shared\""),
        "the Unraid library path must keep the shared propagation the mount needs"
    );
    // The library folder is the mount point itself, and the only host folder outside the
    // config: handing the container the bare /mnt would expose every Unraid share.
    assert!(
        !xml.contains("Target=\"/mnt\""),
        "the Unraid template maps the whole host /mnt instead of the library folder"
    );
    assert_eq!(
        xml_config_value(&xml, "/mnt/infinidysk"),
        xml_config_value(&xml, "INFINIDYSK__MOUNT__DIR"),
        "the Unraid library path and the mount path setting disagree"
    );
    assert!(
        xml_field(&xml, "Overview").contains("/mnt/infinidysk"),
        "the Unraid template's Overview no longer names the mount path"
    );
    assert!(
        xml_field(&xml, "Overview").contains("Read/Write:Slave"),
        "the Unraid template's Overview no longer tells other containers to use a slave mount"
    );
}

#[test]
fn the_elfhosted_compose_template_keeps_what_a_managed_app_needs() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/docker-compose.elfhosted.yml"
    );
    let text = std::fs::read_to_string(path).expect("the Elfhosted template ships with the repo");
    let lines = active(&text);
    for entry in [
        "ghcr.io/demianoshb/neodysk-rust:${NEODYSK_TAG:-latest}",
        "container_name: neodysk",
        "restart: unless-stopped",
        "PUID: 1000",
        "PGID: 1000",
        "TZ: Etc/UTC",
        "\"${NEODYSK_PORT:-3000}:3000\"",
        "./config:/config",
    ] {
        assert!(
            lines.iter().any(|line| line.contains(entry)),
            "deploy/docker-compose.elfhosted.yml lost an active {entry}"
        );
    }
    // The pin example, the run command and the platform settings are guidance, so they
    // live in the comments.
    for note in [
        "NEODYSK_TAG=v",
        "docker compose -f docker-compose.elfhosted.yml up -d",
        "public URL",
        "trusted_proxies",
    ] {
        assert!(
            text.contains(note),
            "the Elfhosted template no longer explains {note}"
        );
    }
}

/// The WebDAV-only template is the way out for hosts that cannot pass the FUSE device and
/// the capability into a container, so it must keep the image, the port and the config
/// folder of the standard template and must not gain a single one of the four permissions
/// it exists to avoid (#833).
#[test]
fn the_webdav_only_compose_template_leaves_out_every_mount_permission() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/docker-compose.webdav-only.yml"
    );
    let text = std::fs::read_to_string(path).expect("the WebDAV-only template ships");
    let lines = active(&text);
    for entry in [
        "ghcr.io/demianoshb/neodysk-rust:${NEODYSK_TAG:-latest}",
        "container_name: neodysk",
        "restart: unless-stopped",
        "PUID: 1000",
        "PGID: 1000",
        "TZ: Etc/UTC",
        "INFINIDYSK__MOUNT__FUSE: \"false\"",
        "\"3000:3000\"",
        "./config:/config",
        "/mnt:/mnt",
        "/sys/devices/virtual/bdi:/sys/devices/virtual/bdi:rw",
    ] {
        assert!(
            lines.iter().any(|line| line.contains(entry)),
            "deploy/docker-compose.webdav-only.yml lost an active {entry}"
        );
    }
    // The library volume stays a plain bind mount: nothing is mounted into the container,
    // so the shared propagation the FUSE mount needs is not there either.
    assert!(
        lines.contains(&"- /mnt:/mnt"),
        "the library volume of the WebDAV-only template changed its propagation"
    );
    // What the file exists to leave out. A commented mention is fine and expected — the
    // file explains itself — but no active line may carry one of them.
    for forbidden in [
        "/dev/fuse",
        "SYS_ADMIN",
        "apparmor",
        "rshared",
        "devices:",
        "cap_add",
    ] {
        assert!(
            !lines.iter().any(|line| line.contains(forbidden)),
            "deploy/docker-compose.webdav-only.yml asks for {forbidden} on an active line"
        );
    }
    // The run command and the reason are guidance, so they live in the comments.
    for note in [
        "docker compose -f docker-compose.webdav-only.yml up -d",
        "WebDAV-only",
        "/dev/fuse",
        "NEODYSK_TAG=v",
    ] {
        assert!(
            text.contains(note),
            "the WebDAV-only template no longer explains {note}"
        );
    }
}

/// The update overlay is unusable without the labels the sidecars filter on and without a
/// profile per sidecar: without them both sidecars start at once, or neither finds
/// neodysk (#832).
#[test]
fn the_update_overlay_keeps_its_labels_and_profiles() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/docker-compose.updates.yml"
    );
    let text = std::fs::read_to_string(path).expect("the update overlay ships with the repo");
    let lines = active(&text);
    for entry in [
        "diun.enable: \"true\"",
        "com.centurylinklabs.watchtower.enable: \"true\"",
        "crazymax/diun:latest",
        "containrrr/watchtower:latest",
        "profiles:",
        "- diun",
        "- watchtower",
        "DIUN_PROVIDERS_DOCKER_WATCHBYDEFAULT: \"false\"",
        "DIUN_NOTIF_WEBHOOK_ENDPOINT: ${DIUN_WEBHOOK_URL}",
        "WATCHTOWER_LABEL_ENABLE: \"true\"",
        "WATCHTOWER_CLEANUP: \"true\"",
        "WATCHTOWER_SCHEDULE:",
    ] {
        assert!(
            lines.iter().any(|line| line.contains(entry)),
            "deploy/docker-compose.updates.yml lost an active {entry}"
        );
    }
    // Both sidecars read the Docker socket; one of them only reads it.
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("/var/run/docker.sock:/var/run/docker.sock"))
            .count(),
        2,
        "each sidecar mounts the Docker socket exactly once"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.ends_with("/var/run/docker.sock:ro")),
        "the notifying sidecar reads the Docker socket read-only"
    );
    // The overlay only adds to the stack: the neodysk service it labels names no image of
    // its own, so `-f docker-compose.yml -f docker-compose.updates.yml` keeps the tag.
    let neodysk = text
        .split("  neodysk:")
        .nth(1)
        .expect("the overlay labels the neodysk service");
    let neodysk = neodysk.split("\n  diun:").next().unwrap_or(neodysk);
    assert!(
        !active(neodysk)
            .iter()
            .any(|line| line.starts_with("image:")),
        "the overlay redefines the neodysk image instead of adding labels"
    );
    // The backup rule and the pin recommendation are the point of the file, and no webhook
    // URL is written into it.
    for note in [
        "Back up ./config before",
        "NEODYSK_TAG=v",
        "docker compose -f docker-compose.yml -f docker-compose.updates.yml",
    ] {
        assert!(
            text.contains(note),
            "the update overlay no longer explains {note}"
        );
    }
    for secret in [
        "https://discord.com/api/webhooks/",
        "hooks.slack.com/services/",
    ] {
        assert!(
            !text.contains(secret),
            "the update overlay carries a webhook URL in the file"
        );
    }
}
