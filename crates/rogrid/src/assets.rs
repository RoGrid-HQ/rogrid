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

pub const MODULE_REACT: &str = include_str!("../luau/modules/react.luau");
pub const MODULE_FUSION: &str = include_str!("../luau/modules/fusion.luau");
pub const MODULE_VIDE: &str = include_str!("../luau/modules/vide.luau");
pub const MODULE_BOOT: &str = include_str!("../luau/modules/boot.luau");
pub const MODULE_PLACE_DEFAULT: &str =
    "--!strict\nreturn table.freeze({ id = \"default\", ids = table.freeze({}) })\n";
pub const MODULE_PROFILESTORE: &str = include_str!("../luau/modules/profilestore.luau");
pub const MODULE_LAPIS: &str = include_str!("../luau/modules/lapis.luau");
pub const MODULE_LYRA: &str = include_str!("../luau/modules/lyra.luau");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubmoduleRealm {
    Client,
    ClientAndFirst,
    Server,
    All,
}

impl SubmoduleRealm {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::ClientAndFirst => "client/first",
            Self::Server => "server",
            Self::All => "server/client/shared/first",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmoduleDef {
    pub name: &'static str,
    pub realm: SubmoduleRealm,
    pub auto_boot: bool,
    pub uses_runtime: bool,
    pub embedded_source: &'static str,
}

/// Compiler-bundled `@rogrid/<name>` submodules (canonical lowercase names).
pub const SUBMODULES: &[SubmoduleDef] = &[
    SubmoduleDef {
        name: "react",
        realm: SubmoduleRealm::Client,
        auto_boot: false,
        uses_runtime: true,
        embedded_source: MODULE_REACT,
    },
    SubmoduleDef {
        name: "fusion",
        realm: SubmoduleRealm::Client,
        auto_boot: false,
        uses_runtime: true,
        embedded_source: MODULE_FUSION,
    },
    SubmoduleDef {
        name: "vide",
        realm: SubmoduleRealm::Client,
        auto_boot: false,
        uses_runtime: true,
        embedded_source: MODULE_VIDE,
    },
    SubmoduleDef {
        name: "boot",
        realm: SubmoduleRealm::ClientAndFirst,
        auto_boot: false,
        uses_runtime: false,
        embedded_source: MODULE_BOOT,
    },
    SubmoduleDef {
        name: "place",
        realm: SubmoduleRealm::All,
        auto_boot: false,
        uses_runtime: false,
        embedded_source: MODULE_PLACE_DEFAULT,
    },
    SubmoduleDef {
        name: "profilestore",
        realm: SubmoduleRealm::Server,
        auto_boot: true,
        uses_runtime: true,
        embedded_source: MODULE_PROFILESTORE,
    },
    SubmoduleDef {
        name: "lapis",
        realm: SubmoduleRealm::Server,
        auto_boot: true,
        uses_runtime: true,
        embedded_source: MODULE_LAPIS,
    },
    SubmoduleDef {
        name: "lyra",
        realm: SubmoduleRealm::Server,
        auto_boot: true,
        uses_runtime: true,
        embedded_source: MODULE_LYRA,
    },
];

pub fn find_submodule(name: &str) -> Option<&'static SubmoduleDef> {
    SUBMODULES.iter().find(|s| s.name == name)
}

pub fn find_submodule_case_insensitive(name: &str) -> Option<&'static SubmoduleDef> {
    SUBMODULES
        .iter()
        .find(|s| s.name.eq_ignore_ascii_case(name))
}

pub fn submodule_names_list() -> String {
    SUBMODULES
        .iter()
        .map(|s| format!("`@rogrid/{}`", s.name))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Rewrites the single-source `require("../runtime")` inside a bundled `@rogrid/*` submodule
/// to either `"@rogrid"` (editor stubs) or `"@game/ReplicatedStorage/RoGrid/Runtime"` (emitted output).
pub fn rewrite_submodule_runtime_require(source: &str, target: &str) -> String {
    source.replace("require(\"../runtime\")", &format!("require(\"{target}\")"))
}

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
// Keep the font notices with the embedded UI, including in standalone CLI builds.
pub const INSPECTOR_CSS: &str = concat!(
    include_str!("../web/inspector/app.css"),
    "\n/*\n",
    include_str!("../web/inspector/fonts/inter-LICENSE.txt"),
    "\n",
    include_str!("../web/inspector/fonts/jetbrains-mono-LICENSE.txt"),
    "\n*/\n",
);
pub const INSPECTOR_JS: &str = include_str!("../web/inspector/app.js");
pub const INTER: &[u8] = include_bytes!("../web/inspector/fonts/inter.woff2");
pub const JETBRAINS_MONO: &[u8] = include_bytes!("../web/inspector/fonts/jetbrains-mono.woff2");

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

pub fn submodule_source(def: &SubmoduleDef) -> Cow<'static, str> {
    load_asset(&format!("modules/{}.luau", def.name), def.embedded_source)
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

        for sub in SUBMODULES {
            if sub.uses_runtime {
                assert!(
                    sub.embedded_source.contains("require(\"../runtime\")"),
                    "luau/modules/{}.luau must import runtime via require(\"../runtime\")",
                    sub.name
                );
            } else {
                assert!(
                    !sub.embedded_source.contains("require(\"../runtime\")"),
                    "standalone luau/modules/{}.luau must not import ../runtime",
                    sub.name
                );
            }
            for line in sub.embedded_source.lines() {
                let trimmed = line.trim_start();
                assert!(
                    !(trimmed.starts_with("read ") && !trimmed.starts_with("read =")),
                    "luau/modules/{}.luau must not emit `read ` property modifiers (old luau-lsp compatibility): {line}",
                    sub.name
                );
            }
            full_moon::parse(sub.embedded_source).unwrap_or_else(|errs| {
                panic!(
                    "Luau syntax error in luau/modules/{}.luau: {errs:?}",
                    sub.name
                )
            });
            let stub_src = rewrite_submodule_runtime_require(sub.embedded_source, "@rogrid");
            full_moon::parse(&stub_src).unwrap_or_else(|errs| {
                panic!(
                    "Luau syntax error in stub-rewritten luau/modules/{}.luau: {errs:?}",
                    sub.name
                )
            });
            let out_src = rewrite_submodule_runtime_require(
                sub.embedded_source,
                "@game/ReplicatedStorage/RoGrid/Runtime",
            );
            full_moon::parse(&out_src).unwrap_or_else(|errs| {
                panic!(
                    "Luau syntax error in output-rewritten luau/modules/{}.luau: {errs:?}",
                    sub.name
                )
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
