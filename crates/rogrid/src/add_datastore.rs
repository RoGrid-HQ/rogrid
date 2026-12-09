use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use full_moon::LuaVersion;
use full_moon::ast::{
    Call, Expression, Field, FunctionCall, Index, LastStmt, Prefix, Stmt, Suffix, TableConstructor,
    Var,
};
use full_moon::visitors::Visitor;
use walkdir::WalkDir;

use crate::config::{PackageManagerKind, RoGridConfig};
use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util::{ensure_no_symlink_or_escape, safe_write_file};
use crate::parser::rewriter::extract_top_level_requires;
use crate::parser::types::extract_ident;

type TemplateRenderer = fn(&TemplateVars) -> String;

/// Supported DataStore libraries for `rogrid add datastore <library>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, ValueEnum)]
pub enum DatastoreLibrary {
    #[value(name = "profilestore", alias = "profile-store")]
    ProfileStore,
    #[value(name = "profileservice", alias = "profile-service")]
    ProfileService,
    #[value(name = "lapis")]
    Lapis,
    #[value(name = "documentservice", alias = "document-service")]
    DocumentService,
    #[value(name = "datakeep", alias = "data-keep")]
    DataKeep,
    #[value(name = "lyra")]
    Lyra,
    #[value(name = "raw", alias = "datastoreservice")]
    Raw,
}

impl DatastoreLibrary {
    pub const ALL: [DatastoreLibrary; 7] = [
        DatastoreLibrary::ProfileStore,
        DatastoreLibrary::ProfileService,
        DatastoreLibrary::Lapis,
        DatastoreLibrary::DocumentService,
        DatastoreLibrary::DataKeep,
        DatastoreLibrary::Lyra,
        DatastoreLibrary::Raw,
    ];

    pub fn slug(self) -> &'static str {
        match self {
            Self::ProfileStore => "profilestore",
            Self::ProfileService => "profileservice",
            Self::Lapis => "lapis",
            Self::DocumentService => "documentservice",
            Self::DataKeep => "datakeep",
            Self::Lyra => "lyra",
            Self::Raw => "raw",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::ProfileStore => "ProfileStore",
            Self::ProfileService => "ProfileService",
            Self::Lapis => "Lapis",
            Self::DocumentService => "DocumentService",
            Self::DataKeep => "DataKeep",
            Self::Lyra => "Lyra",
            Self::Raw => "Raw DataStoreService",
        }
    }

    pub fn from_slug(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "profilestore" | "profile-store" => Some(Self::ProfileStore),
            "profileservice" | "profile-service" => Some(Self::ProfileService),
            "lapis" => Some(Self::Lapis),
            "documentservice" | "document-service" => Some(Self::DocumentService),
            "datakeep" | "data-keep" => Some(Self::DataKeep),
            "lyra" => Some(Self::Lyra),
            "raw" | "datastoreservice" => Some(Self::Raw),
            _ => None,
        }
    }

    pub fn expected_state_ctor(self) -> &'static str {
        match self {
            Self::Lyra => "mirrorState",
            _ => "savedState",
        }
    }

    pub fn default_package_name(self) -> Option<&'static str> {
        match self {
            Self::ProfileStore => Some("ProfileStore"),
            Self::ProfileService => Some("ProfileService"),
            Self::Lapis => Some("Lapis"),
            Self::DocumentService => Some("DocumentService"),
            Self::DataKeep => Some("DataKeep"),
            Self::Lyra => Some("Lyra"),
            Self::Raw => None,
        }
    }

    /// Tested upstream library version that the bundled template targets.
    pub fn tested_upstream_version(self) -> &'static str {
        match self {
            Self::ProfileStore => "1.0.3",
            Self::ProfileService => "legacy (frozen)",
            Self::Lapis => "0.3.4",
            Self::DocumentService => "1.x",
            Self::DataKeep => "6.x / 7.x",
            Self::Lyra => "0.6.x",
            Self::Raw => "Roblox DataStoreService",
        }
    }

    /// Historical template versions kept in the binary so `--diff` can show clean `vOld -> vLatest` diffs.
    pub fn latest_version(self) -> u32 {
        self.template_versions()
            .last()
            .map(|(v, _)| *v)
            .unwrap_or(1)
    }

    fn template_versions(self) -> &'static [(u32, TemplateRenderer)] {
        match self {
            Self::ProfileStore => &[(1, render_profilestore_v1)],
            Self::ProfileService => &[(1, render_profileservice_v1)],
            Self::Lapis => &[(1, render_lapis_v1)],
            Self::DocumentService => &[(1, render_documentservice_v1)],
            Self::DataKeep => &[(1, render_datakeep_v1)],
            Self::Lyra => &[(1, render_lyra_v1)],
            Self::Raw => &[(1, render_raw_v1)],
        }
    }

    pub fn render_version(self, version: u32, vars: &TemplateVars) -> Option<String> {
        self.template_versions()
            .iter()
            .find(|(v, _)| *v == version)
            .map(|(_, f)| f(vars))
    }
}

#[derive(Debug, Clone)]
pub struct AddDatastoreOptions {
    pub library: DatastoreLibrary,
    pub module: Option<String>,
    pub state: Option<String>,
    pub out: String,
    pub diff: bool,
    pub update: bool,
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateStamp {
    pub library: DatastoreLibrary,
    pub version: u32,
    pub module: String,
    pub state: String,
    pub hash: String,
}

#[derive(Debug, Clone)]
pub struct TemplateVars {
    pub module: String,
    pub state: String,
    pub require_service: Option<&'static str>,
    pub require_folder: Option<&'static str>,
    pub require_name: Option<String>,
}

#[derive(Debug, Clone)]
pub enum AddDatastoreOutcome {
    Created {
        data_file: Option<PathBuf>,
        datastore_file: PathBuf,
        install_hint: Option<String>,
        warnings: Vec<String>,
    },
    Updated {
        datastore_file: PathBuf,
        from_version: u32,
        to_version: u32,
        switched_from: Option<DatastoreLibrary>,
        warnings: Vec<String>,
    },
    UpToDate {
        datastore_file: PathBuf,
        version: u32,
    },
    Diff {
        datastore_file: PathBuf,
        from_version: u32,
        to_version: u32,
        unified_diff: String,
        locally_modified: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedPackageRequire {
    service: &'static str,
    folder: &'static str,
    name: String,
    installed_on_disk: bool,
    manifest_declared: bool,
}

const LUAU_KEYWORDS: &[&str] = &[
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in", "local",
    "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
];

/// Template-local & global identifiers that `--module` must not shadow.
const RESERVED_TEMPLATE_LOCALS: &[&str] = &[
    "Players",
    "DataStoreService",
    "ReplicatedStorage",
    "ServerStorage",
    "RoGrid",
    "Store",
    "StorePromise",
    "Collection",
    "CONFIG",
    "STORE_NAME",
    "KEY_PREFIX",
    "LOAD_FAIL_MSG",
    "SESSION_END_MSG",
    "DataStore",
    "ProfileStore",
    "ProfileService",
    "Lapis",
    "DocumentService",
    "DataKeep",
    "Lyra",
    "game",
    "task",
    "type",
    "warn",
    "assert",
    "pcall",
    "tonumber",
    "require",
];

/// Reserved field names on the data module that `--state` must not overwrite.
const RESERVED_STATE_FIELDS: &[&str] = &["DEFAULTS", "CONFIG"];

fn is_valid_luau_ident(value: &str) -> bool {
    let mut chars = value.chars();
    let ok_chars = match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {
            chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        _ => false,
    };
    ok_chars && !value.is_empty() && !LUAU_KEYWORDS.contains(&value)
}

/// Validates a Luau identifier used as a generated module or state field name (blocks path traversal,
/// Luau keywords, `init` collisions, and shadowing of template-local bindings).
fn validate_ident(label: &str, value: &str) -> Result<String, Diagnostic> {
    let trimmed = value.trim();
    if !is_valid_luau_ident(trimmed) {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "invalid `{label}` identifier `{value}`; expected a valid non-keyword Luau identifier (letters, digits, underscores)"
            ),
        ));
    }
    if label == "out" && trimmed == "init" {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            "`--out init` is reserved for directory module entrypoints (`init.luau`)",
        )
        .with_help("choose a module name such as `--out DataStore`"));
    }
    if label == "module" && RESERVED_TEMPLATE_LOCALS.contains(&trimmed) {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`--module {trimmed}` conflicts with a local or global binding used in the generated DataStore template"
            ),
        )
        .with_help("choose another module name such as `--module Data` or `--module PlayerData`"));
    }
    if label == "state" && RESERVED_STATE_FIELDS.contains(&trimmed) {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`--state {trimmed}` conflicts with the reserved `{trimmed}` field on the data module"
            ),
        )
        .with_help("choose another state field name such as `--state profile` or `--state data`"));
    }
    Ok(trimmed.to_string())
}

