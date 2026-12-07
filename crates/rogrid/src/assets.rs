use std::borrow::Cow;
use std::path::PathBuf;

pub const RUNTIME_INIT: &str = include_str!("../luau/runtime/init.luau");
pub const RUNTIME_VALIDATORS: &str = include_str!("../luau/runtime/Validators.luau");
pub const RUNTIME_TYPES: &str = include_str!("../luau/runtime/Types.luau");
pub const RUNTIME_STATE: &str = include_str!("../luau/runtime/State.luau");
pub const RUNTIME_CODEC: &str = include_str!("../luau/runtime/Codec.luau");
pub const RUNTIME_INSPECTOR: &str = include_str!("../luau/runtime/Inspector.luau");
pub const PLUGIN_SOURCE: &str = include_str!("../luau/plugin/init.server.luau");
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

pub fn inspector_html() -> Cow<'static, str> {
    Cow::Borrowed(INSPECTOR_HTML)
}

pub fn inspector_css() -> Cow<'static, str> {
    Cow::Borrowed(INSPECTOR_CSS)
}

pub fn inspector_js() -> Cow<'static, str> {
    Cow::Borrowed(INSPECTOR_JS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_luau_sources_parse_cleanly() {
        let files = [
            ("luau/runtime/init.luau", RUNTIME_INIT),
            ("luau/runtime/Validators.luau", RUNTIME_VALIDATORS),
            ("luau/runtime/Types.luau", RUNTIME_TYPES),
            ("luau/runtime/State.luau", RUNTIME_STATE),
            ("luau/runtime/Codec.luau", RUNTIME_CODEC),
            ("luau/runtime/Inspector.luau", RUNTIME_INSPECTOR),
            ("luau/plugin/init.server.luau", PLUGIN_SOURCE),
        ];

        for (label, source) in files {
            full_moon::parse(source)
                .unwrap_or_else(|errs| panic!("Luau syntax error in {label}: {errs:?}"));
        }
    }
}
