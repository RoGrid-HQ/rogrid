use std::sync::LazyLock;

use serde::Deserialize;

pub const DEFAULTS_TOML: &str = include_str!("../defaults.toml");

#[derive(Debug, Deserialize)]
pub struct Defaults {
    pub network: NetworkDefaults,
    pub dev: DevDefaults,
    pub world: WorldDefaults,
    pub inspector: InspectorDefaults,
}

#[derive(Debug, Deserialize)]
pub struct NetworkDefaults {
    pub default_max_packet_bytes: usize,
    pub min_max_packet_bytes: usize,
    pub max_max_packet_bytes: usize,
    pub default_max_batch_messages: usize,
    pub min_max_batch_messages: usize,
    pub max_max_batch_messages: usize,
    pub max_unreliable_bytes: usize,
    pub unreliable_warn_bytes: usize,
    pub max_zero_size_budget: usize,
    pub max_refs: usize,
}

#[derive(Debug, Deserialize)]
pub struct DevDefaults {
    pub default_companion_port: u16,
    pub default_debounce_ms: u64,
}

#[derive(Debug, Deserialize)]
pub struct WorldDefaults {
    pub default_max_nodes: usize,
    pub min_max_nodes: usize,
    pub max_depth: usize,
    pub place_synced_services: Vec<String>,
    pub live_synced_services: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct InspectorDefaults {
    pub bindable_name: String,
}

static LOADED: LazyLock<Defaults> = LazyLock::new(|| {
    toml::from_str(DEFAULTS_TOML).expect("embedded crates/rogrid/defaults.toml must be valid TOML")
});

/// Returns the parsed shared defaults from `crates/rogrid/defaults.toml`.
pub fn get() -> &'static Defaults {
    &LOADED
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets;
    use crate::companion::{DEFAULT_COMPANION_PORT, MAX_WORLD_NODES};
    use crate::config::{
        DEFAULT_MAX_BATCH_MESSAGES, DEFAULT_MAX_PACKET_BYTES, DEFAULT_MAX_WORLD_NODES,
        MAX_MAX_BATCH_MESSAGES, MAX_MAX_PACKET_BYTES, MIN_MAX_BATCH_MESSAGES, MIN_MAX_PACKET_BYTES,
        MIN_MAX_WORLD_NODES,
    };
    use crate::emitter::codecs::{MAX_REFS, MAX_UNRELIABLE_BYTES, MAX_ZERO_SIZE_BUDGET};
    use crate::world::{MAX_WORLD_DEPTH, SYNCED_SERVICES};

    fn assert_luau_const(source: &str, file_label: &str, const_name: &str, expected: &str) {
        let needle = format!("local {const_name} = {expected}");
        assert!(
            source.lines().any(|line| line.trim() == needle),
            "drift detected in {file_label}: expected line `{needle}` matching crates/rogrid/defaults.toml"
        );
    }