/// Deterministic 64-bit FNV-1a hash of CRLF-normalized template body (16 lowercase hex chars).
pub fn hash_template_body(body: &str) -> String {
    let normalized = body.replace("\r\n", "\n");
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in normalized.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// Formats a complete template file with `--!strict` on line 1 and `-- @rogrid-template ...` on line 2.
pub fn format_stamped_template(
    library: DatastoreLibrary,
    version: u32,
    vars: &TemplateVars,
    body: &str,
) -> String {
    let normalized_body = body.replace("\r\n", "\n");
    let body_trimmed = normalized_body.trim_start_matches('\n');
    let body_hash = hash_template_body(body_trimmed);
    format!(
        "--!strict\n-- @rogrid-template datastore/{} v{} module={} state={} hash={}\n\n{}",
        library.slug(),
        version,
        vars.module,
        vars.state,
        body_hash,
        body_trimmed
    )
}

/// Parses `-- @rogrid-template datastore/<lib> v<N> module=<M> state=<S> hash=<H>` from line 2 (or line 1),
/// returning the stamp and the body text following the stamp header.
pub fn parse_template_stamp(source: &str) -> Option<(TemplateStamp, String)> {
    let normalized = source.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.lines().collect();
    let (stamp_idx, stamp_line) = if lines
        .get(1)
        .is_some_and(|l| l.trim_start().starts_with("-- @rogrid-template "))
    {
        (1, lines[1].trim())
    } else if lines
        .first()
        .is_some_and(|l| l.trim_start().starts_with("-- @rogrid-template "))
    {
        (0, lines[0].trim())
    } else {
        return None;
    };

    let rest = stamp_line.strip_prefix("-- @rogrid-template ")?;
    let mut tokens = rest.split_whitespace();
    let id_tok = tokens.next()?;
    let lib_slug = id_tok.strip_prefix("datastore/")?;
    let library = DatastoreLibrary::from_slug(lib_slug)?;
    let ver_tok = tokens.next()?;
    let version: u32 = ver_tok.strip_prefix('v')?.parse().ok()?;

    let mut kv: HashMap<&str, &str> = HashMap::new();
    for tok in tokens {
        if let Some((k, v)) = tok.split_once('=') {
            kv.insert(k, v);
        }
    }
    let module = kv.get("module").copied().unwrap_or("Data").to_string();
    let state = kv.get("state").copied().unwrap_or("profile").to_string();
    let hash = kv.get("hash").copied().unwrap_or("").to_string();

    // Reconstruct body after the stamp line (skipping leading blank separator lines, preserving trailing newline)
    let mut body_start = stamp_idx + 1;
    while body_start < lines.len() && lines[body_start].is_empty() {
        body_start += 1;
    }
    let mut body = lines[body_start..].join("\n");
    if normalized.ends_with('\n') && !body.is_empty() {
        body.push('\n');
    }

    Some((
        TemplateStamp {
            library,
            version,
            module,
            state,
            hash,
        },
        body,
    ))
}

/// Scans `paths.server` for stamped RoGrid datastore templates that have a newer version available.
/// Silent if files are up to date, newer than the current CLI, or have had the header removed.
pub fn collect_template_notices(project_root: &Path, config: &RoGridConfig) -> Vec<String> {
    let server_dir = project_root.join(&config.paths.server);
    if !server_dir.is_dir() {
        return Vec::new();
    }
    let mut notices = Vec::new();
    let mut paths: Vec<PathBuf> = WalkDir::new(&server_dir)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file())
        .map(|e| e.into_path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("luau"))
        .collect();
    paths.sort();

    for path in paths {
        let Ok(src) = fs::read_to_string(&path) else {
            continue;
        };
        let Some((stamp, _)) = parse_template_stamp(&src) else {
            continue;
        };
        let latest = stamp.library.latest_version();
        if stamp.version < latest {
            let rel = path
                .strip_prefix(project_root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let rel_in_server = path.strip_prefix(&server_dir).ok();
            let direct_stem = rel_in_server.and_then(|r| {
                if r.components().count() == 1 {
                    r.file_stem().and_then(|s| s.to_str())
                } else {
                    None
                }
            });
            let cmd_hint = match direct_stem {
                Some("DataStore") => {
                    format!(
                        " - run `rogrid add datastore {} --diff`",
                        stamp.library.slug()
                    )
                }
                Some(custom) => format!(
                    " - run `rogrid add datastore {} --out {custom} --diff`",
                    stamp.library.slug()
                ),
                None => String::new(),
            };
            notices.push(format!(
                "note: `{rel}` uses RoGrid template datastore/{} v{} (v{latest} available){cmd_hint}",
                stamp.library.slug(),
                stamp.version,
            ));
        }
    }
    notices
}

fn normalize_pkg_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn scan_dir_for_package(dir: &Path, target_norm: &str) -> Option<String> {
    let entries = fs::read_dir(dir).ok()?;
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let fname = entry.file_name().to_string_lossy().to_string();
        if fname.starts_with('_') || fname.starts_with('.') {
            continue;
        }
        let stem = fname
            .strip_suffix(".luau")
            .or_else(|| fname.strip_suffix(".lua"))
            .unwrap_or(&fname)
            .to_string();
        if normalize_pkg_key(&stem) == target_norm {
            names.push(stem);
        }
    }
    names.sort();
    names.into_iter().next()
}

fn extract_pkg_name_from_spec(spec: &str) -> &str {
    // Handles specs like `lm-loleris/profilestore@1.0.3` or `scope/pkg`
    let without_ver = spec.split('@').next().unwrap_or(spec);
    without_ver.rsplit('/').next().unwrap_or(without_ver)
}

fn scan_manifest_for_package(
    project_root: &Path,
    target_norm: &str,
) -> Option<(&'static str, &'static str, String)> {
    // Check wally.toml ([server-dependencies] then [dependencies])
    if let Ok(raw) = fs::read_to_string(project_root.join("wally.toml"))
        && let Ok(doc) = raw.parse::<toml::Value>()
    {
        for (section, service, folder) in [
            ("server-dependencies", "ServerStorage", "ServerPackages"),
            ("dependencies", "ReplicatedStorage", "Packages"),
        ] {
            if let Some(tbl) = doc.get(section).and_then(toml::Value::as_table) {
                for (alias, val) in tbl {
                    let val_str = val.as_str().unwrap_or("");
                    let pkg_part = extract_pkg_name_from_spec(val_str);
                    if normalize_pkg_key(alias) == target_norm
                        || normalize_pkg_key(pkg_part) == target_norm
                    {
                        return Some((service, folder, alias.clone()));
                    }
                }
            }
        }
    }
    // Check pesde.toml ([dependencies] and [peer_dependencies]; target = "roblox_server" -> ServerPackages)
    if let Ok(raw) = fs::read_to_string(project_root.join("pesde.toml"))
        && let Ok(doc) = raw.parse::<toml::Value>()
    {
        for section in ["dependencies", "peer_dependencies"] {
            if let Some(tbl) = doc.get(section).and_then(toml::Value::as_table) {
                for (alias, val) in tbl {
                    let tbl_val = val.as_table();
                    let pkg_name = tbl_val
                        .and_then(|t| t.get("name").or_else(|| t.get("wally")))
                        .and_then(toml::Value::as_str)
                        .unwrap_or("");
                    let pkg_part = extract_pkg_name_from_spec(pkg_name);
                    if normalize_pkg_key(alias) == target_norm
                        || normalize_pkg_key(pkg_part) == target_norm
                    {
                        let is_server = tbl_val
                            .and_then(|t| t.get("target"))
                            .and_then(toml::Value::as_str)
                            == Some("roblox_server");
                        let (service, folder) = if is_server {
                            ("ServerStorage", "ServerPackages")
                        } else {
                            ("ReplicatedStorage", "Packages")
                        };
                        return Some((service, folder, alias.clone()));
                    }
                }
            }
        }
    }
    None
}

