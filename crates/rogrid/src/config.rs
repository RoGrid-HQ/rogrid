use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util;

pub const DEFAULT_MAX_PACKET_BYTES: usize = 65_536;
pub const MIN_MAX_PACKET_BYTES: usize = 1_024;
pub const MAX_MAX_PACKET_BYTES: usize = 1_048_576;
pub const DEFAULT_MAX_BATCH_MESSAGES: usize = 256;
pub const MIN_MAX_BATCH_MESSAGES: usize = 16;
pub const MAX_MAX_BATCH_MESSAGES: usize = 4_096;
pub const DEFAULT_MAX_WORLD_NODES: usize = 25_000;
pub const MIN_MAX_WORLD_NODES: usize = 100;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct RoGridConfig {
    pub project: ProjectConfig,
    pub paths: PathsConfig,
    pub network: NetworkConfig,
    pub world: WorldConfig,
    pub sync: SyncBackendKind,
    pub package_manager: PackageManagerKind,
    /// Optional Rojo tree escape hatch merged into `.rogrid/default.project.json` under `tree`.
    #[serde(default)]
    pub tree: Option<toml::Value>,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize, Serialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum WireEncoding {
    /// Automatically picks `buffer` or `standard` per endpoint at compile time.
    #[default]
    Auto,
    /// Uses standard Roblox RemoteEvent serialization for all endpoints.
    Standard,
    /// Forces compact binary buffer codecs for all endpoints.
    Buffer,
}

impl WireEncoding {
    pub fn as_str(self) -> &'static str {
        match self {
            WireEncoding::Auto => "auto",
            WireEncoding::Standard => "standard",
            WireEncoding::Buffer => "buffer",
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize, Serialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum BatchMode {
    /// Automatically frame-batches reliable events and requests on Heartbeat (disabled under `wire = "standard"`).
    #[default]
    Auto,
    /// Disables reliable frame-batching and sends every endpoint immediately on its own RemoteEvent.
    Off,
}

impl BatchMode {
    pub fn as_str(self) -> &'static str {
        match self {
            BatchMode::Auto => "auto",
            BatchMode::Off => "off",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct NetworkConfig {
    pub wire: WireEncoding,
    pub batch: BatchMode,
    pub max_packet_bytes: usize,
    pub max_batch_messages: usize,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            wire: WireEncoding::default(),
            batch: BatchMode::default(),
            max_packet_bytes: DEFAULT_MAX_PACKET_BYTES,
            max_batch_messages: DEFAULT_MAX_BATCH_MESSAGES,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct WorldConfig {
    /// Maximum instances accepted from live Studio world sync before truncating/rejecting.
    pub max_nodes: usize,
    /// Optional override for top-level DataModel services synced into `.rogrid/sourcemap.json`.
    pub services: Option<Vec<String>>,
}

impl Default for WorldConfig {
    fn default() -> Self {
        Self {
            max_nodes: DEFAULT_MAX_WORLD_NODES,
            services: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ProjectConfig {
    pub name: String,
    pub out: Option<String>,
    /// Optional path to a Studio-authored `.rbxl` or `.rbxlx` place file for world sourcemap & tag sync.
    pub place: Option<String>,
    /// Additional CollectionService tag names created purely at runtime.
    pub extra_tags: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct PathsConfig {
    pub server: String,
    pub client: String,
    pub shared: String,
    /// Optional `ReplicatedFirst` early-client realm directory (active whenever it contains `.luau` files).
    pub first: String,
    /// Optional override for shared packages folder (defaults based on `package_manager`).
    pub packages: Option<String>,
    /// Optional override for server-only packages folder (defaults based on `package_manager`).
    pub server_packages: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum SyncBackendKind {
    #[default]
    Rojo,
    Argon,
    Studio,
}

impl SyncBackendKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SyncBackendKind::Rojo => "rojo",
            SyncBackendKind::Argon => "argon",
            SyncBackendKind::Studio => "studio",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum PackageManagerKind {
    #[default]
    None,
    Wally,
    Pesde,
}

impl PackageManagerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PackageManagerKind::None => "none",
            PackageManagerKind::Wally => "wally",
            PackageManagerKind::Pesde => "pesde",
        }
    }
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            name: "rogrid-game".to_string(),
            out: None,
            place: None,
            extra_tags: Vec::new(),
        }
    }
}

impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            server: "src/server".to_string(),
            client: "src/client".to_string(),
            shared: "src/shared".to_string(),
            first: "src/first".to_string(),
            packages: None,
            server_packages: None,
        }
    }
}

impl RoGridConfig {
    pub fn load_from_dir(project_root: &Path) -> Result<Self, Diagnostic> {
        let config_path = project_root.join("rogrid.toml");
        if !config_path.exists() {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("missing `rogrid.toml` in {}", project_root.display()),
            )
            .with_help("run `rogrid init` or create a `rogrid.toml` file in your project root"));
        }

        let raw = fs::read_to_string(&config_path).map_err(|e| {
            Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("failed to read `rogrid.toml`: {e}"),
            )
            .with_file(config_path.clone())
        })?;

        let cfg: RoGridConfig = toml::from_str(&raw).map_err(|e| {
            Diagnostic::error(codes::CONFIG_INVALID, format!("invalid `rogrid.toml`: {e}"))
                .with_file(config_path.clone())
        })?;

        validate_project_name(&cfg.project.name, &config_path)?;

        // Validate all configured paths stay strictly inside `project_root` (no absolute paths or `..`)
        validate_relative_project_path(
            project_root,
            &cfg.paths.server,
            "paths.server",
            &config_path,
        )?;
        validate_relative_project_path(
            project_root,
            &cfg.paths.client,
            "paths.client",
            &config_path,
        )?;
        validate_relative_project_path(
            project_root,
            &cfg.paths.shared,
            "paths.shared",
            &config_path,
        )?;
        validate_relative_project_path(
            project_root,
            &cfg.paths.first,
            "paths.first",
            &config_path,
        )?;
        if let Some(pkg) = &cfg.paths.packages {
            validate_relative_project_path(project_root, pkg, "paths.packages", &config_path)?;
        }
        if let Some(spkg) = &cfg.paths.server_packages {
            validate_relative_project_path(
                project_root,
                spkg,
                "paths.server_packages",
                &config_path,
            )?;
        }
        if let Some(out) = &cfg.project.out {
            validate_relative_project_path(project_root, out, "project.out", &config_path)?;
        }
        if let Some(place) = &cfg.project.place {
            validate_relative_project_path(project_root, place, "project.place", &config_path)?;
        }
        if let Some(tree) = &cfg.tree {
            validate_tree_paths(project_root, tree, "tree", &config_path)?;
        }

        // Enforce strictly disjoint realm, package, and RoGrid-managed directories
        validate_disjoint_realms(project_root, &cfg, &config_path)?;
        validate_tree_security(project_root, &cfg, &config_path)?;

        // Validate network & world settings
        if cfg.network.max_packet_bytes < MIN_MAX_PACKET_BYTES
            || cfg.network.max_packet_bytes > MAX_MAX_PACKET_BYTES
        {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`network.max_packet_bytes` ({}) must be between {MIN_MAX_PACKET_BYTES} and {MAX_MAX_PACKET_BYTES}",
                    cfg.network.max_packet_bytes
                ),
            )
            .with_file(config_path.clone()));
        }
        if cfg.network.max_batch_messages < MIN_MAX_BATCH_MESSAGES
            || cfg.network.max_batch_messages > MAX_MAX_BATCH_MESSAGES
        {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`network.max_batch_messages` ({}) must be between {MIN_MAX_BATCH_MESSAGES} and {MAX_MAX_BATCH_MESSAGES}",
                    cfg.network.max_batch_messages
                ),
            )
            .with_file(config_path.clone()));
        }
        if cfg.world.max_nodes < MIN_MAX_WORLD_NODES {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "`world.max_nodes` ({}) must be at least {MIN_MAX_WORLD_NODES}",
                    cfg.world.max_nodes
                ),
            )
            .with_file(config_path.clone()));
        }
        if let Some(services) = &cfg.world.services {
            for svc in services {
                if svc.trim().is_empty() {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        "`world.services` entries must be non-empty Roblox service names"
                            .to_string(),
                    )
                    .with_file(config_path.clone()));
                }
            }
        }

        Ok(cfg)
    }

    /// Relative path to optional `ReplicatedFirst` early-client realm (`src/first` by default).
    pub fn resolved_first_rel(&self) -> &str {
        &self.paths.first
    }

    /// Returns true when the configured `first` realm directory exists and contains `.luau` files.
    pub fn is_first_realm_active(&self, project_root: &Path) -> bool {
        let dir = project_root.join(&self.paths.first);
        dir.is_dir() && !fs_util::collect_luau_files(&dir).is_empty()
    }

    /// Relative path to shared packages directory (used for `@packages/*`).
    pub fn resolved_packages_rel(&self) -> String {
        if let Some(explicit) = &self.paths.packages {
            return explicit.clone();
        }
        match self.package_manager {
            PackageManagerKind::Pesde => "roblox_packages".to_string(),
            PackageManagerKind::Wally | PackageManagerKind::None => "Packages".to_string(),
        }
    }

    /// Relative path to server-only packages directory (used for `@serverpackages/*`).
    pub fn resolved_server_packages_rel(&self) -> String {
        if let Some(explicit) = &self.paths.server_packages {
            return explicit.clone();
        }
        match self.package_manager {
            PackageManagerKind::Pesde => "roblox_server_packages".to_string(),
            PackageManagerKind::Wally | PackageManagerKind::None => "ServerPackages".to_string(),
        }
    }

    pub fn output_rbxl_path(&self, project_root: &Path) -> PathBuf {
        let filename = self
            .project
            .out
            .clone()
            .unwrap_or_else(|| format!("{}.rbxl", self.project.name));
        project_root.join(filename)
    }

    pub fn place_path(&self, project_root: &Path) -> Option<PathBuf> {
        self.project
            .place
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|rel| project_root.join(rel))
    }

    /// Returns normalized project-relative paths for all non-optional `[tree]` `$path` entries.
    pub fn non_optional_tree_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(tree) = &self.tree {
            collect_tree_paths(tree, "tree", false, &mut out);
        }
        out.into_iter().map(|(_, p)| p).collect()
    }

    /// Returns normalized project-relative paths for all `[tree]` `$path` entries (including optional paths).
    pub fn all_tree_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(tree) = &self.tree {
            collect_tree_paths(tree, "tree", true, &mut out);
        }
        out.into_iter().map(|(_, p)| p).collect()
    }

    /// Verifies that every non-optional `[tree]` `$path` target exists on disk.
    /// Kept separate from `load_from_dir` so `rogrid dev` still retains valid config
    /// (and watches for the missing directory/file to be created).
    pub fn validate_tree_targets_exist(&self, project_root: &Path) -> Vec<Diagnostic> {
        let mut entries = Vec::new();
        if let Some(tree) = &self.tree {
            collect_tree_paths(tree, "tree", false, &mut entries);
        }
        let config_path = project_root.join("rogrid.toml");
        let mut diags = Vec::new();
        for (key_path, normalized) in entries {
            if !project_root.join(&normalized).exists() {
                diags.push(
                    Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!("`{key_path}` (`{normalized}`) does not exist on disk"),
                    )
                    .with_file(config_path.clone())
                    .with_help(format!(
                        "create `{normalized}` or mark it optional with `\"$path\" = {{ optional = \"{normalized}\" }}`"
                    )),
                );
            }
        }
        diags
    }
}

