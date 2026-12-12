use std::collections::{BTreeMap, BTreeSet};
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
/// Largest exact integer representable in Luau's IEEE-754 `number` (`2^53 - 1`).
pub const MAX_SAFE_LUAU_INT: u64 = 9_007_199_254_740_991;

/// Luau reserved keywords and RoGrid/Windows reserved identifiers banned as place or group IDs.
const RESERVED_SCOPE_IDS: &[&str] = &[
    // Luau keywords
    "and",
    "break",
    "do",
    "else",
    "elseif",
    "end",
    "false",
    "for",
    "function",
    "if",
    "in",
    "local",
    "nil",
    "not",
    "or",
    "repeat",
    "return",
    "then",
    "true",
    "until",
    "while",
    "continue",
    "export",
    "type",
    // RoGrid / Roblox / filesystem reserved names
    "default",
    "self",
    "server",
    "client",
    "shared",
    "first",
    "places",
    "groups",
    "net",
    "rogrid",
    "packages",
    "serverpackages",
    "init",
    "main",
    "runtime",
    "modules",
    "inspector",
    "rogridboot",
    // Windows reserved device names
    "con",
    "prn",
    "aux",
    "nul",
    "com1",
    "com2",
    "com3",
    "com4",
    "com5",
    "com6",
    "com7",
    "com8",
    "com9",
    "lpt1",
    "lpt2",
    "lpt3",
    "lpt4",
    "lpt5",
    "lpt6",
    "lpt7",
    "lpt8",
    "lpt9",
];

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoGridConfig {
    pub project: ProjectConfig,
    pub paths: PathsConfig,
    pub network: NetworkConfig,
    pub world: WorldConfig,
    /// Optional Rojo tree escape hatch merged into the generated `.project.json` under `tree`.
    #[serde(default)]
    pub tree: Option<toml::Value>,
    /// Optional shared code groups (`src/groups/<id>/{shared,server,client,first}`).
    #[serde(default)]
    pub groups: BTreeMap<String, GroupConfig>,
    /// Optional multi-place definitions (`[places.<id>]`). Omit for single-place projects.
    #[serde(default)]
    pub places: BTreeMap<String, PlaceConfig>,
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
#[serde(default, deny_unknown_fields)]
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
#[serde(default, deny_unknown_fields)]
pub struct WorldConfig {
    /// Optional read-only path to a Studio-authored `.rbxl`, `.rbxlx`, or `.rbx` world snapshot
    /// for single-place projects (used for `sourcemap.json` & `WorldTag` extraction; never written).
    pub file: Option<String>,
    /// Additional CollectionService tag names created purely at runtime (applied across all places).
    pub extra_tags: Vec<String>,
    /// Maximum instances accepted from live Studio world sync before truncating/rejecting.
    pub max_nodes: usize,
    /// Optional override for top-level DataModel services synced into `.rogrid/sourcemap.json`.
    pub services: Option<Vec<String>>,
}

impl Default for WorldConfig {
    fn default() -> Self {
        Self {
            file: None,
            extra_tags: Vec::new(),
            max_nodes: DEFAULT_MAX_WORLD_NODES,
            services: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectConfig {
    pub name: String,
    pub sync: SyncBackendKind,
    pub package_manager: PackageManagerKind,
    /// Optional build output path for single-place projects (default: `dist/<name>.rbxl`).
    pub out: Option<String>,
    /// Optional Roblox PlaceId for single-place projects (enables Rojo `servePlaceIds` / Argon `placeIds`).
    pub place_id: Option<u64>,
    /// Optional explicit allowlist of PlaceIds for `rogrid dev` on single-place projects (overrides `place_id`).
    pub serve_place_ids: Option<Vec<u64>>,
    /// Optional default place ID for `rogrid dev` when `[places]` has 2+ places.
    pub default_place: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct GroupConfig {
    /// Optional additional runtime CollectionService tags for places using this group.
    pub extra_tags: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlaceConfig {
    /// Optional primary Roblox PlaceId (populates `Place.ids.<id>`, Companion guard, and default `servePlaceIds`).
    pub place_id: Option<u64>,
    /// Optional explicit allowlist of PlaceIds for `rogrid dev` (never merged with `place_id` so staging-only sync stays safe).
    pub serve_place_ids: Option<Vec<u64>>,
    /// Optional read-only Studio world snapshot (`.rbxl`, `.rbxlx`, `.rbx`, `.rbxm`, `.rbxmx`). Never written by RoGrid.
    pub world: Option<String>,
    /// Optional build output path (default: `dist/<id>.rbxl`). Supports `.rbxl`, `.rbxlx`, and `.rbx`.
    pub out: Option<String>,
    /// Optional list of `[groups.<name>]` scopes compiled into this place.
    pub groups: Vec<String>,
    /// Optional place-specific runtime CollectionService tags.
    pub extra_tags: Vec<String>,
    /// Optional default Rojo/Argon live sync port for this place.
    pub sync_port: Option<u16>,
    /// Optional default Studio Companion plugin port for this place.
    pub plugin_port: Option<u16>,
    /// Optional per-place Rojo tree overlay deep-merged on top of global `[tree]`.
    #[serde(default)]
    pub tree: Option<toml::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PathsConfig {
    pub server: String,
    pub client: String,
    pub shared: String,
    /// Optional `ReplicatedFirst` early-client realm directory (active whenever it contains `.luau` files).
    pub first: String,
    /// Optional shared group scopes directory (`src/groups/<group>/{shared,server,client,first}`).
    pub groups: String,
    /// Optional place-specific scopes directory (`src/places/<place>/{shared,server,client,first}`).
    pub places: String,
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
            sync: SyncBackendKind::default(),
            package_manager: PackageManagerKind::default(),
            out: None,
            place_id: None,
            serve_place_ids: None,
            default_place: None,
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
            groups: "src/groups".to_string(),
            places: "src/places".to_string(),
            packages: None,
            server_packages: None,
        }
    }
}

/// Normalized, fully resolved build/dev target for one place (or the implicit single-place target).
#[derive(Debug, Clone)]
pub struct ResolvedPlaceConfig {
    /// Place key in multi-place mode, or `project.name` in single-place mode.
    pub id: String,
    pub is_multi_place: bool,
    pub place_id: Option<u64>,
    /// Effective dev sync allowlist (`place_id` combined with any extra `serve_place_ids`).
    pub serve_place_ids: Option<Vec<u64>>,
    /// Sibling places' PlaceIds automatically added to Rojo's `blockedPlaceIds`.
    pub blocked_place_ids: Vec<u64>,
    /// Optional read-only world snapshot path relative to `project_root`.
    pub world_rel: Option<String>,
    /// Resolved output artifact path relative to `project_root` (default `dist/<id>.rbxl`).
    pub out_rel: String,
    /// Attached `[groups.<g>]` names in declaration order.
    pub groups: Vec<String>,
    /// Merged runtime extra tags (`[world]` + attached `[groups]` + `[places.<id>]`).
    pub extra_tags: Vec<String>,
    pub sync_port: Option<u16>,
    pub plugin_port: Option<u16>,
    /// Deep-merged `[tree]` + `[places.<id>.tree]`.
    pub tree: Option<toml::Value>,
}

impl ResolvedPlaceConfig {
    pub fn world_path(&self, project_root: &Path) -> Option<PathBuf> {
        self.world_rel.as_deref().map(|rel| project_root.join(rel))
    }

    pub fn out_path(&self, project_root: &Path) -> PathBuf {
        project_root.join(&self.out_rel)
    }

    /// Dev compiled output directory (always under `.rogrid/out/**` so `.vscode/settings.json` ignores it).
    pub fn dev_out_dir(&self, project_root: &Path) -> PathBuf {
        if self.is_multi_place {
            project_root.join(".rogrid").join("out").join(&self.id)
        } else {
            project_root.join(".rogrid").join("out")
        }
    }

    /// Release compiled output directory (isolated from dev).
    pub fn release_out_dir(&self, project_root: &Path) -> PathBuf {
        if self.is_multi_place {
            project_root
                .join(".rogrid")
                .join("release-out")
                .join(&self.id)
        } else {
            project_root.join(".rogrid").join("release-out")
        }
    }

    /// Dev `.project.json` path.
    pub fn dev_project_json_path(&self, project_root: &Path) -> PathBuf {
        if self.is_multi_place {
            project_root
                .join(".rogrid")
                .join("places")
                .join(&self.id)
                .join("dev.project.json")
        } else {
            project_root.join(".rogrid").join("default.project.json")
        }
    }

    /// Release `.project.json` path.
    pub fn release_project_json_path(&self, project_root: &Path) -> PathBuf {
        if self.is_multi_place {
            project_root
                .join(".rogrid")
                .join("places")
                .join(&self.id)
                .join("release.project.json")
        } else {
            project_root.join(".rogrid").join("release.project.json")
        }
    }

    /// Per-place exact sourcemap path (CI / `luau-lsp analyze`).
    pub fn place_sourcemap_path(&self, project_root: &Path) -> PathBuf {
        if self.is_multi_place {
            project_root
                .join(".rogrid")
                .join("places")
                .join(&self.id)
                .join("sourcemap.json")
        } else {
            project_root.join(".rogrid").join("sourcemap.json")
        }
    }

    /// Companion lockfile path for `rogrid dev` and `rogrid inspect`.
    pub fn companion_lock_path(&self, project_root: &Path) -> PathBuf {
        if self.is_multi_place {
            project_root
                .join(".rogrid")
                .join("places")
                .join(&self.id)
                .join("companion.json")
        } else {
            project_root.join(".rogrid").join("companion.json")
        }
    }

    /// Persisted per-place world snapshot cache (survives across `check` / `dev` invocations).
    pub fn world_cache_path(&self, project_root: &Path) -> PathBuf {
        let key = if self.is_multi_place {
            self.id.as_str()
        } else {
            "default"
        };
        project_root
            .join(".rogrid")
            .join("worlds")
            .join(format!("{key}.json"))
    }

    /// Relative path prefix from `dev.project.json` / `release.project.json` back to `project_root`.
    pub fn project_json_parent_prefix(&self) -> &'static str {
        if self.is_multi_place {
            "../../../"
        } else {
            "../"
        }
    }

    /// Relative path from `dev.project.json` to `dev_out_dir`.
    pub fn dev_out_rel_from_project_json(&self) -> String {
        if self.is_multi_place {
            format!("../../out/{}", self.id)
        } else {
            "out".to_string()
        }
    }

    /// Relative path from `release.project.json` to `release_out_dir`.
    pub fn release_out_rel_from_project_json(&self) -> String {
        if self.is_multi_place {
            format!("../../release-out/{}", self.id)
        } else {
            "release-out".to_string()
        }
    }

    /// Effective `servePlaceIds` / `placeIds` list, optionally appending `0` when `--allow-local` is set.
    pub fn effective_serve_place_ids(&self, allow_local: bool) -> Option<Vec<u64>> {
        let mut ids = self.serve_place_ids.clone()?;
        if allow_local && !ids.contains(&0) {
            ids.push(0);
        }
        Some(ids)
    }

    /// Normalized project-relative paths for all `[tree]` `$path` entries active for this place.
    pub fn all_tree_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(tree) = &self.tree {
            collect_tree_paths(tree, "tree", true, &mut out);
        }
        out.into_iter().map(|(_, p)| p).collect()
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

        // Check if `[places]` was explicitly present in raw TOML as an empty table (`[places]`).
        if let Ok(toml::Value::Table(root_tbl)) = toml::from_str::<toml::Value>(&raw)
            && let Some(toml::Value::Table(places_tbl)) = root_tbl.get("places")
            && places_tbl.is_empty()
        {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                "`[places]` in `rogrid.toml` cannot be empty",
            )
            .with_file(config_path.clone())
            .with_help("remove `[places]` for a single-place project, or define at least one `[places.<id>]` entry"));
        }

        // Validate all configured paths stay strictly inside `project_root` (no absolute paths or `..`)
        for (val, field) in [
            (&cfg.paths.server, "paths.server"),
            (&cfg.paths.client, "paths.client"),
            (&cfg.paths.shared, "paths.shared"),
            (&cfg.paths.first, "paths.first"),
            (&cfg.paths.groups, "paths.groups"),
            (&cfg.paths.places, "paths.places"),
        ] {
            validate_relative_project_path(project_root, val, field, &config_path)?;
        }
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
            validate_build_output_extension(out, "project.out", &config_path)?;
        }
        if let Some(world_file) = &cfg.world.file {
            validate_relative_project_path(project_root, world_file, "world.file", &config_path)?;
            validate_world_file_extension(world_file, "world.file", &config_path)?;
        }
        if let Some(pid) = cfg.project.place_id {
            validate_place_id_value(pid, "project.place_id", false, &config_path)?;
        }
        if let Some(sids) = &cfg.project.serve_place_ids {
            validate_serve_place_ids(sids, "project.serve_place_ids", &config_path)?;
        }
        if let Some(tree) = &cfg.tree {
            validate_tree_paths(project_root, tree, "tree", &config_path)?;
        }

        // Validate multi-place / single-place exclusivity, groups, and places
        validate_places_and_groups(project_root, &cfg, &config_path)?;

        // Enforce strictly disjoint realm, package, and RoGrid-managed directories
        validate_disjoint_realms(project_root, &cfg, &config_path)?;

        // Enforce `[tree]` & `[places.<id>.tree]` security and merge compatibility
        validate_tree_security(project_root, &cfg, &config_path)?;

        // Enforce world vs output path disjointness across all places
        validate_world_and_output_disjointness(project_root, &cfg, &config_path)?;

        // Validate orphan directories under `src/places/` and `src/groups/`
        validate_no_orphan_scope_dirs(project_root, &cfg, &config_path)?;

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

    pub fn is_multi_place(&self) -> bool {
        !self.places.is_empty()
    }

    pub fn sync_backend(&self) -> SyncBackendKind {
        self.project.sync
    }

    pub fn package_manager(&self) -> PackageManagerKind {
        self.project.package_manager
    }

    /// Relative path to optional `ReplicatedFirst` early-client realm (`src/first` by default).
    pub fn resolved_first_rel(&self) -> &str {
        &self.paths.first
    }

    /// Returns true when the global `first` realm directory exists and contains `.luau` files.
    pub fn is_first_realm_active(&self, project_root: &Path) -> bool {
        let dir = project_root.join(&self.paths.first);
        dir.is_dir() && !fs_util::collect_luau_files(&dir).is_empty()
    }

    /// Returns true when ANY scope (global, any group, or any place) has `.luau` files in `first/`.
    pub fn any_scope_has_first_files(&self, project_root: &Path) -> bool {
        if self.is_first_realm_active(project_root) {
            return true;
        }
        for group_id in self.groups.keys() {
            let dir = project_root
                .join(&self.paths.groups)
                .join(group_id)
                .join("first");
            if dir.is_dir() && !fs_util::collect_luau_files(&dir).is_empty() {
                return true;
            }
        }
        for place_id in self.places.keys() {
            let dir = project_root
                .join(&self.paths.places)
                .join(place_id)
                .join("first");
            if dir.is_dir() && !fs_util::collect_luau_files(&dir).is_empty() {
                return true;
            }
        }
        false
    }

    /// Relative path to shared packages directory (used for `@packages/*`).
    pub fn resolved_packages_rel(&self) -> String {
        if let Some(explicit) = &self.paths.packages {
            return explicit.clone();
        }
        match self.project.package_manager {
            PackageManagerKind::Pesde => "roblox_packages".to_string(),
            PackageManagerKind::Wally | PackageManagerKind::None => "Packages".to_string(),
        }
    }

    /// Relative path to server-only packages directory (used for `@serverpackages/*`).
    pub fn resolved_server_packages_rel(&self) -> String {
        if let Some(explicit) = &self.paths.server_packages {
            return explicit.clone();
        }
        match self.project.package_manager {
            PackageManagerKind::Pesde => "roblox_server_packages".to_string(),
            PackageManagerKind::Wally | PackageManagerKind::None => "ServerPackages".to_string(),
        }
    }

    /// Returns the resolved configs for all places (1 entry in single-place mode, N in multi-place mode).
    pub fn resolved_places(&self) -> Vec<ResolvedPlaceConfig> {
        self.resolved_places_inner()
    }

    pub fn all_resolved_places(&self) -> Vec<ResolvedPlaceConfig> {
        self.resolved_places_inner()
    }

    pub fn default_or_single_place(&self) -> Result<ResolvedPlaceConfig, Diagnostic> {
        Ok(self.default_editor_place())
    }

    pub fn resolve_place(
        &self,
        requested: Option<&str>,
        project_root: &Path,
    ) -> Result<ResolvedPlaceConfig, Diagnostic> {
        self.resolve_target_place(requested, true, project_root)
    }

    fn merge_serve_place_ids(place_id: Option<u64>, extra: Option<&[u64]>) -> Option<Vec<u64>> {
        let mut combined = Vec::new();
        if let Some(pid) = place_id {
            combined.push(pid);
        }
        if let Some(ids) = extra {
            for &id in ids {
                if !combined.contains(&id) {
                    combined.push(id);
                }
            }
        }
        if combined.is_empty() {
            None
        } else {
            Some(combined)
        }
    }

    fn resolved_places_inner(&self) -> Vec<ResolvedPlaceConfig> {
        if !self.is_multi_place() {
            let out_rel = self
                .project
                .out
                .clone()
                .unwrap_or_else(|| format!("dist/{}.rbxl", self.project.name));
            let serve_place_ids = Self::merge_serve_place_ids(
                self.project.place_id,
                self.project.serve_place_ids.as_deref(),
            );
            return vec![ResolvedPlaceConfig {
                id: self.project.name.clone(),
                is_multi_place: false,
                place_id: self.project.place_id,
                serve_place_ids,
                blocked_place_ids: Vec::new(),
                world_rel: self
                    .world
                    .file
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string),
                out_rel,
                groups: Vec::new(),
                extra_tags: self.world.extra_tags.clone(),
                sync_port: None,
                plugin_port: None,
                tree: self.tree.clone(),
            }];
        }

        self.places
            .iter()
            .map(|(id, pcfg)| self.build_resolved_place(id, pcfg))
            .collect()
    }

    fn build_resolved_place(&self, id: &str, pcfg: &PlaceConfig) -> ResolvedPlaceConfig {
        let out_rel = pcfg
            .out
            .clone()
            .unwrap_or_else(|| format!("dist/{id}.rbxl"));
        let serve_place_ids =
            Self::merge_serve_place_ids(pcfg.place_id, pcfg.serve_place_ids.as_deref());

        // Block all sibling places' configured `place_id` values not present in this place's allowlist.
        let mut blocked = BTreeSet::new();
        for (other_id, other_cfg) in &self.places {
            if other_id == id {
                continue;
            }
            if let Some(other_pid) = other_cfg.place_id {
                let allowed_here = serve_place_ids
                    .as_ref()
                    .is_some_and(|list| list.contains(&other_pid));
                if !allowed_here {
                    blocked.insert(other_pid);
                }
            }
        }

        let mut tags = BTreeSet::new();
        for t in &self.world.extra_tags {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                tags.insert(trimmed.to_string());
            }
        }
        for group_name in &pcfg.groups {
            if let Some(gcfg) = self.groups.get(group_name) {
                for t in &gcfg.extra_tags {
                    let trimmed = t.trim();
                    if !trimmed.is_empty() {
                        tags.insert(trimmed.to_string());
                    }
                }
            }
        }
        for t in &pcfg.extra_tags {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                tags.insert(trimmed.to_string());
            }
        }

        let merged_tree = match (&self.tree, &pcfg.tree) {
            (None, None) => None,
            (Some(base), None) => Some(base.clone()),
            (None, Some(overlay)) => Some(overlay.clone()),
            (Some(base), Some(overlay)) => {
                let mut merged = base.clone();
                let _ = deep_merge_toml_values(&mut merged, overlay, "tree");
                Some(merged)
            }
        };

        ResolvedPlaceConfig {
            id: id.to_string(),
            is_multi_place: true,
            place_id: pcfg.place_id,
            serve_place_ids,
            blocked_place_ids: blocked.into_iter().collect(),
            world_rel: pcfg
                .world
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string),
            out_rel,
            groups: pcfg.groups.clone(),
            extra_tags: tags.into_iter().collect(),
            sync_port: pcfg.sync_port,
            plugin_port: pcfg.plugin_port,
            tree: merged_tree,
        }
    }

    /// Resolves a single target place for interactive commands (`dev`, `inspect`) or explicit `--place`.
    /// Never silently guesses alphabetically when 2+ places exist and `default_place` is unset.
    pub fn resolve_target_place(
        &self,
        requested: Option<&str>,
        allow_default: bool,
        project_root: &Path,
    ) -> Result<ResolvedPlaceConfig, Diagnostic> {
        let config_path = project_root.join("rogrid.toml");
        if !self.is_multi_place() {
            if let Some(req) = requested {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "`--place {req}` was passed, but `rogrid.toml` defines no `[places.*]` entries"
                    ),
                )
                .with_file(config_path)
                .with_help("omit `--place` for single-place projects, or add `[places.<id>]` to `rogrid.toml`"));
            }
            return Ok(self.resolved_places().into_iter().next().unwrap());
        }

        let available = self.places.keys().cloned().collect::<Vec<_>>().join(", ");

        let target_id = if let Some(req) = requested {
            if !self.places.contains_key(req) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!("unknown place `{req}` (available places: {available})"),
                )
                .with_file(config_path)
                .with_help(format!("pass one of: {available}")));
            }
            req.to_string()
        } else if self.places.len() == 1 {
            self.places.keys().next().unwrap().clone()
        } else if allow_default {
            if let Some(def) = &self.project.default_place {
                def.clone()
            } else {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "this project defines multiple places ({available}); specify one with `--place <id>`"
                    ),
                )
                .with_file(config_path)
                .with_help("pass `--place <id>` or set `default_place = \"...\"` under `[project]` in `rogrid.toml`"));
            }
        } else {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("specify a place with `--place <id>` (available places: {available})"),
            )
            .with_file(config_path));
        };

        let pcfg = self.places.get(&target_id).unwrap();
        Ok(self.build_resolved_place(&target_id, pcfg))
    }

    /// Resolves the preferred editor-focus place for root `.rogrid/sourcemap.json` `Workspace` nodes.
    pub fn default_editor_place(&self) -> ResolvedPlaceConfig {
        if !self.is_multi_place() {
            return self.resolved_places().into_iter().next().unwrap();
        }
        if let Some(def) = &self.project.default_place
            && let Some(pcfg) = self.places.get(def)
        {
            return self.build_resolved_place(def, pcfg);
        }
        let (first_id, first_cfg) = self.places.iter().next().unwrap();
        self.build_resolved_place(first_id, first_cfg)
    }

    /// Returns all known `place_id -> place_name` mappings across the project.
    pub fn known_place_ids(&self) -> BTreeMap<u64, String> {
        let mut map = BTreeMap::new();
        for p in self.resolved_places() {
            if let Some(pid) = p.place_id {
                map.insert(pid, p.id);
            }
        }
        map
    }

    /// Returns the union of all static `extra_tags` across `[world]`, `[groups.*]`, and `[places.*]`.
    pub fn all_extra_tags(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for t in &self.world.extra_tags {
            let trimmed = t.trim();
            if !trimmed.is_empty() {
                set.insert(trimmed.to_string());
            }
        }
        for g in self.groups.values() {
            for t in &g.extra_tags {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    set.insert(trimmed.to_string());
                }
            }
        }
        for p in self.places.values() {
            for t in &p.extra_tags {
                let trimmed = t.trim();
                if !trimmed.is_empty() {
                    set.insert(trimmed.to_string());
                }
            }
        }
        set.into_iter().collect()
    }

    pub fn output_rbxl_path(&self, project_root: &Path) -> PathBuf {
        self.default_editor_place().out_path(project_root)
    }

    pub fn place_path(&self, project_root: &Path) -> Option<PathBuf> {
        self.default_editor_place().world_path(project_root)
    }

    /// Returns normalized project-relative paths for all non-optional `[tree]` `$path` entries across all places.
    pub fn non_optional_tree_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(tree) = &self.tree {
            collect_tree_paths(tree, "tree", false, &mut out);
        }
        for (id, p) in &self.places {
            if let Some(tree) = &p.tree {
                collect_tree_paths(tree, &format!("places.{id}.tree"), false, &mut out);
            }
        }
        out.into_iter().map(|(_, p)| p).collect()
    }

    /// Returns normalized project-relative paths for all `[tree]` `$path` entries (including optional paths).
    pub fn all_tree_paths(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(tree) = &self.tree {
            collect_tree_paths(tree, "tree", true, &mut out);
        }
        for (id, p) in &self.places {
            if let Some(tree) = &p.tree {
                collect_tree_paths(tree, &format!("places.{id}.tree"), true, &mut out);
            }
        }
        out.into_iter().map(|(_, p)| p).collect()
    }

    /// Verifies that every non-optional `[tree]` / `[places.<id>.tree]` `$path` target exists on disk.
    pub fn validate_tree_targets_exist(&self, project_root: &Path) -> Vec<Diagnostic> {
        let mut entries = Vec::new();
        if let Some(tree) = &self.tree {
            collect_tree_paths(tree, "tree", false, &mut entries);
        }
        for (id, p) in &self.places {
            if let Some(tree) = &p.tree {
                collect_tree_paths(tree, &format!("places.{id}.tree"), false, &mut entries);
            }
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

    /// Validates that a CLI `-o` / `--output` path is safe, stays within `project_root`, has a valid
    /// extension, and does not overlap any configured `world` snapshot or source/managed directory.
    pub fn validate_cli_output_path(
        &self,
        project_root: &Path,
        raw_output: &Path,
    ) -> Result<PathBuf, Diagnostic> {
        let config_path = project_root.join("rogrid.toml");
        let rel = if raw_output.is_absolute() {
            let root_canon = fs_util::canonicalize_clean(project_root);
            let out_norm = fs_util::normalize_lexical(raw_output);
            out_norm
                .strip_prefix(&root_canon)
                .or_else(|_| out_norm.strip_prefix(project_root))
                .map(Path::to_path_buf)
                .map_err(|_| {
                    Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "build output `{}` must stay inside the project root",
                            raw_output.display()
                        ),
                    )
                    .with_file(config_path.clone())
                })?
        } else {
            raw_output.to_path_buf()
        };

        let rel_str = fs_util::to_posix(&rel);
        validate_relative_project_path(project_root, &rel_str, "--output", &config_path)?;
        validate_build_output_extension(&rel_str, "--output", &config_path)?;

        let out_norm = normalize_overlap_path_ci(project_root, &rel_str);
        check_output_against_protected_paths(
            project_root,
            self,
            "--output",
            &rel_str,
            &out_norm,
            &config_path,
        )?;
        Ok(project_root.join(rel))
    }
}

