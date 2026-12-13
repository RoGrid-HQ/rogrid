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
        assert_luau_const(
            assets::RUNTIME_BATCH,
            "Batch.luau",
            "BATCH_ZERO_SIZE_BUDGET",
            &d.network.max_zero_size_budget.to_string(),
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

        let parse_plugin_service_list = |const_name: &str| -> Vec<&str> {
            let marker = format!("local {const_name} = {{");
            let block = assets::PLUGIN_SOURCE
                .split(&marker)
                .nth(1)
                .and_then(|s| s.split('}').next())
                .unwrap_or_else(|| panic!("plugin/init.server.luau must declare {const_name}"));
            block
                .lines()
                .filter_map(|line| {
                    let t = line.trim().trim_end_matches(',');
                    t.strip_prefix('"')?.strip_suffix('"')
                })
                .collect()
        };

        // Verify plugin SYNCED_SERVICES and TAG_SERVICES stay strictly in sync with defaults.toml
        let plugin_services = parse_plugin_service_list("SYNCED_SERVICES");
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

        let plugin_tag_services = parse_plugin_service_list("TAG_SERVICES");
        assert_eq!(
            plugin_tag_services, toml_place_services,
            "plugin/init.server.luau TAG_SERVICES drifted from defaults.toml"
        );
    }
}