fn collect_tree_paths(
    val: &toml::Value,
    key_path: &str,
    include_optional: bool,
    out: &mut Vec<(String, String)>,
) {
    match val {
        toml::Value::Table(map) => {
            for (k, v) in map {
                let child_key = format!("{key_path}.{k}");
                if k == "$path" {
                    match v {
                        toml::Value::String(raw) => {
                            let normalized = raw.trim().replace('\\', "/");
                            if !normalized.is_empty() {
                                out.push((child_key, normalized));
                            }
                        }
                        toml::Value::Table(obj) if include_optional => {
                            if let Some(raw) = obj.get("optional").and_then(toml::Value::as_str) {
                                let normalized = raw.trim().replace('\\', "/");
                                if !normalized.is_empty() {
                                    out.push((child_key, normalized));
                                }
                            }
                        }
                        _ => {}
                    }
                } else {
                    collect_tree_paths(v, &child_key, include_optional, out);
                }
            }
        }
        toml::Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child_key = format!("{key_path}[{idx}]");
                collect_tree_paths(item, &child_key, include_optional, out);
            }
        }
        _ => {}
    }
}

fn validate_project_name(name: &str, config_path: &Path) -> Result<(), Diagnostic> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            "`project.name` in `rogrid.toml` must be between 1 and 128 characters",
        )
        .with_file(config_path.to_path_buf()));
    }
    if trimmed == "."
        || trimmed == ".."
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c == '\0' || c.is_control())
    {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "invalid `project.name` `{trimmed}`: must not contain path separators, `..`, or control characters"
            ),
        )
        .with_file(config_path.to_path_buf()));
    }
    Ok(())
}