pub fn validate_scope_id(id: &str, kind: &str, config_path: &Path) -> Result<(), Diagnostic> {
    if id.is_empty() || id.len() > 64 {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("{kind} `{id}` must be between 1 and 64 characters"),
        )
        .with_file(config_path.to_path_buf()));
    }
    let bytes = id.as_bytes();
    let valid_chars = bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_');
    if !valid_chars {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "invalid {kind} `{id}`: must match `^[a-z][a-z0-9_]*$` (lowercase letters, digits, underscores; starting with a letter)"
            ),
        )
        .with_file(config_path.to_path_buf())
        .with_help("use a valid lowercase Luau identifier such as `lobby`, `shallows`, or `deep_trench`"));
    }
    if RESERVED_SCOPE_IDS.contains(&id) {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("{kind} `{id}` is a reserved name"),
        )
        .with_file(config_path.to_path_buf())
        .with_help(
            "pick a different identifier that does not collide with Luau keywords or RoGrid realms",
        ));
    }
    Ok(())
}

fn validate_place_id_value(
    pid: u64,
    field: &str,
    allow_zero: bool,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    if !allow_zero && pid == 0 {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("`{field}` cannot be `0` (omit `{field}` for unpublished local places, or pass `--allow-local` to `rogrid dev`)"),
        )
        .with_file(config_path.to_path_buf()));
    }
    if pid > MAX_SAFE_LUAU_INT {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("`{field}` ({pid}) exceeds Luau's exact integer limit ({MAX_SAFE_LUAU_INT})"),
        )
        .with_file(config_path.to_path_buf()));
    }
    Ok(())
}

