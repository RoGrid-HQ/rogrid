use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{
    BatchMode, DEFAULT_MAX_BATCH_MESSAGES, DEFAULT_MAX_PACKET_BYTES, ResolvedPlaceConfig,
    RoGridConfig, WireEncoding,
};
use crate::world::WorldData;

/// Compilation scope for a Luau module: global (`src/`), shared group (`src/groups/<g>/`),
/// or single place (`src/places/<p>/`).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "lowercase")]
pub enum Scope {
    #[default]
    Global,
    Group(String),
    Place(String),
}

impl Scope {
    pub fn is_global(&self) -> bool {
        matches!(self, Scope::Global)
    }

    pub fn display_label(&self) -> String {
        match self {
            Scope::Global => "global".to_string(),
            Scope::Group(g) => format!("group `{g}`"),
            Scope::Place(p) => format!("place `{p}`"),
        }
    }

    /// Collision-proof canonical key combining scope and module path.
    /// Avoids `:` (reserved for `module::endpoint`) and `.` (split by stack-trace parser).
    pub fn canonical_module_key(&self, module_path: &str) -> String {
        match self {
            Scope::Global => module_path.to_string(),
            Scope::Group(g) => format!("@groups/{g}/{module_path}"),
            Scope::Place(p) => format!("@places/{p}/{module_path}"),
        }
    }

    /// Returns true if modules in `self` ship to `place`.
    pub fn included_in_place(&self, place: &ResolvedPlaceConfig) -> bool {
        match self {
            Scope::Global => true,
            Scope::Group(g) => place.groups.iter().any(|pg| pg == g),
            Scope::Place(p) => place.is_multi_place && place.id == *p,
        }
    }

    /// Returns true if a module in `self` is statically allowed to import a module in `target`.
    /// Rule: every place that includes `self` must also include `target`.
    pub fn can_import(&self, target: &Scope, config: &RoGridConfig) -> bool {
        match (self, target) {
            (_, Scope::Global) => true,
            (Scope::Global, _) => false,
            (Scope::Group(a), Scope::Group(b)) => a == b,
            (Scope::Group(_), Scope::Place(_)) => false,
            (Scope::Place(a), Scope::Place(b)) => a == b,
            (Scope::Place(p), Scope::Group(g)) => config
                .places
                .get(p)
                .is_some_and(|pcfg| pcfg.groups.iter().any(|pg| pg == g)),
        }
    }

    /// Relative path inside `<Service>/RoGrid/` for compiled Luau output (without `.luau` extension).
    pub fn emitted_rel_path(&self, realm: Realm, module_path: &str) -> String {
        let realm_dir = match realm {
            Realm::Server => "Server",
            Realm::Client => "Client",
            Realm::Shared => "Shared",
            Realm::First => "First",
        };
        match self {
            Scope::Global => format!("{realm_dir}/{module_path}"),
            Scope::Group(g) => format!("Groups/{g}/{realm_dir}/{module_path}"),
            Scope::Place(p) => format!("Places/{p}/{realm_dir}/{module_path}"),
        }
    }

    /// Relative path inside `.rogrid/stubs/net/` (lowercase segments, without `.luau`).
    pub fn net_stub_rel_path(&self, realm: Realm, module_path: &str) -> String {
        let realm_dir = realm.as_str();
        match self {
            Scope::Global => format!("{realm_dir}/{module_path}"),
            Scope::Group(g) => format!("groups/{g}/{realm_dir}/{module_path}"),
            Scope::Place(p) => format!("places/{p}/{realm_dir}/{module_path}"),
        }
    }

    /// Relative path inside `ReplicatedStorage/RoGrid/Net/` (PascalCase containers, without `.luau`).
    pub fn net_runtime_rel_path(&self, realm: Realm, module_path: &str) -> String {
        let realm_dir = match realm {
            Realm::Server => "Server",
            Realm::Client => "Client",
            Realm::Shared => "Shared",
            Realm::First => "First",
        };
        match self {
            Scope::Global => format!("{realm_dir}/{module_path}"),
            Scope::Group(g) => format!("Groups/{g}/{realm_dir}/{module_path}"),
            Scope::Place(p) => format!("Places/{p}/{realm_dir}/{module_path}"),
        }
    }