fn validate_relative_project_path(
    project_root: &Path,
    raw: &str,
    field: &str,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c == '\0' || c.is_control()) {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("`{field}` in `rogrid.toml` must be a valid non-empty relative path"),
        )
        .with_file(config_path.to_path_buf()));
    }

    // Reject absolute paths (POSIX or Windows drive/UNC prefixes) and `..` traversal
    if trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || (trimmed.len() >= 2
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':')
    {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("`{field}` (`{trimmed}`) must be a relative path inside the project root"),
        )
        .with_file(config_path.to_path_buf()));
    }

    // Normalize backslashes to POSIX `/` BEFORE path-component validation so validation and
    // emitted Rojo JSON always inspect the exact same path (blocking `x\..\..\outside` on Unix).
    let normalized = trimmed.replace('\\', "/");
    let rel_path = Path::new(&normalized);
    if rel_path.is_absolute() {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("`{field}` (`{trimmed}`) must be a relative path inside the project root"),
        )
        .with_file(config_path.to_path_buf()));
    }

    for comp in rel_path.components() {
        match comp {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "`{field}` (`{trimmed}`) must not traverse outside the project root (`..` or root prefixes are disallowed)"
                    ),
                )
                .with_file(config_path.to_path_buf()));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }

    // Verify canonical/symlink containment inside `project_root`
    fs_util::ensure_no_symlink_or_escape(project_root, &project_root.join(rel_path)).map_err(
        |mut d| {
            d.file = Some(Box::new(config_path.to_path_buf()));
            d
        },
    )?;

    Ok(())
}