fn resolve_package_require(
    project_root: &Path,
    config: &RoGridConfig,
    library: DatastoreLibrary,
) -> Option<ResolvedPackageRequire> {
    let default_name = library.default_package_name()?;
    let target_norm = normalize_pkg_key(default_name);

    let server_pkg_dir = project_root.join(config.resolved_server_packages_rel());
    if let Some(found) = scan_dir_for_package(&server_pkg_dir, &target_norm) {
        return Some(ResolvedPackageRequire {
            service: "ServerStorage",
            folder: "ServerPackages",
            name: found,
            installed_on_disk: true,
            manifest_declared: true,
        });
    }

    let shared_pkg_dir = project_root.join(config.resolved_packages_rel());
    if let Some(found) = scan_dir_for_package(&shared_pkg_dir, &target_norm) {
        return Some(ResolvedPackageRequire {
            service: "ReplicatedStorage",
            folder: "Packages",
            name: found,
            installed_on_disk: true,
            manifest_declared: true,
        });
    }

    // Match Pesde pure-Luau `luau_packages/` fallback from `adapters/packages.rs` (Pesde only, when primary dir is absent).
    if config.package_manager == PackageManagerKind::Pesde
        && config.paths.packages.is_none()
        && !shared_pkg_dir.exists()
    {
        let luau_pkg_dir = project_root.join("luau_packages");
        if let Some(found) = scan_dir_for_package(&luau_pkg_dir, &target_norm) {
            return Some(ResolvedPackageRequire {
                service: "ReplicatedStorage",
                folder: "Packages",
                name: found,
                installed_on_disk: true,
                manifest_declared: true,
            });
        }
    }

    if let Some((service, folder, alias)) = scan_manifest_for_package(project_root, &target_norm) {
        return Some(ResolvedPackageRequire {
            service,
            folder,
            name: alias,
            installed_on_disk: false,
            manifest_declared: true,
        });
    }

    // Server-only DataStore libraries default to ServerStorage.ServerPackages when not yet installed.
    Some(ResolvedPackageRequire {
        service: "ServerStorage",
        folder: "ServerPackages",
        name: default_name.to_string(),
        installed_on_disk: false,
        manifest_declared: false,
    })
}

fn resolve_existing_data_module(server_dir: &Path, module_name: &str) -> Option<PathBuf> {
    let direct = server_dir.join(format!("{module_name}.luau"));
    if direct.exists() {
        return Some(direct);
    }
    let dir_init = server_dir.join(module_name).join("init.luau");
    if dir_init.exists() {
        return Some(dir_init);
    }
    None
}

fn match_rogrid_ctor_expr(expr: &Expression, rogrid_alias: &str) -> Option<String> {
    let Expression::FunctionCall(call) = expr else {
        return None;
    };
    let Prefix::Name(prefix_tok) = call.prefix() else {
        return None;
    };
    if extract_ident(prefix_tok) != rogrid_alias {
        return None;
    }
    let mut suffixes = call.suffixes();
    let Some(Suffix::Index(Index::Dot { name, .. })) = suffixes.next() else {
        return None;
    };
    let Some(Suffix::Call(Call::AnonymousCall(_))) = suffixes.next() else {
        return None;
    };
    if suffixes.next().is_some() {
        return None;
    }
    Some(extract_ident(name))
}

fn inspect_table_fields(
    tbl: &TableConstructor,
    rogrid_alias: Option<&str>,
    state_name: &str,
    found_defaults: &mut bool,
    found_state_ctor: &mut Option<String>,
    found_state_field: &mut bool,
) {
    for field in tbl.fields() {
        if let Field::NameKey { key, value, .. } = field {
            let k = extract_ident(key);
            if k == "DEFAULTS" {
                *found_defaults = true;
            }
            if k == state_name {
                *found_state_field = true;
                if let Some(alias) = rogrid_alias
                    && let Some(ctor) = match_rogrid_ctor_expr(value, alias)
                {
                    *found_state_ctor = Some(ctor);
                }
            }
        }
    }
}

struct LoadingCallScanner<'a> {
    rogrid_alias: Option<&'a str>,
    state_name: &'a str,
    has_on_player: bool,
    has_attach_or_sync: bool,
}

impl Visitor for LoadingCallScanner<'_> {
    fn visit_function_call(&mut self, call: &FunctionCall) {
        if let Prefix::Name(prefix_tok) = call.prefix() {
            let head = extract_ident(prefix_tok);
            let suffixes: Vec<&Suffix> = call.suffixes().collect();
            if self.rogrid_alias == Some(head.as_str())
                && suffixes.len() >= 2
                && let Suffix::Index(Index::Dot { name, .. }) = suffixes[0]
                && matches!(suffixes[1], Suffix::Call(_))
                && extract_ident(name) == "onPlayer"
            {
                self.has_on_player = true;
            }
        }
        // Detect `<anything>.<state_name>.attach(...)` / `.sync(...)` or `<state_name>.attach(...)` / `.sync(...)`
        let mut names_in_chain: Vec<String> = Vec::new();
        if let Prefix::Name(prefix_tok) = call.prefix() {
            names_in_chain.push(extract_ident(prefix_tok));
        }
        for s in call.suffixes() {
            match s {
                Suffix::Index(Index::Dot { name, .. }) => names_in_chain.push(extract_ident(name)),
                Suffix::Call(Call::MethodCall(mc)) => {
                    let method = extract_ident(mc.name());
                    if (method == "attach" || method == "sync")
                        && names_in_chain.last().map(String::as_str) == Some(self.state_name)
                    {
                        self.has_attach_or_sync = true;
                    }
                }
                Suffix::Call(Call::AnonymousCall(_)) if names_in_chain.len() >= 2 => {
                    let last = names_in_chain[names_in_chain.len() - 1].as_str();
                    let prev = names_in_chain[names_in_chain.len() - 2].as_str();
                    if prev == self.state_name && (last == "attach" || last == "sync") {
                        self.has_attach_or_sync = true;
                    }
                }
                _ => {}
            }
        }
    }
}