    /// Original user alias string for a module in this scope (e.g. `@places/trench/server/Boss`).
    pub fn alias_path(&self, realm: Realm, module_path: &str) -> String {
        let r = realm.as_str();
        match self {
            Scope::Global => format!("@{r}/{module_path}"),
            Scope::Group(g) => format!("@groups/{g}/{r}/{module_path}"),
            Scope::Place(p) => format!("@places/{p}/{r}/{module_path}"),
        }
    }

    /// Original user `@net/*` alias string for a module in this scope.
    pub fn net_alias_path(&self, realm: Realm, module_path: &str) -> String {
        let r = realm.as_str();
        match self {
            Scope::Global => format!("@net/{r}/{module_path}"),
            Scope::Group(g) => format!("@net/groups/{g}/{r}/{module_path}"),
            Scope::Place(p) => format!("@net/places/{p}/{r}/{module_path}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Realm {
    Server,
    Client,
    Shared,
    First,
}

impl Realm {
    pub fn as_str(self) -> &'static str {
        match self {
            Realm::Server => "server",
            Realm::Client => "client",
            Realm::Shared => "shared",
            Realm::First => "first",
        }
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum EndpointWire {
    #[default]
    Standard,
    Buffer,
}

impl EndpointWire {
    pub fn as_str(self) -> &'static str {
        match self {
            EndpointWire::Standard => "standard",
            EndpointWire::Buffer => "buffer",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EndpointKind {
    Event,
    Unreliable,
    Request,
}

impl EndpointKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EndpointKind::Event => "event",
            EndpointKind::Unreliable => "unreliable",
            EndpointKind::Request => "request",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MapKeyKind {
    Player,
    String,
    Number,
}

impl MapKeyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MapKeyKind::Player => "Player",
            MapKeyKind::String => "string",
            MapKeyKind::Number => "number",
        }
    }

    pub fn from_literal(s: &str) -> Option<Self> {
        match s {
            "Player" => Some(Self::Player),
            "string" => Some(Self::String),
            "number" => Some(Self::Number),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StateKind {
    Global,
    Player,
    SavedPlayer,
    MirrorPlayer,
    PublicMap,
    PrivateMap,
}

impl StateKind {
    pub fn as_str(self) -> &'static str {
        match self {
            StateKind::Global => "state",
            StateKind::Player => "playerState",
            StateKind::SavedPlayer => "savedState",
            StateKind::MirrorPlayer => "mirrorState",
            StateKind::PublicMap => "publicMap",
            StateKind::PrivateMap => "privateMap",
        }
    }

    pub fn is_map(self) -> bool {
        matches!(self, StateKind::PublicMap | StateKind::PrivateMap)
    }

    pub fn is_managed(self) -> bool {
        matches!(self, StateKind::SavedPlayer | StateKind::MirrorPlayer)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PropertyAccess {
    ReadWrite,
    Read,
    Write,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RecordField {
    pub name: String,
    pub ty: TypeIR,
    pub access: PropertyAccess,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactNumberKind {
    U8,
    U16,
    U32,
    I8,
    I16,
    I32,
    F32,
}

impl CompactNumberKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "u8" => Some(Self::U8),
            "u16" => Some(Self::U16),
            "u32" => Some(Self::U32),
            "i8" => Some(Self::I8),
            "i16" => Some(Self::I16),
            "i32" => Some(Self::I32),
            "f32" => Some(Self::F32),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::F32 => "f32",
        }
    }

    pub fn byte_size(self) -> usize {
        match self {
            Self::U8 | Self::I8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 => 4,
        }
    }

    pub fn write_op(self) -> &'static str {
        match self {
            Self::U8 => "_wU8",
            Self::U16 => "_wU16",
            Self::U32 => "_wU32",
            Self::I8 => "_wI8",
            Self::I16 => "_wI16",
            Self::I32 => "_wI32",
            Self::F32 => "_wF32",
        }
    }

    pub fn read_op(self) -> &'static str {
        match self {
            Self::U8 => "_rU8",
            Self::U16 => "_rU16",
            Self::U32 => "_rU32",
            Self::I8 => "_rI8",
            Self::I16 => "_rI16",
            Self::I32 => "_rI32",
            Self::F32 => "_rF32",
        }
    }

    /// Inclusive integer range `(min, max)` for integer kinds, or `None` for `f32`.
    pub fn int_bounds(self) -> Option<(i64, i64)> {
        match self {
            Self::U8 => Some((0, 255)),
            Self::U16 => Some((0, 65_535)),
            Self::U32 => Some((0, 4_294_967_295)),
            Self::I8 => Some((-128, 127)),
            Self::I16 => Some((-32_768, 32_767)),
            Self::I32 => Some((-2_147_483_648, 2_147_483_647)),
            Self::F32 => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value")]
pub enum TypeIR {
    Boolean,
    Number,
    CompactNumber(CompactNumberKind),
    String,
    Buffer,
    Nil,
    LiteralBool(bool),
    LiteralString(String),
    LiteralNumber(String),
    RobloxDataType(String),
    RobloxInstance(String),
    RobloxEnum(String),
    RobloxEnumItem {
        enum_name: String,
        item_name: String,
    },
    Optional(Box<TypeIR>),
    Array(Box<TypeIR>),
    Map {
        key: Box<TypeIR>,
        value: Box<TypeIR>,
    },
    Record(Vec<RecordField>),
    Union(Vec<TypeIR>),
}

impl TypeIR {
    /// Returns true if this type is or may be a table value (`Record`/`Array`/`Map`),
    /// which cannot be used as a map key in binary buffer wire mode.
    pub fn is_unusable_buffer_map_key(&self) -> bool {
        match self {
            TypeIR::Record(_) | TypeIR::Array(_) | TypeIR::Map { .. } => true,
            TypeIR::Optional(inner) => inner.is_unusable_buffer_map_key(),
            TypeIR::Union(variants) => variants.iter().any(TypeIR::is_unusable_buffer_map_key),
            _ => false,
        }
    }

    /// Returns true if `self` contains any `Map` with a table-valued key (including
    /// via `Optional` or `Union`), which binary buffer wire mode does not support.
    pub fn has_unsupported_buffer_key(&self) -> bool {
        match self {
            TypeIR::Optional(inner) | TypeIR::Array(inner) => inner.has_unsupported_buffer_key(),
            TypeIR::Map { key, value } => {
                key.is_unusable_buffer_map_key()
                    || key.has_unsupported_buffer_key()
                    || value.has_unsupported_buffer_key()
            }
            TypeIR::Record(fields) => fields.iter().any(|f| f.ty.has_unsupported_buffer_key()),
            TypeIR::Union(variants) => variants.iter().any(TypeIR::has_unsupported_buffer_key),
            _ => false,
        }
    }

    fn render_luau_type(&self, include_access: bool) -> String {
        match self {
            TypeIR::Boolean => "boolean".to_string(),
            TypeIR::Number | TypeIR::CompactNumber(_) => "number".to_string(),
            TypeIR::String => "string".to_string(),
            TypeIR::Buffer => "buffer".to_string(),
            TypeIR::Nil => "nil".to_string(),
            TypeIR::LiteralBool(b) => b.to_string(),
            TypeIR::LiteralString(s) => format!("{s:?}"),
            TypeIR::LiteralNumber(n) => n.clone(),
            TypeIR::RobloxDataType(dt) => dt.clone(),
            TypeIR::RobloxInstance(cls) => cls.clone(),
            TypeIR::RobloxEnum(e) => format!("Enum.{e}"),
            TypeIR::RobloxEnumItem {
                enum_name,
                item_name,
            } => format!("Enum.{enum_name}.{item_name}"),
            TypeIR::Optional(inner) => match inner.as_ref() {
                TypeIR::Union(_) => format!("({})?", inner.render_luau_type(include_access)),
                _ => format!("{}?", inner.render_luau_type(include_access)),
            },
            TypeIR::Array(elem) => format!("{{ {} }}", elem.render_luau_type(include_access)),
            TypeIR::Map { key, value } => format!(
                "{{ [{}]: {} }}",
                key.render_luau_type(include_access),
                value.render_luau_type(include_access)
            ),
            TypeIR::Record(fields) => {
                if fields.is_empty() {
                    return "{}".to_string();
                }
                let parts: Vec<String> = fields
                    .iter()
                    .map(|f| {
                        let prefix = if include_access {
                            match f.access {
                                PropertyAccess::ReadWrite => "",
                                PropertyAccess::Read => "read ",
                                PropertyAccess::Write => "write ",
                            }
                        } else {
                            ""
                        };
                        format!(
                            "{prefix}{}: {}",
                            f.name,
                            f.ty.render_luau_type(include_access)
                        )
                    })
                    .collect();
                format!("{{ {} }}", parts.join(", "))
            }
            TypeIR::Union(variants) => variants
                .iter()
                .map(|v| v.render_luau_type(include_access))
                .collect::<Vec<_>>()
                .join(" | "),
        }
    }

    /// Renders a human-readable Luau type expression (for stubs and endpoint audit summaries).
    pub fn to_luau_type(&self) -> String {
        self.render_luau_type(true)
    }

    /// Renders a Luau type expression compatible with both old and new `luau-lsp` type solvers
    /// (omits `read`/`write` property modifiers so default `luau-lsp` works without solver FFlags).
    pub fn to_stub_luau_type(&self) -> String {
        self.render_luau_type(false)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParamDef {
    pub name: String,
    pub ty: TypeIR,
    /// Original Luau type spelling (e.g. `Types.Loadout`) preserved for ergonomic `@net/*` stubs.
    pub display_type: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointOptions {
    /// Whether this server endpoint declares per-endpoint `checks = { ... }`.
    pub has_checks: bool,
    /// Number of check expressions when `checks = { ... }` was written as an inline table literal,
    /// used at server boot to fail closed if any check expression evaluates to `nil`.
    pub inline_check_count: Option<usize>,
    /// Source-derived display labels for inline check expressions (used by the dev inspector).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_check_labels: Option<Vec<String>>,
    /// Optional per-endpoint wire override (`{ wire = "standard" | "buffer" }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire: Option<EndpointWire>,
    /// Optional per-endpoint batch override (`{ batch = false }` forces immediate send on its own RemoteEvent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EndpointDef {
    pub name: String,
    pub kind: EndpointKind,
    /// Wire payload parameters (excludes leading `player: Player` on server endpoints).
    pub params: Vec<ParamDef>,
    pub return_type: Option<TypeIR>,
    pub return_display_type: Option<String>,
    pub options: EndpointOptions,
    /// Final resolved compile-time wire format (`standard` or `buffer`).
    #[serde(default)]
    pub wire: EndpointWire,
    /// Whether this reliable endpoint participates in adaptive frame-batching (`__RoGridReliable`).
    #[serde(default)]
    pub batched: bool,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateDef {
    pub name: String,
    pub kind: StateKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_kind: Option<MapKeyKind>,
    pub value_type: TypeIR,
    pub display_type: String,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagBindingDef {
    pub tag: String,
    /// Optional expected Roblox Instance class name from the handler's parameter type annotation (e.g. `Model`, `BasePart`).
    pub expected_class: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleIR {
    #[serde(default)]
    pub scope: Scope,
    pub realm: Realm,
    /// POSIX-style module path without extension (e.g. `"Lobby"`, `"ui/Notifications"`, `"main"`).
    pub module_path: String,
    /// Path to the real source file on disk.
    pub source_file: PathBuf,
    /// Whether this module came from `.../init.luau`.
    pub is_init: bool,
    /// Whether the source module ends with a top-level `return` statement.
    pub has_top_level_return: bool,
    /// Exact line-preserving compiled Luau source (only `require("...")` string literals rewritten).
    pub rewritten_source: String,
    /// Public RoGrid endpoints discovered in this module.
    pub endpoints: Vec<EndpointDef>,
    /// Whether this server module declares top-level `RoGrid.checks({ ... })`.
    pub has_module_checks: bool,
    /// Number of check expressions when `RoGrid.checks({ ... })` was written as an inline table literal.
    pub inline_module_check_count: Option<usize>,
    /// Source-derived display labels for inline module check expressions (used by the dev inspector).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_module_check_labels: Option<Vec<String>>,
    /// Replicated state declarations (`RoGrid.state` / `RoGrid.playerState` / `RoGrid.publicMap` / `RoGrid.privateMap`) discovered in this module.
    pub states: Vec<StateDef>,
    /// `RoGrid.tag(...)` world behavior bindings discovered in this module.
    pub tags: Vec<TagBindingDef>,
    /// Whether this module declares top-level `RoGrid.onPlayer(...)` lifecycle hooks.
    #[serde(default)]
    pub has_player_hooks: bool,
    /// Bundled `@rogrid/<name>` submodules imported by this module (canonical lowercase names).
    #[serde(default)]
    pub rogrid_submodules: Vec<String>,
    /// Shared module imports referenced in endpoint type annotations: local var name -> `@shared/...`.
    pub type_imports: BTreeMap<String, String>,
}

impl ModuleIR {
    /// Collision-proof canonical module key (`Shop`, `@groups/<g>/Shop`, or `@places/<p>/Shop`).
    pub fn canonical_key(&self) -> String {
        self.scope.canonical_module_key(&self.module_path)
    }

    /// Relative path inside `<Service>/RoGrid/` (without `.luau`).
    pub fn emitted_rel_path(&self) -> String {
        self.scope.emitted_rel_path(self.realm, &self.module_path)
    }

    /// Returns true if this module must be auto-required by `RoGridBoot.{server,client}`:
    /// declares `RoGrid.tag(...)`, `RoGrid.onPlayer(...)`, or imports an `auto_boot` `@rogrid/*` submodule.
    pub fn is_auto_booted(&self) -> bool {
        !self.tags.is_empty()
            || self.has_player_hooks
            || self
                .rogrid_submodules
                .iter()
                .any(|name| crate::assets::find_submodule(name).is_some_and(|sub| sub.auto_boot))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectIR {
    pub project_name: String,
    pub project_root: PathBuf,
    /// Active place ID when filtered for a multi-place target (`None` for single-place or project-wide IR).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place_id: Option<String>,
    pub modules: Vec<ModuleIR>,
    /// Project-level wire serialization setting (`auto`, `standard`, or `buffer`) from `rogrid.toml`.
    #[serde(default)]
    pub wire: WireEncoding,
    /// Project-level reliable frame-batching mode (`auto` or `off`) from `rogrid.toml`.
    #[serde(default)]
    pub batch: BatchMode,
    /// Maximum reliable buffer wire packet size in bytes (`network.max_packet_bytes`).
    #[serde(default = "default_max_packet_bytes")]
    pub max_packet_bytes: usize,
    /// Maximum messages decoded per incoming C->S reliable batch frame (`network.max_batch_messages`).
    #[serde(default = "default_max_batch_messages")]
    pub max_batch_messages: usize,
    /// Deterministic schema revision hash shared by server and client.
    pub revision: String,
    /// World DataModel tree and CollectionService tags extracted from `[world] file` + `extra_tags`.
    pub world: WorldData,
}

fn default_max_packet_bytes() -> usize {
    DEFAULT_MAX_PACKET_BYTES
}

fn default_max_batch_messages() -> usize {
    DEFAULT_MAX_BATCH_MESSAGES
}

impl ProjectIR {
    pub fn compute_revision_v2(
        modules: &[ModuleIR],
        max_packet_bytes: usize,
        binary_state_wire: bool,
        reliable_batch: bool,
        max_batch_messages: usize,
    ) -> String {
        #[derive(Serialize)]
        struct CanonicalEndpoint<'a> {
            realm: Realm,
            module_path: String,
            name: &'a str,
            kind: EndpointKind,
            params: &'a [ParamDef],
            return_type: &'a Option<TypeIR>,
            #[serde(skip_serializing_if = "Option::is_none")]
            wire: Option<&'static str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            batched: Option<bool>,
        }

        #[derive(Serialize)]
        struct CanonicalState<'a> {
            realm: Realm,
            module_path: String,
            name: &'a str,
            kind: StateKind,
            #[serde(skip_serializing_if = "Option::is_none")]
            key_kind: Option<MapKeyKind>,
            value_type: &'a TypeIR,
        }

        #[derive(Serialize)]
        struct CanonicalSchema<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            place_id: Option<&'a str>,
            endpoints: Vec<CanonicalEndpoint<'a>>,
            states: Vec<CanonicalState<'a>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            state_wire: Option<&'static str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            reliable_batch: Option<&'static str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            max_packet_bytes: Option<usize>,
            #[serde(skip_serializing_if = "Option::is_none")]
            max_batch_messages: Option<usize>,
        }

        let mut endpoints: Vec<CanonicalEndpoint<'_>> = Vec::new();
        let mut states: Vec<CanonicalState<'_>> = Vec::new();
        let mut any_batched = false;
        for m in modules {
            let key = m.canonical_key();
            for ep in &m.endpoints {
                let ep_wire = match ep.wire {
                    EndpointWire::Standard => None,
                    EndpointWire::Buffer => Some("buffer-v1"),
                };
                let ep_batched = if reliable_batch && ep.batched {
                    any_batched = true;
                    Some(true)
                } else {
                    None
                };
                endpoints.push(CanonicalEndpoint {
                    realm: m.realm,
                    module_path: key.clone(),
                    name: &ep.name,
                    kind: ep.kind,
                    params: &ep.params,
                    return_type: &ep.return_type,
                    wire: ep_wire,
                    batched: ep_batched,
                });
            }
            for st in &m.states {
                states.push(CanonicalState {
                    realm: m.realm,
                    module_path: key.clone(),
                    name: &st.name,
                    kind: st.kind,
                    key_kind: st.key_kind,
                    value_type: &st.value_type,
                });
            }
        }
        endpoints.sort_by(|a, b| {
            a.realm
                .cmp(&b.realm)
                .then_with(|| a.module_path.cmp(&b.module_path))
                .then_with(|| a.name.cmp(b.name))
        });
        states.sort_by(|a, b| {
            a.realm
                .cmp(&b.realm)
                .then_with(|| a.module_path.cmp(&b.module_path))
                .then_with(|| a.name.cmp(b.name))
        });

        let state_wire_tag = if binary_state_wire && !states.is_empty() {
            Some("buffer-v1")
        } else {
            None
        };
        let reliable_batch_tag = if reliable_batch && any_batched {
            Some("batch-v1")
        } else {
            None
        };
        let max_bytes_tag = if max_packet_bytes == DEFAULT_MAX_PACKET_BYTES {
            None
        } else {
            Some(max_packet_bytes)
        };
        let max_batch_tag = if !any_batched || max_batch_messages == DEFAULT_MAX_BATCH_MESSAGES {
            None
        } else {
            Some(max_batch_messages)
        };
        let canonical_json = serde_json::to_string(&CanonicalSchema {
            place_id: None,
            endpoints,
            states,
            state_wire: state_wire_tag,
            reliable_batch: reliable_batch_tag,
            max_packet_bytes: max_bytes_tag,
            max_batch_messages: max_batch_tag,
        })
        .expect("canonical schema serialization cannot fail");
        // Deterministic 64-bit FNV-1a hash formatted as 16 lowercase hex chars.
        let mut hash: u64 = 0xcbf29ce484222325;
        for byte in canonical_json.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        format!("{hash:016x}")
    }

    /// Returns true if at least one endpoint in this project resolved to `EndpointWire::Buffer`.
    pub fn has_any_buffer_endpoint(&self) -> bool {
        self.modules
            .iter()
            .any(|m| m.endpoints.iter().any(|ep| ep.wire == EndpointWire::Buffer))
    }

    /// Returns true if replicated state should use the compiled binary state wire protocol.
    pub fn uses_binary_state_wire(&self) -> bool {
        self.wire != WireEncoding::Standard && self.total_states() > 0
    }

    /// Returns true if at least one reliable endpoint uses adaptive frame-batching.
    pub fn uses_reliable_batch(&self) -> bool {
        self.wire != WireEncoding::Standard
            && self.batch == BatchMode::Auto
            && self
                .modules
                .iter()
                .any(|m| m.endpoints.iter().any(|ep| ep.batched))
    }

    /// Returns true if `Schema.luau` needs `Codec.luau` (for buffer endpoints, binary state wire, or reliable batching).
    pub fn has_any_buffer_codec(&self) -> bool {
        self.has_any_buffer_endpoint()
            || self.uses_binary_state_wire()
            || self.uses_reliable_batch()
    }

    pub fn server_endpoint_modules(&self) -> Vec<&ModuleIR> {
        self.modules
            .iter()
            .filter(|m| m.realm == Realm::Server && !m.endpoints.is_empty())
            .collect()
    }

    pub fn server_state_modules(&self) -> Vec<&ModuleIR> {
        self.modules
            .iter()
            .filter(|m| m.realm == Realm::Server && !m.states.is_empty())
            .collect()
    }

    /// All server modules exposing public endpoints and/or replicated state on `@net/server/*`.
    pub fn server_net_modules(&self) -> Vec<&ModuleIR> {
        self.modules
            .iter()
            .filter(|m| {
                m.realm == Realm::Server && (!m.endpoints.is_empty() || !m.states.is_empty())
            })
            .collect()
    }

    pub fn client_endpoint_modules(&self) -> Vec<&ModuleIR> {
        self.modules
            .iter()
            .filter(|m| m.realm == Realm::Client && !m.endpoints.is_empty())
            .collect()
    }

    pub fn has_server_main(&self) -> bool {
        self.modules
            .iter()
            .any(|m| m.realm == Realm::Server && m.module_path == "main")
    }

    pub fn has_client_main(&self) -> bool {
        self.modules
            .iter()
            .any(|m| m.realm == Realm::Client && m.module_path == "main")
    }

    pub fn has_first_main(&self) -> bool {
        self.modules
            .iter()
            .any(|m| m.realm == Realm::First && m.module_path == "main")
    }

    pub fn first_modules(&self) -> Vec<&ModuleIR> {
        self.modules
            .iter()
            .filter(|m| m.realm == Realm::First)
            .collect()
    }

    pub fn has_first_modules(&self) -> bool {
        self.modules.iter().any(|m| m.realm == Realm::First)
    }

    pub fn uses_boot_submodule(&self) -> bool {
        self.modules
            .iter()
            .any(|m| m.rogrid_submodules.iter().any(|s| s == "boot"))
    }

    /// Returns a place-scoped `ProjectIR` containing ONLY modules active in `place`,
    /// recomputing `revision` and adjusting `@rogrid/boot` target path if `place` has no `first/` modules.
    pub fn filter_for_place(&self, place: &ResolvedPlaceConfig, place_world: WorldData) -> Self {
        let mut modules: Vec<ModuleIR> = self
            .modules
            .iter()
            .filter(|m| m.scope.included_in_place(place))
            .cloned()
            .collect();

        let place_has_first = modules.iter().any(|m| m.realm == Realm::First);
        if !place_has_first {
            // If another place had `first/` modules during project-wide parse, ensure this place
            // keeps `@rogrid/boot` in `ReplicatedStorage/RoGrid/Modules/boot` so ReplicatedFirst stays empty!
            for m in &mut modules {
                if m.rogrid_submodules.iter().any(|s| s == "boot") {
                    m.rewritten_source = m
                        .rewritten_source
                        .replace(
                            "\"@game/ReplicatedFirst/RoGrid/boot\"",
                            "\"@game/ReplicatedStorage/RoGrid/Modules/boot\"",
                        )
                        .replace(
                            "'@game/ReplicatedFirst/RoGrid/boot'",
                            "'@game/ReplicatedStorage/RoGrid/Modules/boot'",
                        );
                }
            }
        }

        let total_states: usize = modules.iter().map(|m| m.states.len()).sum();
        let binary_state_wire = self.wire != WireEncoding::Standard && total_states > 0;
        let reliable_batch = self.wire != WireEncoding::Standard && self.batch == BatchMode::Auto;
        let revision = Self::compute_revision_v2(
            &modules,
            self.max_packet_bytes,
            binary_state_wire,
            reliable_batch,
            self.max_batch_messages,
        );

        Self {
            project_name: self.project_name.clone(),
            project_root: self.project_root.clone(),
            place_id: if place.is_multi_place {
                Some(place.id.clone())
            } else {
                None
            },
            modules,
            wire: self.wire,
            batch: self.batch,
            max_packet_bytes: self.max_packet_bytes,
            max_batch_messages: self.max_batch_messages,
            revision,
            world: place_world,
        }
    }

    pub fn uses_place_submodule(&self) -> bool {
        self.modules
            .iter()
            .any(|m| m.rogrid_submodules.iter().any(|s| s == "place"))
    }

    pub fn place_in_replicated_first(&self) -> bool {
        self.modules
            .iter()
            .any(|m| m.realm == Realm::First && m.rogrid_submodules.iter().any(|s| s == "place"))
    }

    pub fn place_in_replicated_storage(&self) -> bool {
        self.modules
            .iter()
            .any(|m| m.realm != Realm::First && m.rogrid_submodules.iter().any(|s| s == "place"))
    }

    /// Returns ordered `main.luau` modules for `realm` in deterministic boot order:
    /// Global `main`, then attached Group `main`s in `groups_order`, then Place `main`.
    pub fn ordered_main_modules(&self, realm: Realm, groups_order: &[String]) -> Vec<&ModuleIR> {
        let mut out = Vec::new();
        if let Some(global_main) = self
            .modules
            .iter()
            .find(|m| m.realm == realm && m.scope == Scope::Global && m.module_path == "main")
        {
            out.push(global_main);
        }
        for g in groups_order {
            if let Some(group_main) = self.modules.iter().find(|m| {
                m.realm == realm
                    && matches!(&m.scope, Scope::Group(name) if name == g)
                    && m.module_path == "main"
            }) {
                out.push(group_main);
            }
        }
        for place_main in self.modules.iter().filter(|m| {
            m.realm == realm && matches!(m.scope, Scope::Place(_)) && m.module_path == "main"
        }) {
            out.push(place_main);
        }
        out
    }

    /// True when `@rogrid/boot` must live in `ReplicatedFirst/RoGrid/boot` (shared across
    /// `src/first/*` and `src/client/*`) rather than `ReplicatedStorage/RoGrid/Modules/boot`.
    pub fn boot_in_replicated_first(&self) -> bool {
        self.uses_boot_submodule() && self.has_first_modules()
    }

    pub fn server_tag_modules(&self) -> Vec<&ModuleIR> {
        self.modules
            .iter()
            .filter(|m| m.realm == Realm::Server && !m.tags.is_empty())
            .collect()
    }

    pub fn client_tag_modules(&self) -> Vec<&ModuleIR> {
        self.modules
            .iter()
            .filter(|m| m.realm == Realm::Client && !m.tags.is_empty())
            .collect()
    }

    pub fn server_auto_boot_modules(&self) -> Vec<&ModuleIR> {
        self.modules
            .iter()
            .filter(|m| m.realm == Realm::Server && m.is_auto_booted())
            .collect()
    }

    pub fn client_auto_boot_modules(&self) -> Vec<&ModuleIR> {
        self.modules
            .iter()
            .filter(|m| m.realm == Realm::Client && m.is_auto_booted())
            .collect()
    }

    pub fn total_tags(&self) -> usize {
        self.modules.iter().map(|m| m.tags.len()).sum()
    }

    pub fn total_states(&self) -> usize {
        self.modules.iter().map(|m| m.states.len()).sum()
    }

    pub fn total_endpoints(&self) -> usize {
        self.modules.iter().map(|m| m.endpoints.len()).sum()
    }
}