fn validate_serve_place_ids(
    ids: &[u64],
    field: &str,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    for &id in ids {
        validate_place_id_value(id, field, true, config_path)?;
    }
    Ok(())
}

fn validate_world_file_extension(
    raw: &str,
    field: &str,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    let ext = Path::new(raw)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(ext.as_str(), "rbxl" | "rbxlx" | "rbx" | "rbxm" | "rbxmx") {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`{field}` (`{raw}`) has unsupported extension `.{ext}` (expected `.rbxl`, `.rbxlx`, `.rbx`, `.rbxm`, or `.rbxmx`)"
            ),
        )
        .with_file(config_path.to_path_buf()));
    }
    Ok(())
}

fn validate_build_output_extension(
    raw: &str,
    field: &str,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    let ext = Path::new(raw)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(ext.as_str(), "rbxl" | "rbxlx" | "rbx") {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`{field}` (`{raw}`) has unsupported build output extension `.{ext}` (expected `.rbxl`, `.rbxlx`, or `.rbx`)"
            ),
        )
        .with_file(config_path.to_path_buf()));
    }
    Ok(())
}

fn validate_places_and_groups(
    project_root: &Path,
    cfg: &RoGridConfig,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    if !cfg.is_multi_place() {
        if !cfg.groups.is_empty() {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                "`[groups]` requires at least one `[places.<id>]` entry in `rogrid.toml`",
            )
            .with_file(config_path.to_path_buf()));
        }
        if cfg.project.default_place.is_some() {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                "`project.default_place` is only valid when `[places.<id>]` is configured",
            )
            .with_file(config_path.to_path_buf()));
        }
        return Ok(());
    }

    // Multi-place mode forbids single-place top-level fields so there is zero ambiguity.
    for (present, field) in [
        (cfg.project.out.is_some(), "project.out"),
        (cfg.project.place_id.is_some(), "project.place_id"),
        (
            cfg.project.serve_place_ids.is_some(),
            "project.serve_place_ids",
        ),
        (cfg.world.file.is_some(), "world.file"),
    ] {
        if present {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("`{field}` cannot be set when `[places.*]` is configured"),
            )
            .with_file(config_path.to_path_buf())
            .with_help("configure per-place `out`, `place_id`, `serve_place_ids`, and `world` under `[places.<id>]`"));
        }
    }

    // Validate group IDs
    for group_id in cfg.groups.keys() {
        validate_scope_id(group_id, "group ID", config_path)?;
    }

    // Validate places
    let mut seen_place_ids: BTreeMap<u64, String> = BTreeMap::new();
    for (place_id, pcfg) in &cfg.places {
        validate_scope_id(place_id, "place ID", config_path)?;
        if cfg.groups.contains_key(place_id) {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("`{place_id}` cannot be declared as both a `[places.*]` entry and a `[groups.*]` entry"),
            )
            .with_file(config_path.to_path_buf()));
        }

        if let Some(pid) = pcfg.place_id {
            validate_place_id_value(
                pid,
                &format!("places.{place_id}.place_id"),
                false,
                config_path,
            )?;
            if let Some(prev) = seen_place_ids.insert(pid, place_id.clone()) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "duplicate `place_id` `{pid}` shared by `[places.{prev}]` and `[places.{place_id}]`"
                    ),
                )
                .with_file(config_path.to_path_buf())
                .with_help("each place in `[places.*]` must have a unique Roblox PlaceId"));
            }
        }
        if let Some(sids) = &pcfg.serve_place_ids {
            validate_serve_place_ids(
                sids,
                &format!("places.{place_id}.serve_place_ids"),
                config_path,
            )?;
        }
        if let Some(world) = &pcfg.world {
            let field = format!("places.{place_id}.world");
            validate_relative_project_path(project_root, world, &field, config_path)?;
            validate_world_file_extension(world, &field, config_path)?;
        }
        if let Some(out) = &pcfg.out {
            let field = format!("places.{place_id}.out");
            validate_relative_project_path(project_root, out, &field, config_path)?;
            validate_build_output_extension(out, &field, config_path)?;
        }
        if pcfg.sync_port == Some(0) {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("`places.{place_id}.sync_port` cannot be `0`"),
            )
            .with_file(config_path.to_path_buf()));
        }
        if pcfg.plugin_port == Some(0) {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("`places.{place_id}.plugin_port` cannot be `0`"),
            )
            .with_file(config_path.to_path_buf()));
        }

        let mut seen_groups = BTreeSet::new();
        for g in &pcfg.groups {
            if !cfg.groups.contains_key(g) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!("`places.{place_id}.groups` references undeclared group `{g}`"),
                )
                .with_file(config_path.to_path_buf())
                .with_help(format!(
                    "declare `[groups.{g}]` in `rogrid.toml` or fix the typo"
                )));
            }
            if !seen_groups.insert(g.as_str()) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!("`places.{place_id}.groups` lists duplicate group `{g}`"),
                )
                .with_file(config_path.to_path_buf()));
            }
        }

        if let Some(tree) = &pcfg.tree {
            validate_tree_paths(
                project_root,
                tree,
                &format!("places.{place_id}.tree"),
                config_path,
            )?;
            if let Some(root_tree) = &cfg.tree {
                let mut test_merge = root_tree.clone();
                if let Err(msg) = deep_merge_toml_values(
                    &mut test_merge,
                    tree,
                    &format!("places.{place_id}.tree"),
                ) {
                    return Err(Diagnostic::error(codes::CONFIG_INVALID, msg)
                        .with_file(config_path.to_path_buf()));
                }
            }
        }
    }

    if let Some(def) = &cfg.project.default_place
        && !cfg.places.contains_key(def)
    {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!("`project.default_place` (`{def}`) does not match any `[places.<id>]` entry"),
        )
        .with_file(config_path.to_path_buf()));
    }

    Ok(())
}