fn validate_tree_paths(
    project_root: &Path,
    val: &toml::Value,
    key_path: &str,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    match val {
        toml::Value::Table(map) => {
            for (k, v) in map {
                let child_key = format!("{key_path}.{k}");
                if k == "$path" {
                    validate_tree_path_value(project_root, v, &child_key, config_path)?;
                } else {
                    validate_tree_paths(project_root, v, &child_key, config_path)?;
                }
            }
        }
        toml::Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let child_key = format!("{key_path}[{idx}]");
                validate_tree_paths(project_root, item, &child_key, config_path)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_tree_path_value(
    project_root: &Path,
    val: &toml::Value,
    key_path: &str,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    match val {
        toml::Value::String(path_str) => {
            validate_relative_project_path(project_root, path_str, key_path, config_path)
        }
        toml::Value::Table(obj) => {
            if obj.is_empty() {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!("`{key_path}` object must specify an `optional` path string"),
                )
                .with_file(config_path.to_path_buf()));
            }
            for (sub_k, sub_v) in obj {
                if sub_k != "optional" {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "unsupported key `{sub_k}` inside `{key_path}` (only `optional` is allowed)"
                        ),
                    )
                    .with_file(config_path.to_path_buf()));
                }
                let Some(path_str) = sub_v.as_str() else {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!("`{key_path}.optional` must be a relative path string"),
                    )
                    .with_file(config_path.to_path_buf()));
                };
                validate_relative_project_path(
                    project_root,
                    path_str,
                    &format!("{key_path}.optional"),
                    config_path,
                )?;
            }
            Ok(())
        }
        _ => Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("`{key_path}` must be a relative path string or `{{ optional = \"...\" }}`"),
        )
        .with_file(config_path.to_path_buf())),
    }
}

