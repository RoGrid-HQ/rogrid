use std::borrow::Cow;
use std::path::PathBuf;

pub const RUNTIME_INIT: &str = include_str!("../luau/runtime/init.luau");
pub const RUNTIME_VALIDATORS: &str = include_str!("../luau/runtime/Validators.luau");
pub const RUNTIME_TYPES: &str = include_str!("../luau/runtime/Types.luau");
pub const RUNTIME_STATE: &str = include_str!("../luau/runtime/State.luau");
pub const RUNTIME_CODEC: &str = include_str!("../luau/runtime/Codec.luau");
pub const RUNTIME_ENV: &str = include_str!("../luau/runtime/Env.luau");
pub const RUNTIME_LIFECYCLE: &str = include_str!("../luau/runtime/Lifecycle.luau");
pub const RUNTIME_STATE_WIRE: &str = include_str!("../luau/runtime/StateWire.luau");
pub const RUNTIME_SERVER_STATE: &str = include_str!("../luau/runtime/ServerState.luau");
pub const RUNTIME_SAVED_STATE: &str = include_str!("../luau/runtime/SavedState.luau");
pub const RUNTIME_MAPS: &str = include_str!("../luau/runtime/Maps.luau");
pub const RUNTIME_BATCH: &str = include_str!("../luau/runtime/Batch.luau");
pub const RUNTIME_SERVER: &str = include_str!("../luau/runtime/Server.luau");
pub const RUNTIME_CLIENT: &str = include_str!("../luau/runtime/Client.luau");
pub const RUNTIME_INSPECTOR: &str = include_str!("../luau/runtime/Inspector.luau");
pub const PLUGIN_SOURCE: &str = include_str!("../luau/plugin/init.server.luau");

/// All runtime modules emitted under `ReplicatedStorage/RoGrid/`.
/// Dev-only `Inspector.luau` must NEVER appear in this list.
pub const REPLICATED_RUNTIME_FILES: &[(&str, &str)] = &[
    ("init.luau", RUNTIME_INIT),
    ("Types.luau", RUNTIME_TYPES),
    ("State.luau", RUNTIME_STATE),
    ("Validators.luau", RUNTIME_VALIDATORS),
    ("Codec.luau", RUNTIME_CODEC),
    ("Env.luau", RUNTIME_ENV),
    ("Lifecycle.luau", RUNTIME_LIFECYCLE),
    ("StateWire.luau", RUNTIME_STATE_WIRE),
    ("ServerState.luau", RUNTIME_SERVER_STATE),
    ("SavedState.luau", RUNTIME_SAVED_STATE),
    ("Maps.luau", RUNTIME_MAPS),
    ("Batch.luau", RUNTIME_BATCH),
    ("Server.luau", RUNTIME_SERVER),
    ("Client.luau", RUNTIME_CLIENT),
];
pub const INSPECTOR_HTML: &str = include_str!("../web/inspector/index.html");
pub const INSPECTOR_CSS: &str = include_str!("../web/inspector/app.css");
pub const INSPECTOR_JS: &str = include_str!("../web/inspector/app.js");

pub const DEV_ASSETS_ENV: &str = "ROGRID_DEV_ASSETS";

/// Returns the workspace `crates/rogrid/luau/` directory when running a debug build
/// with `ROGRID_DEV_ASSETS=1`. Always returns `None` in release builds.
pub fn dev_luau_dir() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    {
        if std::env::var_os(DEV_ASSETS_ENV).is_some_and(|v| v == "1" || v == "true") {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("luau");
            if dir.is_dir() {
                return Some(dir);
            }
        }
    }
    None
}

fn load_asset(rel: &str, embedded: &'static str) -> Cow<'static, str> {
    if let Some(luau_dir) = dev_luau_dir()
        && let Ok(src) = std::fs::read_to_string(luau_dir.join(rel))
    {
        return Cow::Owned(src);
    }
    Cow::Borrowed(embedded)
}

pub fn runtime_source(file: &str, embedded: &'static str) -> Cow<'static, str> {
    load_asset(&format!("runtime/{file}"), embedded)
}

pub fn plugin_source() -> Cow<'static, str> {
    load_asset("plugin/init.server.luau", PLUGIN_SOURCE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_luau_sources_parse_cleanly() {
        for (name, source) in REPLICATED_RUNTIME_FILES {
            assert_ne!(
                *name, "Inspector.luau",
                "Inspector.luau must never be in REPLICATED_RUNTIME_FILES"
            );
            full_moon::parse(source).unwrap_or_else(|errs| {
                panic!("Luau syntax error in luau/runtime/{name}: {errs:?}")
            });
        }

        let extra = [
            ("luau/runtime/Inspector.luau", RUNTIME_INSPECTOR),
            ("luau/plugin/init.server.luau", PLUGIN_SOURCE),
        ];
        for (label, source) in extra {
            full_moon::parse(source)
                .unwrap_or_else(|errs| panic!("Luau syntax error in {label}: {errs:?}"));
        }
    }
}