fn validate_world_and_output_disjointness(
    project_root: &Path,
    cfg: &RoGridConfig,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    let resolved = cfg.resolved_places();
    let mut seen_outs: BTreeMap<String, String> = BTreeMap::new();

    for p in &resolved {
        let out_field = if p.is_multi_place {
            format!("places.{}.out", p.id)
        } else {
            "project.out".to_string()
        };
        let out_norm = normalize_overlap_path_ci(project_root, &p.out_rel);
        if let Some(prev) = seen_outs.insert(out_norm.clone(), p.id.clone()) {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!(
                    "places `{prev}` and `{}` resolve to the same build output path `{}`",
                    p.id, p.out_rel
                ),
            )
            .with_file(config_path.to_path_buf())
            .with_help("each place must build to a distinct output file path"));
        }
        check_output_against_protected_paths(
            project_root,
            cfg,
            &out_field,
            &p.out_rel,
            &out_norm,
            config_path,
        )?;
    }

    Ok(())
}

fn check_output_against_protected_paths(
    project_root: &Path,
    cfg: &RoGridConfig,
    out_field: &str,
    out_rel: &str,
    out_norm: &str,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    for p in cfg.resolved_places() {
        if let Some(world_rel) = &p.world_rel {
            let world_norm = normalize_overlap_path_ci(project_root, world_rel);
            if paths_overlap(out_norm, &world_norm) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "`{out_field}` (`{out_rel}`) overlaps read-only Studio world file `{world_rel}`"
                    ),
                )
                .with_file(config_path.to_path_buf())
                .with_help("build artifacts must never overwrite Studio-authored world files; output into `dist/` instead"));
            }
        }
    }

    let packages_rel = cfg.resolved_packages_rel();
    let server_packages_rel = cfg.resolved_server_packages_rel();
    let protected = [
        ("`paths.server`", &cfg.paths.server),
        ("`paths.client`", &cfg.paths.client),
        ("`paths.shared`", &cfg.paths.shared),
        ("`paths.first`", &cfg.paths.first),
        ("`paths.groups`", &cfg.paths.groups),
        ("`paths.places`", &cfg.paths.places),
        ("packages directory", &packages_rel),
        ("server packages directory", &server_packages_rel),
    ];
    for (label, rel) in protected {
        let prot_norm = normalize_overlap_path_ci(project_root, rel);
        if paths_overlap(out_norm, &prot_norm) {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("`{out_field}` (`{out_rel}`) overlaps {label} (`{rel}`)"),
            )
            .with_file(config_path.to_path_buf()));
        }
    }
    for (label, rel) in [("`.rogrid`", ".rogrid"), ("`ejected`", "ejected")] {
        let prot_norm = normalize_overlap_path_ci(project_root, rel);
        if paths_overlap(out_norm, &prot_norm) {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("`{out_field}` (`{out_rel}`) overlaps {label}"),
            )
            .with_file(config_path.to_path_buf()));
        }
    }
    for tree_rel in cfg.all_tree_paths() {
        let tree_norm = normalize_overlap_path_ci(project_root, &tree_rel);
        if paths_overlap(out_norm, &tree_norm) {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("`{out_field}` (`{out_rel}`) overlaps `[tree]` asset path `{tree_rel}`"),
            )
            .with_file(config_path.to_path_buf()));
        }
    }

    Ok(())
}

