//! The files under `docker/` against what the spec and the lockfile say
//! (spec 043 B-1, B-2, B-9, FR-006).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

const COMPOSE: &str = include_str!("../../../docker/compose.yml");
const DOCKERFILE: &str = include_str!("../../../docker/Dockerfile");
const CONFIGURATION: &str = include_str!("../../../docs/configuration.md");
const LOCKFILE: &str = include_str!("../../../Cargo.lock");
const TOOLCHAIN: &str = include_str!("../../../rust-toolchain.toml");

/// The lines of `text` that are neither empty nor a comment.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The lines below every `key:` of the compose file, trimmed.
fn below(key: &str) -> Vec<&'static str> {
    let mut found = Vec::new();
    let mut inside = None;
    for line in lines(COMPOSE) {
        if inside.is_some_and(|depth| indent(line) <= depth) {
            inside = None;
        }
        if inside.is_some() {
            found.push(line.trim());
        } else if line.trim() == format!("{key}:") {
            inside = Some(indent(line));
        }
    }
    found
}

/// The default of a build argument.
fn argument(name: &str) -> &'static str {
    lines(DOCKERFILE)
        .find_map(|line| line.strip_prefix(&format!("ARG {name}=")))
        .unwrap_or_else(|| panic!("{name} has no default"))
}

/// `image:tag@sha256:digest`, taken apart; the digest must be whole.
fn pinned(reference: &'static str) -> (&'static str, &'static str) {
    let (image, digest) = reference.split_once("@sha256:").expect("a digest");
    assert_eq!(digest.len(), 64, "{reference}");
    assert!(
        digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{reference}"
    );
    image.rsplit_once(':').expect("a tag")
}

#[test]
fn fr006_the_compose_file_opens_registration_on_loopback_only() {
    let settings: Vec<_> = below("environment")
        .into_iter()
        .filter(|line| line.contains("RAHI_IDP_REGISTRATION"))
        .collect();
    assert_eq!(settings, ["RAHI_IDP_REGISTRATION: open"]);

    let ports = below("ports");
    assert_eq!(ports.len(), 1, "{ports:?}");
    for port in &ports {
        assert!(port.starts_with("- \"127.0.0.1:"), "{port}");
    }
    // The ways round `ports`: its inline form, and the host's own network.
    assert_eq!(
        lines(COMPOSE)
            .filter(|line| line.trim().starts_with("ports"))
            .count(),
        1
    );
    assert!(!lines(COMPOSE).any(|line| line.contains("network_mode")));

    // The address people open is the published one.
    let port = ports
        .first()
        .and_then(|port| port.split(':').nth(1))
        .unwrap();
    assert!(
        below("environment")
            .contains(&format!("RAHI_PUBLIC_URL: http://localhost:{port}").as_str())
    );
}

#[test]
fn fr006_the_configuration_reference_names_the_three_values() {
    let row = CONFIGURATION
        .lines()
        .find(|line| line.starts_with("| `RAHI_IDP_REGISTRATION` |"))
        .unwrap();
    for value in ["`open`", "`token`", "`off`"] {
        assert!(row.contains(value), "{value}");
    }
}

/// B-9: an instance started without the setting has the chassis's default.
#[test]
fn b9_the_image_does_not_set_registration() {
    assert!(!lines(DOCKERFILE).any(|line| line.contains("REGISTRATION")));
}

/// B-8: the runtime image and the crates are one rahi version.
#[test]
fn b8_the_runtime_image_is_the_locked_rahi() {
    let lock: toml::Value = toml::from_str(LOCKFILE).unwrap();
    let locked = lock["package"]
        .as_array()
        .unwrap()
        .iter()
        .find(|package| package["name"].as_str() == Some("rahi-cli"))
        .and_then(|package| package["version"].as_str())
        .unwrap();
    assert_eq!(
        pinned(argument("RAHI_RUNTIME")),
        ("ghcr.io/statecrafting/rahi-runtime", locked)
    );
}

#[test]
fn b1_the_image_is_built_with_the_pinned_compiler() {
    let toolchain: toml::Value = toml::from_str(TOOLCHAIN).unwrap();
    let channel = toolchain["toolchain"]["channel"].as_str().unwrap();
    let (image, tag) = pinned(argument("RUST_IMAGE"));
    assert_eq!(
        (image, tag),
        ("rust", format!("{channel}-bookworm").as_str())
    );
    assert!(lines(DOCKERFILE).any(|line| line == format!("ENV RUSTUP_TOOLCHAIN={channel}")));
}

/// B-2: no weights unless asked for, and each variant says which it is.
#[test]
fn b2_the_default_image_has_no_weights_and_each_variant_says_so() {
    assert_eq!(argument("WEIGHTS"), "none");
    for variant in ["none", "embedded"] {
        assert!(
            lines(DOCKERFILE).any(|line| line == format!("FROM cell AS weights-{variant}")),
            "{variant}"
        );
        assert!(
            DOCKERFILE.contains(&format!(
                "LABEL ing.statecraft.aicortex.weights=\"{variant}\""
            )),
            "{variant}"
        );
    }
}