fn validate_existing_data_module(
    data_path: &Path,
    module_name: &str,
    state_name: &str,
    library: DatastoreLibrary,
    force: bool,
) -> Result<Vec<String>, Diagnostic> {
    let src = fs::read_to_string(data_path).map_err(|e| {
        Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("failed to read `{}`: {e}", data_path.display()),
        )
    })?;

    let parsed = full_moon::parse_fallible(&src, LuaVersion::luau());
    if !parsed.errors().is_empty() {
        return Err(Diagnostic::error(
            codes::SOURCE_SYNTAX_ERROR,
            format!(
                "`{}` has Luau syntax errors; fix them before running `rogrid add datastore`",
                data_path.display()
            ),
        ));
    }
    let ast = parsed.into_ast();

    let rogrid_alias = extract_top_level_requires(&ast)
        .into_iter()
        .find(|(_, req_path, _, _)| req_path == "@rogrid")
        .map(|(local_name, _, _, _)| local_name);

    // 1. Inspect AST for player loading / attach / sync calls (ignores comments & strings completely).
    let mut warnings = Vec::new();
    let mut scanner = LoadingCallScanner {
        rogrid_alias: rogrid_alias.as_deref(),
        state_name,
        has_on_player: false,
        has_attach_or_sync: false,
    };
    scanner.visit_ast(&ast);
    if scanner.has_attach_or_sync {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`{}` already calls `{state_name}.attach(...)` or `{state_name}.sync(...)`; adding `DataStore.luau` would load each player twice and kick them",
                data_path.display()
            ),
        )
        .with_help(
            "remove the old loading block from your data module first, or pass `--module <NewName>` to scaffold a fresh state module",
        ));
    }
    if scanner.has_on_player {
        if force {
            warnings.push(format!(
                "`{}` calls `RoGrid.onPlayer(...)`; make sure it does not also load or attach `{module_name}.{state_name}`.",
                data_path.display()
            ));
        } else {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`{}` already calls `RoGrid.onPlayer(...)`; adding `DataStore.luau` may load each player twice and kick them",
                    data_path.display()
                ),
            )
            .with_help(
                "remove the old `RoGrid.onPlayer(...)` loading block from your data module, pass `--module <NewName>`, or pass `--force` if that `onPlayer` hook is unrelated to DataStores",
            ));
        }
    }

    // 2. Determine returned module table (`return M` or `return { ... }`) and inspect exported fields.
    let mut returned_ident: Option<String> = None;
    let mut returned_inline_table: Option<&TableConstructor> = None;
    if let Some(LastStmt::Return(ret)) = ast.nodes().last_stmt() {
        let returns: Vec<&Expression> = ret.returns().iter().collect();
        if returns.len() == 1 {
            match returns[0] {
                Expression::Var(Var::Name(tok)) => {
                    returned_ident = Some(extract_ident(tok));
                }
                Expression::TableConstructor(tbl) => {
                    returned_inline_table = Some(tbl);
                }
                _ => {}
            }
        }
    }

    let mut found_defaults = false;
    let mut found_state_field = false;
    let mut found_state_ctor: Option<String> = None;

    if let Some(tbl) = returned_inline_table {
        inspect_table_fields(
            tbl,
            rogrid_alias.as_deref(),
            state_name,
            &mut found_defaults,
            &mut found_state_ctor,
            &mut found_state_field,
        );
    } else if let Some(ref ret_ident) = returned_ident {
        for stmt in ast.nodes().stmts() {
            match stmt {
                Stmt::LocalAssignment(assign) => {
                    let names: Vec<_> = assign.names().iter().collect();
                    let exprs: Vec<_> = assign.expressions().iter().collect();
                    if names.len() == 1
                        && exprs.len() == 1
                        && extract_ident(names[0]) == *ret_ident
                        && let Expression::TableConstructor(tbl) = exprs[0]
                    {
                        inspect_table_fields(
                            tbl,
                            rogrid_alias.as_deref(),
                            state_name,
                            &mut found_defaults,
                            &mut found_state_ctor,
                            &mut found_state_field,
                        );
                    }
                }
                Stmt::Assignment(assign) => {
                    let vars: Vec<_> = assign.variables().iter().collect();
                    let exprs: Vec<_> = assign.expressions().iter().collect();
                    if vars.len() == 1
                        && exprs.len() == 1
                        && let Var::Expression(ve) = vars[0]
                        && let Prefix::Name(prefix_tok) = ve.prefix()
                        && extract_ident(prefix_tok) == *ret_ident
                    {
                        let suffixes: Vec<&Suffix> = ve.suffixes().collect();
                        if suffixes.len() == 1
                            && let Suffix::Index(Index::Dot { name, .. }) = suffixes[0]
                        {
                            let field = extract_ident(name);
                            if field == "DEFAULTS" {
                                found_defaults = true;
                            }
                            if field == state_name {
                                found_state_field = true;
                                if let Some(ref alias) = rogrid_alias
                                    && let Some(ctor) = match_rogrid_ctor_expr(exprs[0], alias)
                                {
                                    found_state_ctor = Some(ctor);
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    let expected_ctor = library.expected_state_ctor();
    let field_display = format!("{module_name}.{state_name}");
    if !found_state_field {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`{}` does not export `{field_display} = RoGrid.{expected_ctor}(DEFAULTS)`",
                data_path.display()
            ),
        )
        .with_help(format!(
            "export `DEFAULTS` and `{state_name} = RoGrid.{expected_ctor}(DEFAULTS)` on the returned module table, or pass `--module` / `--state`"
        )));
    }
    match found_state_ctor.as_deref() {
        Some(actual) if actual == expected_ctor => {}
        Some(actual) => {
            return Err(Diagnostic::error(
                codes::STATE_INVALID_TYPE,
                format!(
                    "`{field_display}` in `{}` uses `RoGrid.{actual}(...)`, but {} requires `RoGrid.{expected_ctor}(...)`",
                    data_path.display(),
                    library.display_name()
                ),
            )
            .with_help(format!(
                "change `{field_display}` to `RoGrid.{expected_ctor}(DEFAULTS)`"
            )));
        }
        None => {
            return Err(Diagnostic::error(
                codes::STATE_INVALID_TYPE,
                format!(
                    "`{field_display}` in `{}` must be declared with `RoGrid.{expected_ctor}(DEFAULTS)`",
                    data_path.display()
                ),
            )
            .with_help(format!(
                "assign `{field_display} = RoGrid.{expected_ctor}(DEFAULTS)`"
            )));
        }
    }

    if !found_defaults {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`{}` must export `DEFAULTS` on its returned module table so `DataStore.luau` can pass your template to {}",
                data_path.display(),
                library.display_name()
            ),
        )
        .with_help(format!(
            "export `DEFAULTS = DEFAULTS` on the returned table right above `{state_name} = RoGrid.{expected_ctor}(DEFAULTS)`"
        )));
    }

    Ok(warnings)
}

/// Runs `rogrid add datastore <library>`.
pub fn add_datastore(
    project_root: &Path,
    opts: &AddDatastoreOptions,
) -> Result<AddDatastoreOutcome, Diagnostic> {
    if opts.diff && opts.update {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            "`--diff` and `--update` cannot be combined; run `--diff` first to preview changes, then `--update` to apply them",
        ));
    }

    let config = RoGridConfig::load_from_dir(project_root)?;
    let out_name = validate_ident("out", &opts.out)?;
    let server_dir = project_root.join(&config.paths.server);
    let datastore_file = server_dir.join(format!("{out_name}.luau"));
    let datastore_dir_init = server_dir.join(&out_name).join("init.luau");
    if !datastore_file.exists() && datastore_dir_init.exists() {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`{}` already exists as a directory module; writing `{}` would create a duplicate module name",
                datastore_dir_init.display(),
                datastore_file.display()
            ),
        )
        .with_help(
            "choose a different `--out <Name>` or remove/rename the existing directory module first",
        ));
    }

    // Read existing DataStore.luau stamp if present
    let existing_raw = if datastore_file.exists() {
        Some(fs::read_to_string(&datastore_file).map_err(|e| {
            Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("failed to read `{}`: {e}", datastore_file.display()),
            )
        })?)
    } else {
        None
    };
    let existing_stamp = existing_raw.as_deref().and_then(parse_template_stamp);

    // Inherit module/state from existing stamp whenever the target file already has a stamp
    // (`--diff`, `--update`, or `--force`), unless explicitly overridden on the CLI.
    let module_name = if let Some(m) = &opts.module {
        validate_ident("module", m)?
    } else if let Some((stamp, _)) = &existing_stamp {
        validate_ident("module", &stamp.module)?
    } else {
        "Data".to_string()
    };

    let state_name = if let Some(s) = &opts.state {
        validate_ident("state", s)?
    } else if let Some((stamp, _)) = &existing_stamp {
        validate_ident("state", &stamp.state)?
    } else {
        "profile".to_string()
    };

    if out_name == module_name {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`--out {out_name}` cannot match `--module {module_name}` because `{out_name}.luau` requires `@server/{module_name}`"
            ),
        )
        .with_help("use a distinct `--out` filename such as `--out DataStore`"));
    }

    let pkg_req = resolve_package_require(project_root, &config, opts.library);
    let vars = TemplateVars {
        module: module_name.clone(),
        state: state_name.clone(),
        require_service: pkg_req.as_ref().map(|p| p.service),
        require_folder: pkg_req.as_ref().map(|p| p.folder),
        require_name: pkg_req.as_ref().map(|p| p.name.clone()),
    };

    let latest_ver = opts.library.latest_version();
    let latest_body = opts
        .library
        .render_version(latest_ver, &vars)
        .expect("latest template version must exist");
    let latest_full = format_stamped_template(opts.library, latest_ver, &vars, &latest_body);

    // --- --diff mode ---
    if opts.diff {
        let Some(existing_text) = existing_raw else {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "cannot diff `{}` because it does not exist yet; run `rogrid add datastore {}` first",
                    datastore_file.display(),
                    opts.library.slug()
                ),
            ));
        };
        let Some((stamp, existing_body)) = existing_stamp else {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`{}` does not have a `-- @rogrid-template` header, so RoGrid cannot diff template versions",
                    datastore_file.display()
                ),
            ));
        };
        if stamp.library != opts.library && !opts.force {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`{}` uses template `datastore/{}`, not `datastore/{}` (pass `--force` to compare across libraries)",
                    datastore_file.display(),
                    stamp.library.slug(),
                    opts.library.slug()
                ),
            ));
        }
        if stamp.library == opts.library && stamp.version > latest_ver {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`{}` is stamped at template v{}, which is newer than this RoGrid CLI (v{latest_ver}); upgrade RoGrid before diffing",
                    datastore_file.display(),
                    stamp.version
                ),
            ));
        }

        let current_hash = hash_template_body(&existing_body);
        let locally_modified = current_hash != stamp.hash;

        // If upgrading from an older template version that this CLI knows how to render, show a clean
        // `vOld -> vLatest` diff without mixing in the user's own edits. Otherwise diff the user's file against latest.
        let (old_label, new_label, old_text, new_text) = if stamp.library == opts.library
            && stamp.version < latest_ver
            && let Some(old_body) = stamp.library.render_version(stamp.version, &vars)
        {
            let old_full = format_stamped_template(stamp.library, stamp.version, &vars, &old_body);
            (
                format!("template v{}", stamp.version),
                format!("template v{latest_ver}"),
                old_full,
                latest_full,
            )
        } else {
            (
                datastore_file.display().to_string(),
                format!("template datastore/{} v{latest_ver}", opts.library.slug()),
                existing_text.replace("\r\n", "\n"),
                latest_full,
            )
        };

        let unified = format_unified_diff(&old_label, &new_label, &old_text, &new_text);
        return Ok(AddDatastoreOutcome::Diff {
            datastore_file,
            from_version: stamp.version,
            to_version: latest_ver,
            unified_diff: unified,
            locally_modified,
        });
    }

    // --- --update mode ---
    if opts.update {
        let Some(_existing_text) = existing_raw else {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "cannot update `{}` because it does not exist yet; run `rogrid add datastore {}` first",
                    datastore_file.display(),
                    opts.library.slug()
                ),
            ));
        };
        let Some((stamp, existing_body)) = existing_stamp else {
            if opts.force {
                ensure_no_symlink_or_escape(project_root, &datastore_file)?;
                let mut warnings = Vec::new();
                if let Some(existing_data) = resolve_existing_data_module(&server_dir, &module_name)
                {
                    warnings = validate_existing_data_module(
                        &existing_data,
                        &module_name,
                        &state_name,
                        opts.library,
                        opts.force,
                    )?;
                } else {
                    let data_file_path = server_dir.join(format!("{module_name}.luau"));
                    ensure_no_symlink_or_escape(project_root, &data_file_path)?;
                    let data_src = render_data_module(&module_name, &state_name, opts.library);
                    safe_write_file(project_root, &data_file_path, data_src.as_bytes())?;
                }
                safe_write_file(project_root, &datastore_file, latest_full.as_bytes())?;
                return Ok(AddDatastoreOutcome::Updated {
                    datastore_file,
                    from_version: 0,
                    to_version: latest_ver,
                    switched_from: None,
                    warnings,
                });
            }
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`{}` is not managed by a `-- @rogrid-template` header; refusing to overwrite (pass `--force` to replace)",
                    datastore_file.display()
                ),
            ));
        };

        let switched_from = if stamp.library != opts.library {
            if !opts.force {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "`{}` currently uses `datastore/{}`, not `datastore/{}`; pass `--force` to switch libraries (WARNING: existing Roblox DataStore saves are NOT migrated and may be overwritten or reset if you keep the same `storeName`)",
                        datastore_file.display(),
                        stamp.library.slug(),
                        opts.library.slug()
                    ),
                ));
            }
            Some(stamp.library)
        } else {
            None
        };

        if switched_from.is_none() && stamp.version > latest_ver {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`{}` is stamped at template v{}, which is newer than this RoGrid CLI (v{latest_ver}); refusing to downgrade",
                    datastore_file.display(),
                    stamp.version
                ),
            ));
        }

        let current_hash = hash_template_body(&existing_body);
        let locally_modified = current_hash != stamp.hash;
        if locally_modified && !opts.force {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`{}` has local edits; refusing to overwrite with `--update`",
                    datastore_file.display()
                ),
            )
            .with_help(format!(
                "run `rogrid add datastore {} --diff` to review changes, or pass `--update --force` to overwrite",
                opts.library.slug()
            )));
        }

        let latest_hash = hash_template_body(latest_body.trim_start_matches('\n'));
        if switched_from.is_none()
            && stamp.version == latest_ver
            && current_hash == latest_hash
            && !opts.force
        {
            return Ok(AddDatastoreOutcome::UpToDate {
                datastore_file,
                version: latest_ver,
            });
        }

        let mut warnings = Vec::new();
        if switched_from.is_some()
            && let Some(existing_data) = resolve_existing_data_module(&server_dir, &module_name)
        {
            warnings = validate_existing_data_module(
                &existing_data,
                &module_name,
                &state_name,
                opts.library,
                opts.force,
            )?;
        }

        safe_write_file(project_root, &datastore_file, latest_full.as_bytes())?;

        return Ok(AddDatastoreOutcome::Updated {
            datastore_file,
            from_version: stamp.version,
            to_version: latest_ver,
            switched_from,
            warnings,
        });
    }

    // --- Create mode ---
    if existing_raw.is_some() && !opts.force {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`{}` already exists; refusing to overwrite",
                datastore_file.display()
            ),
        )
        .with_help(format!(
            "use `rogrid add datastore {} --diff` / `--update` to update an existing template, or pass `--force` to replace",
            opts.library.slug()
        )));
    }

    // Pre-check target path safety for both files before writing either one so a symlink error never leaves a stray starter.
    ensure_no_symlink_or_escape(project_root, &datastore_file)?;
    let existing_data = resolve_existing_data_module(&server_dir, &module_name);
    let data_file_path = server_dir.join(format!("{module_name}.luau"));
    if existing_data.is_none() {
        ensure_no_symlink_or_escape(project_root, &data_file_path)?;
    }

    let mut warnings = Vec::new();
    let created_data_file = if let Some(existing_data_path) = existing_data {
        warnings = validate_existing_data_module(
            &existing_data_path,
            &module_name,
            &state_name,
            opts.library,
            opts.force,
        )?;
        None
    } else {
        let data_src = render_data_module(&module_name, &state_name, opts.library);
        safe_write_file(project_root, &data_file_path, data_src.as_bytes())?;
        Some(data_file_path)
    };

    if let Some((ref stamp, _)) = existing_stamp
        && stamp.library != opts.library
    {
        warnings.push(format!(
            "switched template from `{}` to `{}`; existing Roblox DataStore saves are NOT migrated and may be overwritten or reset if you keep the same `CONFIG.storeName`.",
            stamp.library.display_name(),
            opts.library.display_name()
        ));
    }

    safe_write_file(project_root, &datastore_file, latest_full.as_bytes())?;

    let install_hint = pkg_req.and_then(|p| {
        if p.installed_on_disk {
            None
        } else if p.manifest_declared {
            Some(format!(
                "`{}` is declared in your manifest but not installed on disk yet; run your package manager install command before launching Studio.",
                p.name
            ))
        } else {
            let out_flag = if out_name == "DataStore" {
                String::new()
            } else {
                format!(" --out {out_name}")
            };
            Some(format!(
                "`{}` was not found under `{}` or `{}` yet. Install {} into `{}.{}` (or if installed elsewhere, run `rogrid add datastore {}{out_flag} --update` after installing to refresh the require path).",
                p.name,
                config.resolved_server_packages_rel(),
                config.resolved_packages_rel(),
                opts.library.display_name(),
                p.service,
                p.folder,
                opts.library.slug(),
            ))
        }
    });

    Ok(AddDatastoreOutcome::Created {
        data_file: created_data_file,
        datastore_file,
        install_hint,
        warnings,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffOp<'a> {
    Equal(&'a str),
    Delete(&'a str),
    Insert(&'a str),
}

/// Deterministic unified diff with `@@ -a,b +c,d @@` hunks (3 lines of context, zero extra dependencies).
pub fn format_unified_diff(
    old_label: &str,
    new_label: &str,
    old_text: &str,
    new_text: &str,
) -> String {
    let a: Vec<&str> = old_text.lines().collect();
    let b: Vec<&str> = new_text.lines().collect();
    if a == b {
        return String::new();
    }

    let n = a.len();
    let m = b.len();
    let mut dp = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }

    let mut ops: Vec<DiffOp<'_>> = Vec::with_capacity(n + m);
    let mut i = 0;
    let mut j = 0;
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push(DiffOp::Equal(a[i]));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            ops.push(DiffOp::Delete(a[i]));
            i += 1;
        } else {
            ops.push(DiffOp::Insert(b[j]));
            j += 1;
        }
    }
    while i < n {
        ops.push(DiffOp::Delete(a[i]));
        i += 1;
    }
    while j < m {
        ops.push(DiffOp::Insert(b[j]));
        j += 1;
    }

    // Collect changed op ranges merged within 2 * CONTEXT lines.
    const CONTEXT: usize = 3;
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (idx, op) in ops.iter().enumerate() {
        if !matches!(op, DiffOp::Equal(_)) {
            let start = idx.saturating_sub(CONTEXT);
            let end = (idx + CONTEXT + 1).min(ops.len());
            if let Some(last) = ranges.last_mut()
                && start <= last.1
            {
                last.1 = last.1.max(end);
            } else {
                ranges.push((start, end));
            }
        }
    }

    // Precompute 1-based (old_line, new_line) cursor before each op.
    let mut old_pos = Vec::with_capacity(ops.len() + 1);
    let mut new_pos = Vec::with_capacity(ops.len() + 1);
    let (mut ol, mut nl) = (1usize, 1usize);
    for op in &ops {
        old_pos.push(ol);
        new_pos.push(nl);
        match op {
            DiffOp::Equal(_) => {
                ol += 1;
                nl += 1;
            }
            DiffOp::Delete(_) => ol += 1,
            DiffOp::Insert(_) => nl += 1,
        }
    }
    old_pos.push(ol);
    new_pos.push(nl);

    let mut out = String::new();
    out.push_str(&format!("--- {old_label}\n+++ {new_label}\n"));
    for (start, end) in ranges {
        let old_start = old_pos[start];
        let new_start = new_pos[start];
        let old_count = old_pos[end] - old_pos[start];
        let new_count = new_pos[end] - new_pos[start];
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for op in &ops[start..end] {
            match op {
                DiffOp::Equal(line) => out.push_str(&format!(" {line}\n")),
                DiffOp::Delete(line) => out.push_str(&format!("-{line}\n")),
                DiffOp::Insert(line) => out.push_str(&format!("+{line}\n")),
            }
        }
    }
    out
}

fn render_data_module(module: &str, state: &str, library: DatastoreLibrary) -> String {
    if library == DatastoreLibrary::Lyra {
        format!(
            r#"--!strict
local RoGrid = require("@rogrid")

local DEFAULTS = {{
	coins = 0,
	inventory = {{}} :: {{ string }},
}}

local {module} = {{}}

-- DataStore settings live here so `DataStore.luau` can be updated cleanly with `rogrid add datastore lyra --update`.
{module}.CONFIG = {{
	storeName = "PlayerData_v1",
	loadFailMessage = "Failed to load your saved data. Please rejoin.",
}}

{module}.DEFAULTS = DEFAULTS
{module}.{state} = RoGrid.mirrorState(DEFAULTS)

return {module}
"#
        )
    } else {
        format!(
            r#"--!strict
local RoGrid = require("@rogrid")

local DEFAULTS = {{
	coins = 0,
	inventory = {{}} :: {{ string }},
}}

local {module} = {{}}

-- DataStore settings live here so `DataStore.luau` can be updated cleanly with `rogrid add datastore {slug} --update`.
{module}.CONFIG = {{
	storeName = "PlayerData_v1",
	keyPrefix = "Player_",
	loadFailMessage = "Failed to load your saved data. Please rejoin.",
	sessionEndMessage = "Your data session ended. Please rejoin.",
}}

{module}.DEFAULTS = DEFAULTS
{module}.{state} = RoGrid.savedState(DEFAULTS)

function {module}.awardCoins(player: Player, amount: number)
	if {module}.{state}.canWrite(player) then
		{module}.{state}.update(player, function(d)
			d.coins += amount
		end)
	end
end

return {module}
"#,
            slug = library.slug()
        )
    }
}

fn format_luau_child_access(name: &str) -> String {
    if is_valid_luau_ident(name) {
        format!(".{name}")
    } else {
        let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
        format!("[\"{escaped}\"]")
    }
}

fn render_pkg_import(vars: &TemplateVars, var_name: &str) -> String {
    let service = vars.require_service.unwrap_or("ServerStorage");
    let folder = vars.require_folder.unwrap_or("ServerPackages");
    let name = vars.require_name.as_deref().unwrap_or(var_name);
    let child_access = format_luau_child_access(name);
    format!(
        "local {service} = game:GetService(\"{service}\")\nlocal {var_name} = require({service}.{folder}{child_access})"
    )
}

// =============================================================================
// Versioned DataStore Templates (v1)
// =============================================================================

fn render_profilestore_v1(vars: &TemplateVars) -> String {
    let pkg_import = render_pkg_import(vars, "ProfileStore");
    let m = &vars.module;
    let s = &vars.state;
    format!(
        r#"-- ProfileStore (v1.0.3) integration for `@server/{m}.{s}`
-- Auto-loaded by RoGrid via top-level `RoGrid.onPlayer(...)`.
local Players = game:GetService("Players")
{pkg_import}
local RoGrid = require("@rogrid")
local {m} = require("@server/{m}")

assert(type({m}.DEFAULTS) == "table", "RoGrid DataStore: `{m}.DEFAULTS` table is required")

local CONFIG = ({m} :: any).CONFIG or {{}}
local STORE_NAME: string = CONFIG.storeName or "PlayerData_v1"
local KEY_PREFIX: string = CONFIG.keyPrefix or "Player_"
local LOAD_FAIL_MSG: string = CONFIG.loadFailMessage or "Failed to load your saved data. Please rejoin."
local SESSION_END_MSG: string = CONFIG.sessionEndMessage or "Your data session ended. Please rejoin."

local Store = ProfileStore.New(STORE_NAME, {m}.DEFAULTS)
local activeProfiles: {{ [Player]: any }} = {{}}

RoGrid.onPlayer(function(player: Player)
	local okLoad, profile = pcall(function()
		return Store:StartSessionAsync(`{{KEY_PREFIX}}{{player.UserId}}`, {{
			Cancel = function()
				return player.Parent ~= Players
			end,
		}})
	end)
	if not okLoad or profile == nil then
		if not okLoad then
			warn(`[DataStore] ProfileStore load error for {{player.Name}}: {{profile}}`)
		end
		if player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	profile:AddUserId(player.UserId)
	profile:Reconcile()

	local attached = false

	profile.OnLastSave:Connect(function()
		pcall({m}.{s}.finalize, player)
	end)

	profile.OnSessionEnd:Connect(function()
		activeProfiles[player] = nil
		{m}.{s}.detach(player)
		if attached and player.Parent == Players then
			player:Kick(SESSION_END_MSG)
		end
	end)

	local ok, reason, detail = {m}.{s}.attach(player, profile.Data, {{
		commit = function(nextData)
			profile.Data = nextData
		end,
		read = function()
			return profile.Data
		end,
		alive = function()
			return profile:IsActive()
		end,
		release = function()
			profile:EndSession()
		end,
	}})
	if not ok then
		if reason ~= "player_left" then
			warn(`[DataStore] ProfileStore attach failed for {{player.Name}} ({{reason}}): {{detail}}`)
		end
		if reason ~= "player_left" and reason ~= "detached" then
			profile:EndSession()
		end
		if reason ~= "player_left" and player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	attached = true
	activeProfiles[player] = profile
end)

local DataStore = {{}}

function DataStore.getSession(player: Player): any
	return activeProfiles[player]
end

function DataStore.saveNow(player: Player)
	local profile = activeProfiles[player]
	if profile ~= nil and profile:IsActive() then
		profile:Save()
	end
end

return DataStore
"#
    )
}

fn render_profileservice_v1(vars: &TemplateVars) -> String {
    let pkg_import = render_pkg_import(vars, "ProfileService");
    let m = &vars.module;
    let s = &vars.state;
    format!(
        r#"-- ProfileService (legacy/frozen) integration for `@server/{m}.{s}`
-- Auto-loaded by RoGrid via top-level `RoGrid.onPlayer(...)`.
local Players = game:GetService("Players")
{pkg_import}
local RoGrid = require("@rogrid")
local {m} = require("@server/{m}")

assert(type({m}.DEFAULTS) == "table", "RoGrid DataStore: `{m}.DEFAULTS` table is required")

local CONFIG = ({m} :: any).CONFIG or {{}}
local STORE_NAME: string = CONFIG.storeName or "PlayerData_v1"
local KEY_PREFIX: string = CONFIG.keyPrefix or "Player_"
local LOAD_FAIL_MSG: string = CONFIG.loadFailMessage or "Failed to load your saved data. Please rejoin."
local SESSION_END_MSG: string = CONFIG.sessionEndMessage or "Your data session ended. Please rejoin."

local Store = ProfileService.GetProfileStore(STORE_NAME, {m}.DEFAULTS)
local activeProfiles: {{ [Player]: any }} = {{}}

RoGrid.onPlayer(function(player: Player)
	local okLoad, profile = pcall(function()
		return Store:LoadProfileAsync(`{{KEY_PREFIX}}{{player.UserId}}`)
	end)
	if not okLoad or profile == nil then
		if not okLoad then
			warn(`[DataStore] ProfileService load error for {{player.Name}}: {{profile}}`)
		end
		if player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	profile:AddUserId(player.UserId)
	profile:Reconcile()

	local attached = false

	profile:ListenToRelease(function()
		activeProfiles[player] = nil
		{m}.{s}.detach(player)
		if attached and player.Parent == Players then
			player:Kick(SESSION_END_MSG)
		end
	end)

	local ok, reason, detail = {m}.{s}.attach(player, profile.Data, {{
		commit = function(nextData)
			profile.Data = nextData
		end,
		read = function()
			return profile.Data
		end,
		alive = function()
			return profile:IsActive()
		end,
		release = function()
			profile:Release()
		end,
	}})
	if not ok then
		if reason ~= "player_left" then
			warn(`[DataStore] ProfileService attach failed for {{player.Name}} ({{reason}}): {{detail}}`)
		end
		if reason ~= "player_left" and reason ~= "detached" then
			profile:Release()
		end
		if reason ~= "player_left" and player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	attached = true
	activeProfiles[player] = profile
end)

local DataStore = {{}}

function DataStore.getSession(player: Player): any
	return activeProfiles[player]
end

function DataStore.saveNow(player: Player)
	local profile = activeProfiles[player]
	if profile ~= nil and profile:IsActive() then
		profile:Save()
	end
end

return DataStore
"#
    )
}

fn render_lapis_v1(vars: &TemplateVars) -> String {
    let pkg_import = render_pkg_import(vars, "Lapis");
    let m = &vars.module;
    let s = &vars.state;
    format!(
        r#"-- Lapis (v0.3.x) integration for `@server/{m}.{s}`
-- Auto-loaded by RoGrid via top-level `RoGrid.onPlayer(...)`.
local Players = game:GetService("Players")
{pkg_import}
local RoGrid = require("@rogrid")
local {m} = require("@server/{m}")

assert(type({m}.DEFAULTS) == "table", "RoGrid DataStore: `{m}.DEFAULTS` table is required")

local CONFIG = ({m} :: any).CONFIG or {{}}
local STORE_NAME: string = CONFIG.storeName or "PlayerData_v1"
local KEY_PREFIX: string = CONFIG.keyPrefix or "Player_"
local LOAD_FAIL_MSG: string = CONFIG.loadFailMessage or "Failed to load your saved data. Please rejoin."

local Collection = Lapis.createCollection(STORE_NAME, {{
	defaultData = {m}.DEFAULTS,
}})
local activeDocs: {{ [Player]: any }} = {{}}

RoGrid.onPlayer(function(player: Player)
	local okLoad, doc = Collection:load(`{{KEY_PREFIX}}{{player.UserId}}`, {{ player.UserId }}):await()
	if not okLoad or doc == nil then
		if not okLoad then
			warn(`[DataStore] Lapis load error for {{player.Name}}: {{doc}}`)
		end
		if player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	local open = true
	local closing = false
	doc:beforeClose(function()
		pcall({m}.{s}.finalize, player)
		open = false
		activeDocs[player] = nil
	end)

	local ok, reason, detail = {m}.{s}.attach(player, doc:read(), {{
		commit = function(nextData)
			doc:write(nextData)
		end,
		read = function()
			return doc:read()
		end,
		alive = function()
			return open
		end,
		release = function()
			if not open or closing then
				return
			end
			closing = true
			activeDocs[player] = nil
			local okClose, closeErr = doc:close():await()
			open = false
			closing = false
			if not okClose then
				warn(`[DataStore] Lapis close failed for {{player.Name}}: {{closeErr}}`)
			end
		end,
	}})
	if not ok then
		if reason ~= "player_left" then
			warn(`[DataStore] Lapis attach failed for {{player.Name}} ({{reason}}): {{detail}}`)
		end
		open = false
		if reason ~= "player_left" and reason ~= "detached" then
			doc:close():catch(function(err)
				warn(`[DataStore] Lapis cleanup close failed for {{player.Name}}: {{err}}`)
			end)
		end
		if reason ~= "player_left" and player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	activeDocs[player] = doc
end)

local DataStore = {{}}

function DataStore.getSession(player: Player): any
	return activeDocs[player]
end

function DataStore.saveNow(player: Player)
	local doc = activeDocs[player]
	if doc ~= nil then
		doc:save():catch(function(err)
			warn(`[DataStore] Lapis saveNow failed for {{player.Name}}: {{err}}`)
		end)
	end
end

return DataStore
"#
    )
}

fn render_documentservice_v1(vars: &TemplateVars) -> String {
    let pkg_import = render_pkg_import(vars, "DocumentService");
    let m = &vars.module;
    let s = &vars.state;
    format!(
        r#"-- DocumentService integration for `@server/{m}.{s}`
-- Auto-loaded by RoGrid via top-level `RoGrid.onPlayer(...)`.
local DataStoreService = game:GetService("DataStoreService")
local Players = game:GetService("Players")
{pkg_import}
local RoGrid = require("@rogrid")
local {m} = require("@server/{m}")

assert(type({m}.DEFAULTS) == "table", "RoGrid DataStore: `{m}.DEFAULTS` table is required")

local CONFIG = ({m} :: any).CONFIG or {{}}
local STORE_NAME: string = CONFIG.storeName or "PlayerData_v1"
local KEY_PREFIX: string = CONFIG.keyPrefix or "Player_"
local LOAD_FAIL_MSG: string = CONFIG.loadFailMessage or "Failed to load your saved data. Please rejoin."

local Store = DocumentService.DocumentStore.new({{
	dataStore = DataStoreService:GetDataStore(STORE_NAME),
	check = function(value: any)
		return type(value) == "table", "expected table"
	end,
	default = {m}.DEFAULTS,
	migrations = {{}},
	lockSessions = true,
}})
local activeDocs: {{ [Player]: any }} = {{}}

RoGrid.onPlayer(function(player: Player)
	local doc = Store:GetDocument(`{{KEY_PREFIX}}{{player.UserId}}`)
	local okOpen, openResult = pcall(function()
		return doc:Open()
	end)
	if not okOpen or not openResult or not openResult.success then
		if not okOpen then
			warn(`[DataStore] DocumentService Open error for {{player.Name}}: {{openResult}}`)
		elseif openResult then
			warn(`[DataStore] DocumentService Open failed for {{player.Name}}: {{openResult.reason}}`)
		end
		if player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	local closed = false
	local closing = false
	local disconnectHook: (() -> ())? = nil
	disconnectHook = doc:HookBefore("Close", function()
		pcall({m}.{s}.finalize, player)
	end)

	local function closeDoc()
		if closed or closing then
			return
		end
		closing = true
		activeDocs[player] = nil
		if doc:IsOpen() then
			for attempt = 1, 3 do
				local okClose, res = pcall(function()
					return doc:Close()
				end)
				if (okClose and res and res.success) or not doc:IsOpen() then
					closed = true
					break
				end
				local reasonStr = if not okClose then tostring(res) elseif res then tostring(res.reason) else "unknown"
				warn(`[DataStore] DocumentService close attempt {{attempt}} failed for {{player.Name}}: {{reasonStr}}`)
				if attempt < 3 then
					task.wait(attempt * 1.5)
				end
			end
		else
			closed = true
		end
		if closed and disconnectHook ~= nil then
			disconnectHook()
			disconnectHook = nil
		end
		closing = false
		if not closed and doc:IsOpen() then
			-- Background retry with backoff so a transient outage never strands a session lock.
			task.spawn(function()
				for attempt = 1, 5 do
					task.wait(attempt * 5)
					if closed or not doc:IsOpen() then
						break
					end
					local okRetry, res = pcall(function()
						return doc:Close()
					end)
					if (okRetry and res and res.success) or not doc:IsOpen() then
						closed = true
						if disconnectHook ~= nil then
							disconnectHook()
							disconnectHook = nil
						end
						break
					end
				end
			end)
		end
	end

	local ok, reason, detail = {m}.{s}.attach(player, doc:GetCache(), {{
		commit = function(nextData)
			doc:SetCache(nextData)
		end,
		read = function()
			return doc:GetCache()
		end,
		alive = function()
			return not closed and not closing and doc:IsOpen()
		end,
		release = closeDoc,
	}})
	if not ok then
		if reason ~= "player_left" then
			warn(`[DataStore] DocumentService attach failed for {{player.Name}} ({{reason}}): {{detail}}`)
		end
		if reason ~= "player_left" and reason ~= "detached" then
			closeDoc()
		end
		if reason ~= "player_left" and player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	activeDocs[player] = doc
end)

local DataStore = {{}}

function DataStore.getSession(player: Player): any
	return activeDocs[player]
end

function DataStore.saveNow(player: Player)
	local doc = activeDocs[player]
	if doc ~= nil and doc:IsOpen() then
		doc:Save()
	end
end

return DataStore
"#
    )
}

fn render_datakeep_v1(vars: &TemplateVars) -> String {
    let pkg_import = render_pkg_import(vars, "DataKeep");
    let m = &vars.module;
    let s = &vars.state;
    format!(
        r#"-- DataKeep (v6.x / v7.x) integration for `@server/{m}.{s}`
-- Auto-loaded by RoGrid via top-level `RoGrid.onPlayer(...)`.
local Players = game:GetService("Players")
{pkg_import}
local RoGrid = require("@rogrid")
local {m} = require("@server/{m}")

assert(type({m}.DEFAULTS) == "table", "RoGrid DataStore: `{m}.DEFAULTS` table is required")

local CONFIG = ({m} :: any).CONFIG or {{}}
local STORE_NAME: string = CONFIG.storeName or "PlayerData_v1"
local KEY_PREFIX: string = CONFIG.keyPrefix or "Player_"
local LOAD_FAIL_MSG: string = CONFIG.loadFailMessage or "Failed to load your saved data. Please rejoin."
local SESSION_END_MSG: string = CONFIG.sessionEndMessage or "Your data session ended. Please rejoin."

local StorePromise = DataKeep.GetStore(STORE_NAME, {m}.DEFAULTS)
local activeKeeps: {{ [Player]: any }} = {{}}

RoGrid.onPlayer(function(player: Player)
	local okStore, Store = StorePromise:await()
	if not okStore or Store == nil then
		if not okStore then
			warn(`[DataStore] DataKeep GetStore error for {{player.Name}}: {{Store}}`)
		end
		if player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	local okLoad, keep = Store:LoadKeep(`{{KEY_PREFIX}}{{player.UserId}}`):await()
	if not okLoad or keep == nil then
		if not okLoad then
			warn(`[DataStore] DataKeep LoadKeep error for {{player.Name}}: {{keep}}`)
		end
		if player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	keep:AddUserId(player.UserId)
	keep:Reconcile()

	local active = true
	local attached = false
	local function releaseKeepSafely()
		local okRel, res = pcall(function()
			return keep:Release()
		end)
		if not okRel then
			warn(`[DataStore] DataKeep Release error for {{player.Name}}: {{res}}`)
		elseif type(res) == "table" and type((res :: any).catch) == "function" then
			(res :: any):catch(function(err: any)
				warn(`[DataStore] DataKeep Release rejected for {{player.Name}}: {{err}}`)
			end)
		end
	end
	local function onSessionLost()
		if not active then
			return
		end
		active = false
		activeKeeps[player] = nil
		{m}.{s}.detach(player)
		if keep:IsActive() then
			releaseKeepSafely()
		end
		if attached and player.Parent == Players then
			player:Kick(SESSION_END_MSG)
		end
	end
	keep.Overwritten:Connect(onSessionLost)
	keep.Released:Connect(onSessionLost)

	local ok, reason, detail = {m}.{s}.attach(player, keep.Data, {{
		commit = function(nextData)
			keep.Data = nextData
		end,
		read = function()
			return keep.Data
		end,
		alive = function()
			return active and keep:IsActive()
		end,
		release = function()
			activeKeeps[player] = nil
			if active then
				active = false
				releaseKeepSafely()
			end
		end,
	}})
	if not ok then
		if reason ~= "player_left" then
			warn(`[DataStore] DataKeep attach failed for {{player.Name}} ({{reason}}): {{detail}}`)
		end
		active = false
		activeKeeps[player] = nil
		if reason ~= "player_left" and reason ~= "detached" then
			releaseKeepSafely()
		end
		if reason ~= "player_left" and player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	attached = true
	activeKeeps[player] = keep
end)

local DataStore = {{}}

function DataStore.getSession(player: Player): any
	return activeKeeps[player]
end

function DataStore.saveNow(player: Player)
	local keep = activeKeeps[player]
	if keep ~= nil and keep:IsActive() then
		keep:Save()
	end
end

return DataStore
"#
    )
}

fn render_lyra_v1(vars: &TemplateVars) -> String {
    let pkg_import = render_pkg_import(vars, "Lyra");
    let m = &vars.module;
    let s = &vars.state;
    format!(
        r#"-- Lyra (v0.6.x) integration for `@server/{m}.{s}` (`RoGrid.mirrorState`)
-- Auto-loaded by RoGrid via top-level `RoGrid.onPlayer(...)`.
-- Mutate player data via `DataStore.update(player, fn)`; clients still read `@net/server/{m}`.
local Players = game:GetService("Players")
{pkg_import}
local RoGrid = require("@rogrid")
local {m} = require("@server/{m}")

assert(type({m}.DEFAULTS) == "table", "RoGrid DataStore: `{m}.DEFAULTS` table is required")

local CONFIG = ({m} :: any).CONFIG or {{}}
local STORE_NAME: string = CONFIG.storeName or "PlayerData_v1"
local LOAD_FAIL_MSG: string = CONFIG.loadFailMessage or "Failed to load your saved data. Please rejoin."

local Store = Lyra.createPlayerStore({{
	name = STORE_NAME,
	template = {m}.DEFAULTS,
	schema = function(value: any)
		return type(value) == "table", "expected table"
	end,
	changedCallbacks = {{
		function(userId: string, newData: any)
			local player = Players:GetPlayerByUserId(tonumber(userId) or 0)
			if player ~= nil then
				local okSync, errSync = {m}.{s}.sync(player, newData)
				if not okSync and player.Parent == Players then
					warn(`[DataStore] Lyra sync failed for {{player.Name}}: {{errSync}}`)
				end
			end
		end,
	}},
}})

RoGrid.onPlayer(function(player: Player)
	local left = false
	local loaded = false
	RoGrid.onLeave(player, function()
		left = true
		{m}.{s}.detach(player)
		if loaded then
			Store:unloadAsync(player)
		end
	end)

	local ok, err = pcall(function()
		Store:loadAsync(player)
	end)
	if not ok then
		warn(`[DataStore] Lyra load error for {{player.Name}}: {{err}}`)
		if not left and player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end
	if left or player.Parent ~= Players then
		{m}.{s}.detach(player)
		Store:unloadAsync(player)
		return
	end
	loaded = true
end)

game:BindToClose(function()
	Store:closeAsync()
end)

local DataStore = {{}}

function DataStore.getStore(): any
	return Store
end

function DataStore.update(player: Player, mutator: (draft: any) -> boolean): any
	return Store:updateAsync(player, mutator)
end

function DataStore.saveNow(player: Player)
	Store:saveAsync(player)
end

return DataStore
"#
    )
}

fn render_raw_v1(vars: &TemplateVars) -> String {
    let m = &vars.module;
    let s = &vars.state;
    format!(
        r#"-- Raw DataStoreService integration for `@server/{m}.{s}`
-- Note: Raw DataStoreService does not implement cross-server session locking.
-- For production trading/currencies, prefer ProfileStore, Lapis, DocumentService, or Lyra.
local DataStoreService = game:GetService("DataStoreService")
local Players = game:GetService("Players")
local RoGrid = require("@rogrid")
local {m} = require("@server/{m}")

assert(type({m}.DEFAULTS) == "table", "RoGrid DataStore: `{m}.DEFAULTS` table is required")

local CONFIG = ({m} :: any).CONFIG or {{}}
local STORE_NAME: string = CONFIG.storeName or "PlayerData_v1"
local KEY_PREFIX: string = CONFIG.keyPrefix or "Player_"
local LOAD_FAIL_MSG: string = CONFIG.loadFailMessage or "Failed to load your saved data. Please rejoin."

local Store = DataStoreService:GetDataStore(STORE_NAME)
local latestByPlayer: {{ [Player]: any }} = {{}}
local aliveByPlayer: {{ [Player]: boolean }} = {{}}
local savingByUserId: {{ [number]: boolean }} = {{}}
local pendingFinalSaves: {{ [number]: number }} = {{}}

local function saveSnapshotWithRetry(userId: number, getSnapshot: () -> any)
	while savingByUserId[userId] do
		task.wait(0.05)
	end
	savingByUserId[userId] = true
	local snapshot = getSnapshot()
	if snapshot == nil then
		savingByUserId[userId] = nil
		return
	end
	for attempt = 1, 3 do
		local ok, err = pcall(function()
			Store:UpdateAsync(`{{KEY_PREFIX}}{{userId}}`, function()
				return snapshot
			end)
		end)
		if ok then
			savingByUserId[userId] = nil
			return
		end
		warn(`[DataStore] Save attempt {{attempt}} failed for {{KEY_PREFIX}}{{userId}}: {{err}}`)
		task.wait(attempt * 1.5)
	end
	savingByUserId[userId] = nil
end

RoGrid.onPlayer(function(player: Player)
	while savingByUserId[player.UserId] or (pendingFinalSaves[player.UserId] or 0) > 0 do
		task.wait(0.05)
	end

	local okLoad, raw = pcall(function()
		return Store:GetAsync(`{{KEY_PREFIX}}{{player.UserId}}`)
	end)
	if not okLoad then
		warn(`[DataStore] GetAsync failed for {{player.Name}}: {{raw}}`)
		if player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	local alive = true
	local initialData = if type(raw) == "table" then raw else {m}.DEFAULTS

	local ok, reason, detail = {m}.{s}.attach(player, initialData, {{
		commit = function(nextData)
			latestByPlayer[player] = nextData
		end,
		read = function()
			return latestByPlayer[player]
		end,
		alive = function()
			return alive
		end,
		release = function()
			if not alive then
				return
			end
			alive = false
			aliveByPlayer[player] = nil
			local finalSnap = latestByPlayer[player]
			latestByPlayer[player] = nil
			if finalSnap ~= nil then
				local userId = player.UserId
				pendingFinalSaves[userId] = (pendingFinalSaves[userId] or 0) + 1
				saveSnapshotWithRetry(userId, function()
					return finalSnap
				end)
				local remaining = (pendingFinalSaves[userId] or 1) - 1
				pendingFinalSaves[userId] = if remaining > 0 then remaining else nil
			end
		end,
	}})
	if not ok then
		if reason ~= "player_left" then
			warn(`[DataStore] Raw DataStore attach failed for {{player.Name}} ({{reason}}): {{detail}}`)
		end
		alive = false
		aliveByPlayer[player] = nil
		latestByPlayer[player] = nil
		if reason ~= "player_left" and player.Parent == Players then
			player:Kick(LOAD_FAIL_MSG)
		end
		return
	end

	aliveByPlayer[player] = true

	-- Exit via `alive` instead of `task.cancel` so leaving during an autosave never leaks `savingByUserId`.
	task.spawn(function()
		while alive do
			task.wait(60)
			if not alive then
				break
			end
			saveSnapshotWithRetry(player.UserId, function()
				if not alive then
					return nil
				end
				return latestByPlayer[player]
			end)
		end
	end)
end)

local DataStore = {{}}

function DataStore.getSession(player: Player): any
	return latestByPlayer[player]
end

function DataStore.saveNow(player: Player)
	if not aliveByPlayer[player] then
		return
	end
	saveSnapshotWithRetry(player.UserId, function()
		if not aliveByPlayer[player] then
			return nil
		end
		return latestByPlayer[player]
	end)
end

return DataStore
"#
    )
}