fn validate_no_orphan_scope_dirs(
    project_root: &Path,
    cfg: &RoGridConfig,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    let places_dir = project_root.join(&cfg.paths.places);
    if places_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&places_dir)
    {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if !cfg.places.contains_key(&name) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "directory `{}/{name}` has no matching `[places.{name}]` entry in `rogrid.toml`",
                        cfg.paths.places
                    ),
                )
                .with_file(config_path.to_path_buf())
                .with_help(format!(
                    "add `[places.{name}]` to `rogrid.toml`, or rename/remove `{}/{name}`",
                    cfg.paths.places
                )));
            }
        }
    }

    let groups_dir = project_root.join(&cfg.paths.groups);
    if groups_dir.is_dir()
        && let Ok(entries) = fs::read_dir(&groups_dir)
    {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            if !cfg.groups.contains_key(&name) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "directory `{}/{name}` has no matching `[groups.{name}]` entry in `rogrid.toml`",
                        cfg.paths.groups
                    ),
                )
                .with_file(config_path.to_path_buf())
                .with_help(format!(
                    "add `[groups.{name}]` to `rogrid.toml`, or rename/remove `{}/{name}`",
                    cfg.paths.groups
                )));
            }
        }
    }

    Ok(())
}

/// Deep-merges `overlay` onto `base` for `[tree]` + `[places.<id>.tree]`.
/// Rejects conflicting `$path` vs nested child tables so overlays never silently clobber each other.
pub fn deep_merge_toml_values(
    base: &mut toml::Value,
    overlay: &toml::Value,
    path: &str,
) -> Result<(), String> {
    match (base, overlay) {
        (toml::Value::Table(base_map), toml::Value::Table(overlay_map)) => {
            if (base_map.contains_key("$path") && overlay_map.keys().any(|k| !k.starts_with('$')))
                || (overlay_map.contains_key("$path")
                    && base_map.keys().any(|k| !k.starts_with('$')))
            {
                return Err(format!(
                    "`{path}` mixes `$path` with child instance definitions across `[tree]` and place overlay"
                ));
            }
            for (k, v) in overlay_map {
                let child_path = format!("{path}.{k}");
                if let Some(existing) = base_map.get_mut(k) {
                    if existing.is_table() && v.is_table() {
                        deep_merge_toml_values(existing, v, &child_path)?;
                    } else {
                        *existing = v.clone();
                    }
                } else {
                    base_map.insert(k.clone(), v.clone());
                }
            }
            Ok(())
        }
        (dst, src) => {
            *dst = src.clone();
            Ok(())
        }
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

fn normalize_overlap_path_ci(project_root: &Path, rel: &str) -> String {
    let joined = project_root.join(rel);
    let resolved = if joined.exists() {
        fs_util::canonicalize_clean(&joined)
    } else {
        fs_util::normalize_lexical(&fs_util::canonicalize_clean(project_root).join(rel))
    };
    let p = fs_util::to_posix(&resolved);
    p.trim_end_matches('/').to_ascii_lowercase()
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
            normalize_overlap_path_ci(project_root, &paths.server),
        ),
        (
            "paths.client",
            normalize_overlap_path_ci(project_root, &paths.client),
        ),
        (
            "paths.shared",
            normalize_overlap_path_ci(project_root, &paths.shared),
        ),
        (
            "paths.first",
            normalize_overlap_path_ci(project_root, &paths.first),
        ),
        (
            "paths.groups",
            normalize_overlap_path_ci(project_root, &paths.groups),
        ),
        (
            "paths.places",
            normalize_overlap_path_ci(project_root, &paths.places),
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
                        "source directories `{name_a}` and `{name_b}` overlap; realm and scope paths must be strictly disjoint"
                    ),
                )
                .with_file(config_path.to_path_buf())
                .with_help("configure separate sibling folders such as `src/server`, `src/client`, `src/shared`, `src/first`, `src/groups`, and `src/places`"));
            }
        }
    }

    let packages_rel = cfg.resolved_packages_rel();
    let server_packages_rel = cfg.resolved_server_packages_rel();
    let reserved = [
        (
            "packages directory",
            normalize_overlap_path_ci(project_root, &packages_rel),
        ),
        (
            "server packages directory",
            normalize_overlap_path_ci(project_root, &server_packages_rel),
        ),
        (
            "`.rogrid`",
            normalize_overlap_path_ci(project_root, ".rogrid"),
        ),
        (
            "`ejected`",
            normalize_overlap_path_ci(project_root, "ejected"),
        ),
        ("`dist`", normalize_overlap_path_ci(project_root, "dist")),
    ];
    for (realm_name, realm_path) in &realms {
        for (res_label, res_path) in &reserved {
            if paths_overlap(realm_path, res_path) {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!("`{realm_name}` overlaps {res_label}; source paths must stay disjoint from packages and generated output"),
                )
                .with_file(config_path.to_path_buf())
                .with_help("keep source directories under `src/` separate from package folders, `.rogrid/`, `dist/`, and `ejected/`"));
            }
        }
    }

    Ok(())
}