fn normalize_overlap_path(project_root: &Path, rel: &str) -> String {
    let joined = project_root.join(rel);
    let resolved = if joined.exists() {
        fs_util::canonicalize_clean(&joined)
    } else {
        fs_util::normalize_lexical(&fs_util::canonicalize_clean(project_root).join(rel))
    };
    let p = fs_util::to_posix(&resolved);
    let trimmed = p.trim_end_matches('/');
    #[cfg(windows)]
    {
        trimmed.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

fn paths_overlap(path_a: &str, path_b: &str) -> bool {
    path_a == path_b
        || path_a.starts_with(&format!("{path_b}/"))
        || path_b.starts_with(&format!("{path_a}/"))
}

fn validate_disjoint_realms(
    project_root: &Path,
    cfg: &RoGridConfig,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    let paths = &cfg.paths;
    let realms = [
        (
            "paths.server",
            normalize_overlap_path(project_root, &paths.server),
        ),
        (
            "paths.client",
            normalize_overlap_path(project_root, &paths.client),
        ),
        (
            "paths.shared",
            normalize_overlap_path(project_root, &paths.shared),
        ),
        (
            "paths.first",
            normalize_overlap_path(project_root, &paths.first),
        ),
    ];

    for i in 0..realms.len() {
        for j in (i + 1)..realms.len() {
            let (name_a, path_a) = &realms[i];
            let (name_b, path_b) = &realms[j];
            if paths_overlap(path_a, path_b) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "realm directories `{name_a}` and `{name_b}` overlap; realm paths must be strictly disjoint"
                    ),
                )
                .with_file(config_path.to_path_buf())
                .with_help("configure separate sibling folders such as `src/server`, `src/client`, `src/shared`, and `src/first`"));
            }
        }
    }

    // Realm directories must never overlap packages, server packages, `.rogrid`, or `ejected`
    // (otherwise server packages or compiled server output could be replicated to clients or loop `rogrid dev`).
    let packages_rel = cfg.resolved_packages_rel();
    let server_packages_rel = cfg.resolved_server_packages_rel();
    let reserved = [
        (
            "packages directory",
            normalize_overlap_path(project_root, &packages_rel),
        ),
        (
            "server packages directory",
            normalize_overlap_path(project_root, &server_packages_rel),
        ),
        ("`.rogrid`", normalize_overlap_path(project_root, ".rogrid")),
        ("`ejected`", normalize_overlap_path(project_root, "ejected")),
    ];
    for (realm_name, realm_path) in &realms {
        for (res_label, res_path) in &reserved {
            if paths_overlap(realm_path, res_path) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!("`{realm_name}` overlaps {res_label}; realm paths must stay disjoint from packages and generated output"),
                )
                .with_file(config_path.to_path_buf())
                .with_help("keep realm directories under `src/` separate from package folders and `.rogrid/`"));
            }
        }
    }

    Ok(())
}