    #[test]
    fn rust_and_luau_constants_match_defaults_toml() {
        let d = get();

        // 1. Rust constants stay strictly in sync with defaults.toml
        assert_eq!(DEFAULT_MAX_PACKET_BYTES, d.network.default_max_packet_bytes);
        assert_eq!(MIN_MAX_PACKET_BYTES, d.network.min_max_packet_bytes);
        assert_eq!(MAX_MAX_PACKET_BYTES, d.network.max_max_packet_bytes);
        assert_eq!(
            DEFAULT_MAX_BATCH_MESSAGES,
            d.network.default_max_batch_messages
        );
        assert_eq!(MIN_MAX_BATCH_MESSAGES, d.network.min_max_batch_messages);
        assert_eq!(MAX_MAX_BATCH_MESSAGES, d.network.max_max_batch_messages);
        assert_eq!(MAX_UNRELIABLE_BYTES, d.network.max_unreliable_bytes);
        assert_eq!(MAX_ZERO_SIZE_BUDGET, d.network.max_zero_size_budget);
        assert_eq!(MAX_REFS, d.network.max_refs);

        assert_eq!(DEFAULT_COMPANION_PORT, d.dev.default_companion_port);
        assert_eq!(
            crate::dev::DevOptions::default().debounce_ms,
            d.dev.default_debounce_ms
        );

        assert_eq!(DEFAULT_MAX_WORLD_NODES, d.world.default_max_nodes);
        assert_eq!(MAX_WORLD_NODES, d.world.default_max_nodes);
        assert_eq!(MIN_MAX_WORLD_NODES, d.world.min_max_nodes);
        assert_eq!(MAX_WORLD_DEPTH, d.world.max_depth);
        let rust_services: Vec<&str> = SYNCED_SERVICES.to_vec();
        let toml_place_services: Vec<&str> = d
            .world
            .place_synced_services
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(rust_services, toml_place_services);

        // 2. Luau runtime Codec.luau constants stay strictly in sync
        assert_luau_const(
            assets::RUNTIME_CODEC,
            "Codec.luau",
            "MAX_RELIABLE_BYTES",
            &d.network.default_max_packet_bytes.to_string(),
        );
        assert_luau_const(
            assets::RUNTIME_CODEC,
            "Codec.luau",
            "MAX_BATCH_MESSAGES",
            &d.network.default_max_batch_messages.to_string(),
        );
        assert_luau_const(
            assets::RUNTIME_CODEC,
            "Codec.luau",
            "MAX_UNRELIABLE_BYTES",
            &d.network.max_unreliable_bytes.to_string(),
        );
        assert_luau_const(
            assets::RUNTIME_CODEC,
            "Codec.luau",
            "MAX_REFS",
            &d.network.max_refs.to_string(),
        );
        assert_luau_const(
            assets::RUNTIME_CODEC,
            "Codec.luau",
            "UNRELIABLE_SEND_WARN_BYTES",
            &d.network.unreliable_warn_bytes.to_string(),
        );

        // 3. Luau runtime Inspector.luau constants stay strictly in sync
        assert_luau_const(
            assets::RUNTIME_INSPECTOR,
            "Inspector.luau",
            "UNRELIABLE_SIZE_WARN_BYTES",
            &d.network.unreliable_warn_bytes.to_string(),
        );
        assert_luau_const(
            assets::RUNTIME_INSPECTOR,
            "Inspector.luau",
            "INSPECTOR_BINDABLE_NAME",
            &format!("\"{}\"", d.inspector.bindable_name),
        );

        // 4. Luau Studio Companion plugin constants stay strictly in sync
        assert_luau_const(
            assets::PLUGIN_SOURCE,
            "plugin/init.server.luau",
            "DEFAULT_PORT",
            &d.dev.default_companion_port.to_string(),
        );
        assert_luau_const(
            assets::PLUGIN_SOURCE,
            "plugin/init.server.luau",
            "MAX_WORLD_DEPTH",
            &d.world.max_depth.to_string(),
        );
        assert_luau_const(
            assets::PLUGIN_SOURCE,
            "plugin/init.server.luau",
            "MAX_WORLD_NODES",
            &d.world.default_max_nodes.to_string(),
        );
        assert_luau_const(
            assets::PLUGIN_SOURCE,
            "plugin/init.server.luau",
            "INSPECTOR_BINDABLE_NAME",
            &format!("\"{}\"", d.inspector.bindable_name),
        );

        // Verify plugin SYNCED_SERVICES table contains every service from defaults.toml in order
        let plugin_synced_block = assets::PLUGIN_SOURCE
            .split("local SYNCED_SERVICES = {")
            .nth(1)
            .and_then(|s| s.split('}').next())
            .expect("plugin/init.server.luau must declare SYNCED_SERVICES");
        let plugin_services: Vec<&str> = plugin_synced_block
            .lines()
            .filter_map(|line| {
                let t = line.trim().trim_end_matches(',');
                t.strip_prefix('"')?.strip_suffix('"')
            })
            .collect();
        let toml_live_services: Vec<&str> = d
            .world
            .live_synced_services
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(
            plugin_services, toml_live_services,
            "plugin/init.server.luau SYNCED_SERVICES drifted from defaults.toml"
        );
    }

    #[test]
    fn website_versions_json_matches_cargo_minor_version() {
        let versions_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("website")
            .join("versions.json");
        if !versions_path.is_file() {
            // Packaged crate verification (`cargo package`) excludes `website/`.
            return;
        }
        let raw =
            std::fs::read_to_string(&versions_path).expect("failed to read website/versions.json");
        let parsed: serde_json::Value =
            serde_json::from_str(&raw).expect("website/versions.json must be valid JSON");
        let expected = format!(
            "v{}.{}",
            env!("CARGO_PKG_VERSION_MAJOR"),
            env!("CARGO_PKG_VERSION_MINOR")
        );
        assert_eq!(
            parsed["latest"].as_str(),
            Some(expected.as_str()),
            "website/versions.json `latest` drifted from Cargo.toml minor version"
        );
        let first_id = parsed["versions"]
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|v| v["id"].as_str());
        assert_eq!(
            first_id,
            Some(expected.as_str()),
            "website/versions.json first version entry drifted from Cargo.toml minor version"
        );
    }
}