/// Validates `[tree]` and every merged per-place `[places.<id>.tree]` against:
/// 1. `$path` or disabling unknown-instance safety directly on root `[tree]` or RoGrid-managed service roots (or `Workspace`/`Lighting` without explicit ignore-unknowns)
/// 2. Overwriting RoGrid's managed `RoGrid` container (or `Packages`/`ServerPackages`)
/// 3. Exposing server source (`paths.server`, `paths.groups`, `paths.places`), `ServerPackages`, `.rogrid`, `ejected`, or `dist` in client-replicated services.
fn validate_tree_security(
    project_root: &Path,
    cfg: &RoGridConfig,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    let mut tree_tables: Vec<(String, toml::map::Map<String, toml::Value>)> = Vec::new();
    if cfg.is_multi_place() {
        for place in cfg.resolved_places_inner() {
            if let Some(toml::Value::Table(map)) = place.tree {
                tree_tables.push((format!("places.{}.tree", place.id), map));
            }
        }
    } else if let Some(toml::Value::Table(map)) = &cfg.tree {
        tree_tables.push(("tree".to_string(), map.clone()));
    }
    if tree_tables.is_empty() {
        return Ok(());
    }

    let first_active = cfg.any_scope_has_first_files(project_root);
    let first_rel = cfg.resolved_first_rel();
    let first_norm = normalize_overlap_path_ci(project_root, first_rel);

    let server_norm = normalize_overlap_path_ci(project_root, &cfg.paths.server);
    let groups_norm = normalize_overlap_path_ci(project_root, &cfg.paths.groups);
    let places_norm = normalize_overlap_path_ci(project_root, &cfg.paths.places);
    let spkg_rel = cfg.resolved_server_packages_rel();
    let spkg_norm = normalize_overlap_path_ci(project_root, &spkg_rel);
    let rogrid_norm = normalize_overlap_path_ci(project_root, ".rogrid");
    let ejected_norm = normalize_overlap_path_ci(project_root, "ejected");
    let dist_norm = normalize_overlap_path_ci(project_root, "dist");

    for (prefix, tree_map) in &tree_tables {
        // 0. Protect root DataModel (`[tree]`) from `$path` and disabling unknown-instance safety
        if tree_map.contains_key("$path") {
            return Err(Diagnostic::error(
                codes::CONFIG_INVALID,
                format!("`[{prefix}]` cannot set `$path` directly on the root DataModel"),
            )
            .with_file(config_path.to_path_buf())
            .with_help(format!(
                "mount a named child inside a service instead, e.g. `[{prefix}.ReplicatedStorage.Assets] \"$path\" = \"...\"`"
            )));
        }
        check_not_disabling_ignore_unknowns(tree_map, prefix, config_path)?;

        // 1. Protect RoGrid-managed service roots from `$path`, `$ignoreUnknownInstances = false`, and `RoGrid` child collisions
        for managed_svc in [
            "ReplicatedStorage",
            "ServerScriptService",
            "ReplicatedFirst",
        ] {
            if let Some(toml::Value::Table(svc_map)) = tree_map.get(managed_svc) {
                if svc_map.contains_key("$path") {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "`[{prefix}.{managed_svc}]` cannot set `$path` directly on a RoGrid-managed service root"
                        ),
                    )
                    .with_file(config_path.to_path_buf())
                    .with_help(format!(
                        "mount a named child container instead, e.g. `[{prefix}.{managed_svc}.Assets] \"$path\" = \"...\"`"
                    )));
                }
                check_not_disabling_ignore_unknowns(
                    svc_map,
                    &format!("{prefix}.{managed_svc}"),
                    config_path,
                )?;
                if svc_map.contains_key("RoGrid") {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "`[{prefix}.{managed_svc}.RoGrid]` conflicts with RoGrid's managed container"
                        ),
                    )
                    .with_file(config_path.to_path_buf())
                    .with_help("rename your custom child so it does not collide with `RoGrid`"));
                }
            }
        }

        // ServerStorage: never allow disabling unknown-instance safety
        if let Some(toml::Value::Table(ss_map)) = tree_map.get("ServerStorage") {
            check_not_disabling_ignore_unknowns(
                ss_map,
                &format!("{prefix}.ServerStorage"),
                config_path,
            )?;
        }

        // StarterPlayer & StarterPlayer.StarterPlayerScripts
        if let Some(toml::Value::Table(sp_map)) = tree_map.get("StarterPlayer") {
            if sp_map.contains_key("$path") {
                return Err(Diagnostic::error(
                    codes::CONFIG_INVALID,
                    format!(
                        "`[{prefix}.StarterPlayer]` cannot set `$path` directly on `StarterPlayer`"
                    ),
                )
                .with_file(config_path.to_path_buf())
                .with_help("mount a named child under `StarterPlayerScripts` or `StarterCharacterScripts` instead"));
            }
            check_not_disabling_ignore_unknowns(
                sp_map,
                &format!("{prefix}.StarterPlayer"),
                config_path,
            )?;
            if let Some(toml::Value::Table(sps_map)) = sp_map.get("StarterPlayerScripts") {
                if sps_map.contains_key("$path") {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "`[{prefix}.StarterPlayer.StarterPlayerScripts]` cannot set `$path` directly on a RoGrid-managed service root"
                        ),
                    )
                    .with_file(config_path.to_path_buf())
                    .with_help(format!(
                        "mount a named child container instead, e.g. `[{prefix}.StarterPlayer.StarterPlayerScripts.Extra] \"$path\" = \"...\"`"
                    )));
                }
                check_not_disabling_ignore_unknowns(
                    sps_map,
                    &format!("{prefix}.StarterPlayer.StarterPlayerScripts"),
                    config_path,
                )?;
                if sps_map.contains_key("RoGrid") {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "`[{prefix}.StarterPlayer.StarterPlayerScripts.RoGrid]` conflicts with RoGrid's managed container"
                        ),
                    )
                    .with_file(config_path.to_path_buf()));
                }
            }
        }

        // Protect Studio-authored Workspace & Lighting from accidental root `$path` wipes or disabling unknown-instance safety
        let expected_unknown_key = if cfg.project.sync == SyncBackendKind::Argon {
            "$keepUnknowns"
        } else {
            "$ignoreUnknownInstances"
        };
        for env_svc in ["Workspace", "Lighting"] {
            if let Some(toml::Value::Table(env_map)) = tree_map.get(env_svc) {
                check_not_disabling_ignore_unknowns(
                    env_map,
                    &format!("{prefix}.{env_svc}"),
                    config_path,
                )?;
                let explicitly_safe = env_map
                    .get(expected_unknown_key)
                    .and_then(toml::Value::as_bool)
                    == Some(true);
                if env_map.contains_key("$path") && !explicitly_safe {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "`[{prefix}.{env_svc}]` sets `$path` directly on `{env_svc}`, which would wipe Studio-authored Terrain/Lighting/environment instances on sync"
                        ),
                    )
                    .with_file(config_path.to_path_buf())
                    .with_help(format!(
                        "mount a named child instead (e.g. `[{prefix}.{env_svc}.Props] \"$path\" = \"...\"`), or explicitly opt in with `\"{expected_unknown_key}\" = true`"
                    )));
                }
                if env_svc == "Workspace" && env_map.contains_key("Terrain") {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "`[{prefix}.Workspace.Terrain]` is disallowed because syncing `Terrain` overwrites Studio-authored terrain"
                        ),
                    )
                    .with_file(config_path.to_path_buf()));
                }
            }
        }

        // Prevent `[tree]` from overlapping active `first` realm
        if first_active {
            let mut all_paths = Vec::new();
            collect_tree_paths(
                &toml::Value::Table(tree_map.clone()),
                prefix,
                true,
                &mut all_paths,
            );
            for (key_path, tree_rel) in all_paths {
                let tree_norm = normalize_overlap_path_ci(project_root, &tree_rel);
                if paths_overlap(&first_norm, &tree_norm) {
                    return Err(Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "`{key_path}` (`{tree_rel}`) overlaps active `first` realm `{first_rel}`"
                        ),
                    )
                    .with_file(config_path.to_path_buf())
                    .with_help(format!(
                        "remove the overlapping entry or move non-script assets outside `{first_rel}`"
                    )));
                }
            }
        }

        // Never allow client-replicated services to map server code, scoped folders (containing server code),
        // server packages, `.rogrid`, `ejected`, or `dist` onto clients.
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
                &format!("{prefix}.{service_name}"),
                true,
                &mut service_paths,
            );
            for (key_path, rel_path) in service_paths {
                let tree_norm = normalize_overlap_path_ci(project_root, &rel_path);
                for (secret_label, secret_norm) in [
                    ("server realm", &server_norm),
                    ("groups source tree", &groups_norm),
                    ("places source tree", &places_norm),
                    ("server packages", &spkg_norm),
                    ("`.rogrid`", &rogrid_norm),
                    ("`ejected`", &ejected_norm),
                    ("`dist`", &dist_norm),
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
                            "keep server source, scoped source trees, server packages, and generated outputs out of client-replicated `[tree]` entries",
                        ));
                    }
                }
            }
        }
    }

    Ok(())
}

fn check_not_disabling_ignore_unknowns(
    map: &toml::map::Map<String, toml::Value>,
    section: &str,
    config_path: &Path,
) -> Result<(), Diagnostic> {
    if map
        .get("$ignoreUnknownInstances")
        .and_then(toml::Value::as_bool)
        == Some(false)
        || map.get("$keepUnknowns").and_then(toml::Value::as_bool) == Some(false)
    {
        return Err(Diagnostic::error(
            codes::CONFIG_INVALID,
            format!(
                "`[{section}]` cannot disable `$ignoreUnknownInstances` / `$keepUnknowns` on a RoGrid-managed service root"
            ),
        )
        .with_file(config_path.to_path_buf()));
    }
    Ok(())
}