/// Validates `[tree]` against managed `ReplicatedFirst` nodes and prevents server-only
/// directories (`paths.server`, `ServerPackages`, `.rogrid`) from being mapped into
/// client-replicated Roblox services.
fn validate_tree_security(
    project_root: &Path,
    cfg: &RoGridConfig,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    let Some(toml::Value::Table(tree_map)) = &cfg.tree else {
        return Ok(());
    };
    let first_active = cfg.is_first_realm_active(project_root);
    let first_rel = cfg.resolved_first_rel();
    let first_norm = normalize_overlap_path(project_root, first_rel);

    if first_active {
        if let Some(toml::Value::Table(rf_map)) = tree_map.get("ReplicatedFirst") {
            if rf_map.contains_key("$path") {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "`[tree.ReplicatedFirst]` sets `$path` while the compiled `first` realm (`{first_rel}`) is active"
                    ),
                )
                .with_file(config_path.to_path_buf())
                .with_help(format!(
                    "remove `[tree.ReplicatedFirst] \"$path\" = ...` from `rogrid.toml` (RoGrid compiles `{first_rel}` into `ReplicatedFirst` automatically; put non-script assets under named children like `[tree.ReplicatedFirst.LoadingGui]`)"
                )));
            }
            for reserved_child in ["First", "RoGrid", "RoGridFirst"] {
                if rf_map.contains_key(reserved_child) {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "`[tree.ReplicatedFirst.{reserved_child}]` conflicts with RoGrid's managed `ReplicatedFirst` container"
                        ),
                    )
                    .with_file(config_path.to_path_buf())
                    .with_help(
                        "rename the `[tree.ReplicatedFirst.<Asset>]` child so it does not collide with `First`, `RoGrid`, or `RoGridFirst`",
                    ));
                }
            }
        }

        for tree_rel in cfg.all_tree_paths() {
            let tree_norm = normalize_overlap_path(project_root, &tree_rel);
            if paths_overlap(&first_norm, &tree_norm) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "`[tree]` path `{tree_rel}` overlaps active `first` realm `{first_rel}`"
                    ),
                )
                .with_file(config_path.to_path_buf())
                .with_help(format!(
                    "remove the overlapping `[tree]` entry or move non-script assets outside `{first_rel}`"
                )));
            }
        }
    }

    // Never allow `[tree]` entries under replicated (non-server-only) services to map
    // `paths.server`, server packages, or `.rogrid` onto clients.
    let server_norm = normalize_overlap_path(project_root, &cfg.paths.server);
    let spkg_rel = cfg.resolved_server_packages_rel();
    let spkg_norm = normalize_overlap_path(project_root, &spkg_rel);
    let rogrid_norm = normalize_overlap_path(project_root, ".rogrid");

    for (service_name, service_val) in tree_map {
        if matches!(
            service_name.as_str(),
            "ServerScriptService" | "ServerStorage"
        ) {
            continue;
        }
        let mut service_paths = Vec::new();
        collect_tree_paths(
            service_val,
            &format!("tree.{service_name}"),
            true,
            &mut service_paths,
        );
        for (key_path, rel_path) in service_paths {
            let tree_norm = normalize_overlap_path(project_root, &rel_path);
            for (secret_label, secret_norm) in [
                ("server realm", &server_norm),
                ("server packages", &spkg_norm),
                ("`.rogrid`", &rogrid_norm),
            ] {
                if paths_overlap(&tree_norm, secret_norm) {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "`{key_path}` (`{rel_path}`) maps {secret_label} into client-replicated service `{service_name}`"
                        ),
                    )
                    .with_file(config_path.to_path_buf())
                    .with_help(
                        "keep server source, server packages, and `.rogrid/` out of client-replicated `[tree]` entries",
                    ));
                }
            }
        }
    }

    Ok(())
}
