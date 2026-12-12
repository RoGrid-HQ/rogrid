pub mod rewriter;
pub mod types;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use full_moon::LuaVersion;
use full_moon::ast::{
    Assignment, Ast, Call, Expression, Field, FunctionArgs, FunctionBody, FunctionCall, Index,
    LastStmt, Parameter, Prefix, Stmt, Suffix, TableConstructor, Var, VarExpression,
};
use full_moon::node::Node;
use full_moon::tokenizer::{Symbol, TokenType};
use full_moon::visitors::Visitor;

use crate::config::{BatchMode, RoGridConfig, WireEncoding};
use crate::diagnostics::{Diagnostic, SourceSpan, codes};
use crate::emitter::codecs::resolve_endpoint_wire;
use crate::fs_util;
use crate::ir::{
    EndpointDef, EndpointKind, EndpointOptions, EndpointWire, MapKeyKind, ModuleIR, ParamDef,
    ProjectIR, PropertyAccess, Realm, Scope, StateDef, StateKind, TagBindingDef, TypeIR,
};
use crate::parser::types::{
    ModuleTypeTable, TypeIndex, extract_ident, infer_literal_type, node_span, register_type_decl,
    resolve_type_info, token_span, unquote_string_token,
};
use crate::world;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataStoreAdapter {
    ProfileStore,
    Lapis,
    Lyra,
}

impl DataStoreAdapter {
    fn from_require_path(path: &str) -> Option<Self> {
        match path {
            "@rogrid/profilestore" => Some(Self::ProfileStore),
            "@rogrid/lapis" => Some(Self::Lapis),
            "@rogrid/lyra" => Some(Self::Lyra),
            _ => None,
        }
    }

    fn package_name(self) -> &'static str {
        match self {
            Self::ProfileStore => "ProfileStore",
            Self::Lapis => "Lapis",
            Self::Lyra => "Lyra",
        }
    }

    fn state_kind(self) -> StateKind {
        match self {
            Self::ProfileStore | Self::Lapis => StateKind::SavedPlayer,
            Self::Lyra => StateKind::MirrorPlayer,
        }
    }
}

struct ParsedFile {
    scope: Scope,
    realm: Realm,
    module_path: String,
    source_file: PathBuf,
    is_init: bool,
    source: String,
    ast: Ast,
    requires: Vec<rewriter::RequireOccurrence>,
    rogrid_alias: Option<String>,
    boot_aliases: Vec<String>,
    datastore_aliases: Vec<(String, DataStoreAdapter)>,
    returned_ident: Option<String>,
    returns_inline_table: bool,
    has_top_level_return: bool,
}

/// Parses a project with an optional CLI-level `WireEncoding` force override (used by `rogrid eject --wire`).
pub fn parse_project_with_wire_override(
    project_root: &Path,
    config: &RoGridConfig,
    force_wire_override: Option<WireEncoding>,
) -> Result<ProjectIR, Vec<Diagnostic>> {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut parsed_files: Vec<ParsedFile> = Vec::new();
    let mut type_index = TypeIndex::default();

    let mut scan_roots: Vec<(Scope, Realm, PathBuf)> = vec![
        (
            Scope::Global,
            Realm::Shared,
            project_root.join(&config.paths.shared),
        ),
        (
            Scope::Global,
            Realm::Server,
            project_root.join(&config.paths.server),
        ),
        (
            Scope::Global,
            Realm::Client,
            project_root.join(&config.paths.client),
        ),
    ];
    if config.is_first_realm_active(project_root) {
        scan_roots.push((
            Scope::Global,
            Realm::First,
            project_root.join(config.resolved_first_rel()),
        ));
    }

    for group_id in config.groups.keys() {
        for realm in [Realm::Shared, Realm::Server, Realm::Client, Realm::First] {
            let dir = rewriter::scope_realm_root(
                project_root,
                config,
                &Scope::Group(group_id.clone()),
                realm,
            );
            if dir.is_dir() {
                scan_roots.push((Scope::Group(group_id.clone()), realm, dir));
            }
        }
    }
    for place_id in config.places.keys() {
        for realm in [Realm::Shared, Realm::Server, Realm::Client, Realm::First] {
            let dir = rewriter::scope_realm_root(
                project_root,
                config,
                &Scope::Place(place_id.clone()),
                realm,
            );
            if dir.is_dir() {
                scan_roots.push((Scope::Place(place_id.clone()), realm, dir));
            }
        }
    }

    // Pass 1: Read & parse every Luau source file and build the project-wide TypeIndex.
    for (scope, realm, root_dir) in &scan_roots {
        for file in fs_util::collect_luau_files(root_dir) {
            if *realm == Realm::First
                && let Some(file_name) = file.file_name().and_then(|n| n.to_str())
                && (file_name.ends_with(".client.luau")
                    || file_name.ends_with(".server.luau")
                    || file_name.ends_with(".plugin.luau"))
            {
                diagnostics.push(
                    Diagnostic::error(
                        codes::API_DISALLOWED_REALM,
                        format!(
                            "Rojo script suffix `{file_name}` is not allowed inside `{}`",
                            fs_util::to_posix(root_dir)
                        ),
                    )
                    .with_file(file)
                    .with_help(
                        "use `first/main.luau` as the ReplicatedFirst entry point and plain `.luau` modules for helpers",
                    ),
                );
                continue;
            }
            let Some((module_path, is_init)) = fs_util::module_path_from_file(root_dir, &file)
            else {
                continue;
            };
            if is_init && module_path == "init" {
                diagnostics.push(
                    Diagnostic::error(
                        codes::CONFIG_INVALID,
                        format!(
                            "`init.luau` cannot be placed directly at realm root `{}`",
                            fs_util::to_posix(root_dir)
                        ),
                    )
                    .with_file(file)
                    .with_help(
                        "rename it to `main.luau` for an entry point or move it into a subfolder like `ui/init.luau`",
                    ),
                );
                continue;
            }

            let source = match fs::read_to_string(&file) {
                Ok(s) => s,
                Err(e) => {
                    diagnostics.push(
                        Diagnostic::error(
                            codes::SOURCE_SYNTAX_ERROR,
                            format!("failed to read source file: {e}"),
                        )
                        .with_file(file),
                    );
                    continue;
                }
            };

            let parse_result = full_moon::parse_fallible(&source, LuaVersion::luau());
            if !parse_result.errors().is_empty() {
                for err in parse_result.errors() {
                    let mut d = Diagnostic::error(
                        codes::SOURCE_SYNTAX_ERROR,
                        format!("Luau syntax error: {err}"),
                    )
                    .with_file(file.clone());
                    let range = err.range();
                    d = d.with_span(SourceSpan::new(range.0.line(), range.0.character(), 1));
                    diagnostics.push(d);
                }
                continue;
            }

            let ast = parse_result.into_ast();
            let top_requires = rewriter::extract_top_level_requires(&ast);

            let mut rogrid_alias: Option<String> = None;
            let mut boot_aliases: Vec<String> = Vec::new();
            let mut canonical_special_bytes: HashSet<usize> = HashSet::new();
            let mut datastore_aliases: Vec<(String, DataStoreAdapter)> = Vec::new();
            let mut imports = BTreeMap::new();
            for (local_name, req_path, req_byte, req_span) in top_requires {
                if req_path == "@rogrid/boot" {
                    boot_aliases.push(local_name);
                } else if req_path == "@rogrid" {
                    canonical_special_bytes.insert(req_byte);
                    if rogrid_alias.is_some() {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::API_MALFORMED_CALL,
                                "duplicate `require(\"@rogrid\")` binding in the same module",
                            )
                            .with_file(file.clone())
                            .with_span(req_span)
                            .with_help(
                                "import `@rogrid` once at module top level as `local RoGrid = require(\"@rogrid\")`",
                            ),
                        );
                    } else if datastore_aliases.iter().any(|(a, _)| a == &local_name) {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::API_MALFORMED_CALL,
                                format!("`require(\"@rogrid\")` shadows an existing DataStore adapter binding `{local_name}`"),
                            )
                            .with_file(file.clone())
                            .with_span(req_span)
                            .with_help("use distinct local names for `@rogrid` and `@rogrid/*` imports"),
                        );
                    } else {
                        rogrid_alias = Some(local_name);
                    }
                } else if let Some(ds_adapter) = DataStoreAdapter::from_require_path(&req_path) {
                    canonical_special_bytes.insert(req_byte);
                    if rogrid_alias.as_deref() == Some(local_name.as_str())
                        || datastore_aliases.iter().any(|(a, _)| a == &local_name)
                    {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::API_MALFORMED_CALL,
                                format!(
                                    "duplicate or shadowing binding `{local_name}` for `require(\"{req_path}\")`"
                                ),
                            )
                            .with_file(file.clone())
                            .with_span(req_span)
                            .with_help(
                                "use a unique local name for each `@rogrid` and `@rogrid/*` import",
                            ),
                        );
                    } else {
                        datastore_aliases.push((local_name, ds_adapter));
                    }
                } else if let Some((target_scope, target_realm, target_mod)) =
                    rewriter::resolve_alias_to_key(&req_path)
                {
                    imports.insert(
                        local_name,
                        (target_scope, target_realm, target_mod, req_path),
                    );
                }
            }

            // Collect all `require(...)` occurrences once for both validation here and Pass 2 rewriting.
            let requires = rewriter::find_requires(&ast);

            // Flag any non-canonical `require("@rogrid")` or `require("@rogrid/{profilestore,lapis,lyra}")`
            // (type cast `:: any`, inline `.event(...)` / `.store(...)`, or nested inside a block/function)
            // so endpoints and DataStore states are never silently dropped.
            for (req_path, req_byte, req_span) in
                rewriter::filter_rogrid_and_datastore_requires(&requires)
            {
                if canonical_special_bytes.contains(&req_byte) {
                    continue;
                }
                let example = if req_path == "@rogrid" {
                    "local RoGrid = require(\"@rogrid\")".to_string()
                } else {
                    format!("local Store = require(\"{req_path}\")")
                };
                diagnostics.push(
                    Diagnostic::error(
                        codes::API_MALFORMED_CALL,
                        format!("non-canonical `require(\"{req_path}\")` expression is not allowed"),
                    )
                    .with_file(file.clone())
                    .with_span(req_span)
                    .with_help(format!(
                        "bind `{req_path}` directly at module top level without casts or chained calls: `{example}`"
                    )),
                );
            }

            let mut mod_types = ModuleTypeTable {
                file: file.clone(),
                rogrid_alias: rogrid_alias.clone(),
                types: BTreeMap::new(),
                imports,
            };

            for stmt in ast.nodes().stmts() {
                match stmt {
                    Stmt::TypeDeclaration(decl) => register_type_decl(&mut mod_types, decl, false),
                    Stmt::ExportedTypeDeclaration(exp) => {
                        register_type_decl(&mut mod_types, exp.type_declaration(), true)
                    }
                    _ => {}
                }
            }

            let (has_top_level_return, returned_ident, returns_inline_table) =
                inspect_top_level_return(&ast);

            type_index
                .modules
                .insert((scope.clone(), *realm, module_path.clone()), mod_types);

            parsed_files.push(ParsedFile {
                scope: scope.clone(),
                realm: *realm,
                module_path,
                source_file: file,
                is_init,
                source,
                ast,
                requires,
                rogrid_alias,
                boot_aliases,
                datastore_aliases,
                returned_ident,
                returns_inline_table,
                has_top_level_return,
            });
        }
    }

    let has_first_modules = parsed_files.iter().any(|pf| pf.realm == Realm::First);

    // Pass 2: Rewrite `@alias` requires and strictly extract & validate all `RoGrid.*` endpoints.
    let mut modules: Vec<ModuleIR> = Vec::with_capacity(parsed_files.len());
    let mut all_net_imports: Vec<(PathBuf, rewriter::NetImportRef)> = Vec::new();
    for pf in parsed_files {
        if pf.realm == Realm::Client && !pf.boot_aliases.is_empty() {
            check_top_level_boot_wait_deadlock(&pf, &mut diagnostics);
        }

        let rw = rewriter::rewrite_module_with_requires(
            &pf.source,
            &pf.requires,
            &pf.scope,
            pf.realm,
            &pf.module_path,
            pf.is_init,
            &pf.source_file,
            project_root,
            config,
            has_first_modules,
        );
        diagnostics.extend(rw.diagnostics);
        for net_ref in rw.net_imports {
            all_net_imports.push((pf.source_file.clone(), net_ref));
        }

        let mut endpoints: Vec<EndpointDef> = Vec::new();
        let mut has_module_checks = false;
        let mut inline_module_check_count: Option<usize> = None;
        let mut inline_module_check_labels: Option<Vec<String>> = None;
        let mut states: Vec<StateDef> = Vec::new();
        let mut tags: Vec<TagBindingDef> = Vec::new();
        let mut has_player_hooks = false;
        let mut type_imports: BTreeMap<String, String> = BTreeMap::new();

        if pf.rogrid_alias.is_some() || !pf.datastore_aliases.is_empty() {
            let decls = extract_module_declarations(&pf, &type_index, project_root, config);
            endpoints = decls.endpoints;
            has_module_checks = decls.has_module_checks;
            inline_module_check_count = decls.inline_module_check_count;
            inline_module_check_labels = decls.inline_module_check_labels;
            states = decls.states;
            tags = decls.tags;
            has_player_hooks = decls.has_player_hooks;
            type_imports = decls.type_imports;
            diagnostics.extend(decls.diagnostics);
        }

        modules.push(ModuleIR {
            scope: pf.scope,
            realm: pf.realm,
            module_path: pf.module_path,
            source_file: pf.source_file,
            is_init: pf.is_init,
            has_top_level_return: pf.has_top_level_return,
            rewritten_source: rw.rewritten_source,
            endpoints,
            has_module_checks,
            inline_module_check_count,
            inline_module_check_labels,
            states,
            tags,
            has_player_hooks,
            rogrid_submodules: rw.rogrid_submodules,
            type_imports,
        });
    }

    // Pass 2b: Detect dot-joined Roblox chunk path collisions (e.g. `a.b.luau` vs `a/b.luau`)
    let mut seen_dot_paths: HashMap<(Scope, Realm, String), (String, PathBuf)> = HashMap::new();
    for m in &modules {
        let dot_path = m.module_path.replace('/', ".");
        let key = (m.scope.clone(), m.realm, dot_path.clone());
        if let Some((prev_module_path, _)) = seen_dot_paths.get(&key) {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_DUPLICATE_NAME,
                    format!(
                        "{} module `{}` collides with `{}` (both resolve to `{}`)",
                        m.realm.as_str(),
                        m.module_path,
                        prev_module_path,
                        dot_path
                    ),
                )
                .with_file(m.source_file.clone())
                .with_span(SourceSpan::new(1, 1, 1))
                .with_help(
                    "rename one of the colliding files so every module has a unique Roblox path",
                ),
            );
        } else {
            seen_dot_paths.insert(key, (m.module_path.clone(), m.source_file.clone()));
        }
    }

    // Pass 3: Verify every `@net/*` import targets a module
    // that actually declares at least one RoGrid endpoint or replicated state.
    let modules_with_net_exports: HashSet<(&Scope, Realm, &str)> = modules
        .iter()
        .filter(|m| !m.endpoints.is_empty() || !m.states.is_empty())
        .map(|m| (&m.scope, m.realm, m.module_path.as_str()))
        .collect();

    for (source_file, net_ref) in &all_net_imports {
        if !modules_with_net_exports.contains(&(
            &net_ref.target_scope,
            net_ref.target_realm,
            net_ref.target_module.as_str(),
        )) {
            diagnostics.push(
                Diagnostic::error(
                    codes::IMPORT_INVALID_NET_TARGET,
                    format!(
                        "network import `{}` targets {} module `{}` which declares no RoGrid endpoints or replicated state",
                        net_ref.raw_req,
                        net_ref.target_realm.as_str(),
                        net_ref.target_module
                    ),
                )
                .with_file(source_file.clone())
                .with_span(net_ref.span)
                .with_help(
                    "declare at least one `RoGrid.event`, `RoGrid.unreliable`, `RoGrid.request`, `RoGrid.state`, `RoGrid.playerState`, `RoGrid.publicMap`, or `RoGrid.privateMap` in that module, or remove the `@net/*` import",
                ),
            );
        }
    }

    let mut world_data = match world::load_world_data(project_root, config) {
        Ok(w) => w,
        Err(diag) => {
            diagnostics.push(diag);
            world::WorldData::default()
        }
    };
    if config.is_multi_place() {
        match world::load_union_world_tags(project_root, config) {
            Ok((union_tags, warnings)) => {
                world_data.tags = union_tags;
                for w in warnings {
                    if !world_data.warnings.contains(&w) {
                        world_data.warnings.push(w);
                    }
                }
            }
            Err(diag) => {
                diagnostics.push(diag);
            }
        }
    }

    // Pass 4: Resolve compile-time wire mode (`standard` or `buffer`) and reliable batching per endpoint,
    // validating buffer-wire constraints on buffer endpoints and explicitly batched endpoints.
    let wire = force_wire_override.unwrap_or(config.network.wire);
    let project_batch = if wire == WireEncoding::Standard {
        BatchMode::Off
    } else {
        config.network.batch
    };
    for m in &mut modules {
        for ep in &mut m.endpoints {
            ep.wire = resolve_endpoint_wire(ep, config.network.wire, force_wire_override);
            let mut validated_buffer_wire = false;
            if ep.wire == EndpointWire::Buffer {
                validate_endpoint_buffer_wire_types(ep, &m.source_file, &mut diagnostics);
                validated_buffer_wire = true;
            }
            if project_batch == BatchMode::Auto
                && ep.kind != EndpointKind::Unreliable
                && ep.options.batch != Some(false)
            {
                let codable = ep.params.iter().all(|p| !p.ty.has_unsupported_buffer_key())
                    && ep
                        .return_type
                        .as_ref()
                        .is_none_or(|t| !t.has_unsupported_buffer_key());
                if codable {
                    ep.batched = true;
                } else if ep.options.batch == Some(true) {
                    if !validated_buffer_wire {
                        validate_endpoint_buffer_wire_types(ep, &m.source_file, &mut diagnostics);
                    }
                } else {
                    ep.batched = false;
                }
            } else {
                ep.batched = false;
            }
        }
    }

    if diagnostics.iter().any(Diagnostic::is_error) {
        return Err(diagnostics);
    }

    let max_packet_bytes = config.network.max_packet_bytes;
    let max_batch_messages = config.network.max_batch_messages;
    let binary_state_wire = wire != WireEncoding::Standard;
    let reliable_batch = project_batch == BatchMode::Auto;
    let revision = ProjectIR::compute_revision_v2(
        &modules,
        max_packet_bytes,
        binary_state_wire,
        reliable_batch,
        max_batch_messages,
    );
    Ok(ProjectIR {
        project_name: config.project.name.clone(),
        project_root: project_root.to_path_buf(),
        place_id: None,
        modules,
        wire,
        batch: project_batch,
        max_packet_bytes,
        max_batch_messages,
        revision,
        world: world_data,
    })
}

fn validate_endpoint_buffer_wire_types(
    ep: &EndpointDef,
    source_file: &Path,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for p in &ep.params {
        validate_buffer_wire_type(&p.ty, source_file, ep.line, &ep.name, diagnostics);
    }
    if let Some(ret) = &ep.return_type {
        validate_buffer_wire_type(ret, source_file, ep.line, &ep.name, diagnostics);
    }
}

fn validate_buffer_wire_type(
    ty: &TypeIR,
    source_file: &Path,
    line: usize,
    endpoint_name: &str,
    diagnostics: &mut Vec<Diagnostic>,
) {
    match ty {
        TypeIR::Optional(inner) | TypeIR::Array(inner) => {
            validate_buffer_wire_type(inner, source_file, line, endpoint_name, diagnostics);
        }
        TypeIR::Map { key, value } => {
            if key.is_unusable_buffer_map_key() {
                diagnostics.push(
                    Diagnostic::error(
                        codes::TYPE_UNSUPPORTED,
                        format!(
                            "endpoint `{endpoint_name}` uses a table map key (`{}`) which is not supported with `network.wire = \"buffer\"`",
                            key.to_luau_type()
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(SourceSpan::new(line, 1, 1))
                    .with_help(
                        "use string, number, boolean, Enum, or Instance map keys, or send an array of `{ key, value }` records instead",
                    ),
                );
            }
            validate_buffer_wire_type(key, source_file, line, endpoint_name, diagnostics);
            validate_buffer_wire_type(value, source_file, line, endpoint_name, diagnostics);
        }
        TypeIR::Record(fields) => {
            for f in fields {
                validate_buffer_wire_type(&f.ty, source_file, line, endpoint_name, diagnostics);
            }
        }
        TypeIR::Union(variants) => {
            for v in variants {
                validate_buffer_wire_type(v, source_file, line, endpoint_name, diagnostics);
            }
        }
        _ => {}
    }
}

fn inspect_top_level_return(ast: &Ast) -> (bool, Option<String>, bool) {
    let Some(LastStmt::Return(ret)) = ast.nodes().last_stmt() else {
        return (false, None, false);
    };
    let Some(first_expr) = ret.returns().iter().next() else {
        return (true, None, false);
    };
    match first_expr {
        Expression::Var(Var::Name(tok)) => (true, Some(extract_ident(tok)), false),
        Expression::TableConstructor(_) => (true, None, true),
        _ => (true, None, false),
    }
}

/// Finds every `RoGrid.*` and `<DataStoreAdapter>.store(...)` call or indirect/colon/bracket use
/// in a single AST pass so dynamic, misplaced, or indirect calls are ALWAYS caught with
/// `api/malformed-call` instead of silently ignored.
struct RoGridCallCollector<'a> {
    alias: Option<&'a str>,
    ds_aliases: &'a [(String, DataStoreAdapter)],
    calls: Vec<(usize, SourceSpan, String)>,
    ds_store_calls: Vec<(usize, SourceSpan, String)>,
    indirect_uses: Vec<(SourceSpan, String, &'static str)>,
}

const ROGRID_DECLARATION_METHODS: &[&str] = &[
    "event",
    "unreliable",
    "request",
    "checks",
    "state",
    "playerState",
    "savedState",
    "mirrorState",
    "publicMap",
    "privateMap",
    "tag",
    "onPlayer",
];

impl<'a> Visitor for RoGridCallCollector<'a> {
    fn visit_function_call(&mut self, call: &FunctionCall) {
        if let Some(rogrid_alias) = self.alias {
            if let Some((method_name, span)) = match_rogrid_call_head(call, rogrid_alias) {
                // `RoGrid.flush()`, `RoGrid.onLeave(player, resource)`, and `RoGrid.detach(player)` are runtime helpers callable anywhere.
                if method_name == "flush" || method_name == "onLeave" || method_name == "detach" {
                    return;
                }
                let start_byte = call.range().map(|(s, _)| s.bytes()).unwrap_or(0);
                self.calls.push((start_byte, span, method_name));
                return;
            }
            if let Prefix::Name(prefix_tok) = call.prefix()
                && extract_ident(prefix_tok) == rogrid_alias
            {
                let span = node_span(call).unwrap_or_else(|| token_span(prefix_tok));
                match call.suffixes().next() {
                    Some(Suffix::Index(Index::Brackets { .. })) => {
                        self.indirect_uses.push((
                            span,
                            format!("bracket-indexing `{rogrid_alias}[...]` is not supported"),
                            "call `RoGrid.<method>(...)` directly with dot syntax at module top level",
                        ));
                    }
                    Some(Suffix::Call(_)) => {
                        self.indirect_uses.push((
                            span,
                            format!("cannot call `{rogrid_alias}(...)` directly"),
                            "call a specific method such as `RoGrid.event(...)` or `RoGrid.checks({ ... })`",
                        ));
                    }
                    _ => {}
                }
                return;
            }
        }

        if let Prefix::Name(prefix_tok) = call.prefix() {
            let ident = extract_ident(prefix_tok);
            if self.ds_aliases.iter().any(|(a, _)| a == &ident) {
                let span = node_span(call).unwrap_or_else(|| token_span(prefix_tok));
                if let Some((method_name, head_span)) = match_rogrid_call_head(call, &ident) {
                    if method_name == "store" {
                        let start_byte = call.range().map(|(s, _)| s.bytes()).unwrap_or(0);
                        self.ds_store_calls.push((start_byte, head_span, ident));
                    }
                    return;
                }
                match call.suffixes().next() {
                    Some(Suffix::Index(Index::Brackets { .. })) => {
                        self.indirect_uses.push((
                            span,
                            format!("bracket-indexing `{ident}[...]` is not supported"),
                            "call `<Adapter>.store(...)` directly with dot syntax on the returned module table",
                        ));
                    }
                    Some(Suffix::Call(Call::MethodCall(method_call)))
                        if extract_ident(method_call.name()) == "store" =>
                    {
                        self.indirect_uses.push((
                            span,
                            format!("use `{ident}.store(...)` with a dot (.), not a colon (:)"),
                            "declare DataStore-backed state with dot syntax: `return { profile = Adapter.store(\"PlayerData_v1\", { ... }) }`",
                        ));
                    }
                    _ => {}
                }
            }
        }
    }

    fn visit_var_expression(&mut self, var: &VarExpression) {
        let Prefix::Name(prefix_tok) = var.prefix() else {
            return;
        };
        let ident = extract_ident(prefix_tok);
        let span = node_span(var).unwrap_or_else(|| token_span(prefix_tok));

        if self.alias == Some(ident.as_str()) {
            match var.suffixes().next() {
                Some(Suffix::Index(Index::Brackets { .. })) => {
                    self.indirect_uses.push((
                        span,
                        format!("bracket-indexing `{ident}[...]` is not supported"),
                        "call `RoGrid.<method>(...)` directly with dot syntax at module top level",
                    ));
                }
                Some(Suffix::Index(Index::Dot { name, .. })) => {
                    let field = extract_ident(name);
                    if ROGRID_DECLARATION_METHODS.contains(&field.as_str()) {
                        self.indirect_uses.push((
                            span,
                            format!(
                                "cannot reference `{ident}.{field}` as a value or pass it indirectly"
                            ),
                            "call `RoGrid.<method>(...)` directly at module top level instead of aliasing or wrapping it",
                        ));
                    }
                }
                _ => {}
            }
            return;
        }

        if self.ds_aliases.iter().any(|(a, _)| a == &ident) {
            match var.suffixes().next() {
                Some(Suffix::Index(Index::Brackets { .. })) => {
                    self.indirect_uses.push((
                        span,
                        format!("bracket-indexing `{ident}[...]` is not supported"),
                        "call `<Adapter>.store(...)` directly with dot syntax on the returned module table",
                    ));
                }
                Some(Suffix::Index(Index::Dot { name, .. })) if extract_ident(name) == "store" => {
                    self.indirect_uses.push((
                        span,
                        format!(
                            "cannot reference `{ident}.store` as a value or pass it indirectly"
                        ),
                        "call `<Adapter>.store(...)` directly on the returned module table instead of aliasing or wrapping it",
                    ));
                }
                _ => {}
            }
        }
    }

    fn visit_expression(&mut self, expr: &Expression) {
        let Expression::Var(Var::Name(tok)) = expr else {
            return;
        };
        let ident = extract_ident(tok);
        if self.alias == Some(ident.as_str()) {
            self.indirect_uses.push((
                token_span(tok),
                format!("cannot alias or pass `{ident}` as a value"),
                "call `RoGrid.<method>(...)` directly on the imported `@rogrid` binding",
            ));
        } else if self.ds_aliases.iter().any(|(a, _)| a == &ident) {
            self.indirect_uses.push((
                token_span(tok),
                format!("cannot alias or pass `{ident}` as a value"),
                "call `<Adapter>.store(...)` or `<Adapter>.bind(...)` directly on the imported `@rogrid/*` binding",
            ));
        }
    }
}

/// Tracks any reference to a candidate local table outside direct `RoGrid` check positions
/// (or read-only `unpack` / `table.unpack` calls) so aliased, parenthesized, or mutated locals
/// safely fall back to runtime validation instead of emitting a stale static check count.
struct LocalTableMutationScanner<'a> {
    candidate_names: &'a HashSet<String>,
    allowed_var_bytes: HashSet<usize>,
    mutated: HashSet<String>,
}

impl<'a> Visitor for LocalTableMutationScanner<'a> {
    fn visit_assignment(&mut self, assign: &Assignment) {
        for var in assign.variables().iter() {
            match var {
                Var::Name(tok) => {
                    let name = extract_ident(tok);
                    if self.candidate_names.contains(&name) {
                        self.mutated.insert(name);
                    }
                }
                Var::Expression(ve) => {
                    if let Prefix::Name(tok) = ve.prefix() {
                        let name = extract_ident(tok);
                        if self.candidate_names.contains(&name) {
                            self.mutated.insert(name);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn visit_var_expression(&mut self, ve: &VarExpression) {
        if let Prefix::Name(tok) = ve.prefix() {
            let name = extract_ident(tok);
            if self.candidate_names.contains(&name) {
                self.mutated.insert(name);
            }
        }
    }

    fn visit_function_call(&mut self, call: &FunctionCall) {
        if is_unpack_call(call) {
            for suffix in call.suffixes() {
                if let Suffix::Call(Call::AnonymousCall(args)) = suffix
                    && let FunctionArgs::Parentheses { arguments, .. } = &**args
                    && let Some(Expression::Var(Var::Name(tok))) = arguments.iter().next()
                {
                    self.allowed_var_bytes
                        .insert(tok.token().start_position().bytes());
                }
            }
        }
    }

    fn visit_expression(&mut self, expr: &Expression) {
        if let Expression::Var(Var::Name(tok)) = expr {
            let name = extract_ident(tok);
            if self.candidate_names.contains(&name)
                && !self
                    .allowed_var_bytes
                    .contains(&tok.token().start_position().bytes())
            {
                self.mutated.insert(name);
            }
        }
    }
}

fn match_rogrid_call_head(call: &FunctionCall, alias: &str) -> Option<(String, SourceSpan)> {
    let Prefix::Name(prefix_tok) = call.prefix() else {
        return None;
    };
    if extract_ident(prefix_tok) != alias {
        return None;
    }
    let mut suffixes = call.suffixes();
    let Some(Suffix::Index(Index::Dot { name, .. })) = suffixes.next() else {
        return None;
    };
    let Some(Suffix::Call(Call::AnonymousCall(_))) = suffixes.next() else {
        return None;
    };
    let span = node_span(call).unwrap_or_else(|| token_span(prefix_tok));
    Some((extract_ident(name), span))
}

fn extract_rogrid_call_args<'a>(
    call: &'a FunctionCall,
    alias: &str,
) -> Option<(String, &'a FunctionArgs)> {
    let Prefix::Name(prefix_tok) = call.prefix() else {
        return None;
    };
    if extract_ident(prefix_tok) != alias {
        return None;
    }
    let mut suffixes = call.suffixes();
    let Some(Suffix::Index(Index::Dot { name, .. })) = suffixes.next() else {
        return None;
    };
    let Some(Suffix::Call(Call::AnonymousCall(args))) = suffixes.next() else {
        return None;
    };
    // Reject chained calls like `RoGrid.event(...):something()`
    if suffixes.next().is_some() {
        return None;
    }
    Some((extract_ident(name), args))
}

struct ModuleDeclarations {
    endpoints: Vec<EndpointDef>,
    has_module_checks: bool,
    inline_module_check_count: Option<usize>,
    inline_module_check_labels: Option<Vec<String>>,
    states: Vec<StateDef>,
    tags: Vec<TagBindingDef>,
    has_player_hooks: bool,
    type_imports: BTreeMap<String, String>,
    diagnostics: Vec<Diagnostic>,
}

fn extract_datastore_store_call<'a>(
    call: &'a FunctionCall,
    ds_aliases: &'a [(String, DataStoreAdapter)],
) -> Option<(DataStoreAdapter, &'a str, &'a FunctionArgs)> {
    for (alias, adapter) in ds_aliases {
        if let Some((method_name, args)) = extract_rogrid_call_args(call, alias)
            && method_name == "store"
        {
            return Some((*adapter, alias.as_str(), args));
        }
    }
    None
}

enum CandidateCall<'a> {
    RoGrid {
        call: &'a FunctionCall,
        method_name: String,
        func_args: &'a FunctionArgs,
    },
    DataStore {
        adapter: DataStoreAdapter,
        alias: &'a str,
        call: &'a FunctionCall,
        func_args: &'a FunctionArgs,
    },
}

fn extract_module_declarations(
    pf: &ParsedFile,
    type_index: &TypeIndex,
    project_root: &Path,
    config: &RoGridConfig,
) -> ModuleDeclarations {
    let rogrid_alias = pf.rogrid_alias.as_deref();
    let ds_aliases = &pf.datastore_aliases;
    let mut endpoints = Vec::new();
    let mut has_module_checks = false;
    let mut inline_module_check_count: Option<usize> = None;
    let mut inline_module_check_labels: Option<Vec<String>> = None;
    let mut states = Vec::new();
    let mut tags = Vec::new();
    let mut used_imports = BTreeMap::new();
    let mut diagnostics = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();
    let mut recognized_call_bytes: HashSet<usize> = HashSet::new();

    // Candidate static endpoint/state declarations: (export_name, candidate_call)
    let mut candidates: Vec<(String, CandidateCall<'_>)> = Vec::new();
    // Candidate top-level `RoGrid.tag(...)` calls
    let mut tag_candidates: Vec<&FunctionCall> = Vec::new();
    // Candidate top-level `RoGrid.onPlayer(...)` calls
    let mut on_player_candidates: Vec<&FunctionCall> = Vec::new();
    // Candidate top-level `RoGrid.checks({ ... })` calls
    let mut checks_candidates: Vec<&FunctionCall> = Vec::new();
    // Candidate same-file top-level local table literals (for M2 check count resolution)
    let mut local_table_candidates: HashMap<String, &TableConstructor> = HashMap::new();
    let mut poisoned_local_tables: HashSet<String> = HashSet::new();
    // Candidate same-file top-level local defaults (`local DEFAULTS = { ... }` / `local DEFAULTS: T = { ... }`)
    // Tuple is (def_end_byte, optional type specifier, initializer expr).
    let mut local_const_defs: HashMap<
        String,
        (
            usize,
            Option<&full_moon::ast::luau::TypeSpecifier>,
            &Expression,
        ),
    > = HashMap::new();
    let mut poisoned_local_consts: HashSet<String> = HashSet::new();

    // Form 1: `<ReturnedTable>.<endpointName> = RoGrid.<kind>(...)` or `<Adapter>.store(...)`
    for stmt in pf.ast.nodes().stmts() {
        match stmt {
            Stmt::Assignment(assign) => {
                let vars: Vec<_> = assign.variables().iter().collect();
                for var in &vars {
                    match var {
                        Var::Name(tok) => {
                            poisoned_local_consts.insert(extract_ident(tok));
                        }
                        Var::Expression(var_expr) => {
                            if let Prefix::Name(tok) = var_expr.prefix() {
                                poisoned_local_consts.insert(extract_ident(tok));
                            }
                        }
                        _ => {}
                    }
                }
                let exprs: Vec<_> = assign.expressions().iter().collect();
                if vars.len() == 1
                    && exprs.len() == 1
                    && let (Var::Expression(var_expr), Expression::FunctionCall(call)) =
                        (vars[0], exprs[0])
                    && let Some((table_name, field_name)) = extract_simple_table_field(var_expr)
                {
                    let matched_candidate = if let Some((method_name, func_args)) =
                        rogrid_alias.and_then(|a| extract_rogrid_call_args(call, a))
                    {
                        Some(CandidateCall::RoGrid {
                            call,
                            method_name,
                            func_args,
                        })
                    } else if let Some((adapter, alias, func_args)) =
                        extract_datastore_store_call(call, ds_aliases)
                    {
                        Some(CandidateCall::DataStore {
                            adapter,
                            alias,
                            call,
                            func_args,
                        })
                    } else {
                        None
                    };
                    if let Some(cand) = matched_candidate {
                        if pf.returned_ident.as_deref() == Some(table_name.as_str()) {
                            if let Some((start, _)) = call.range() {
                                recognized_call_bytes.insert(start.bytes());
                            }
                            candidates.push((field_name, cand));
                        } else {
                            if let Some((start, _)) = call.range() {
                                recognized_call_bytes.insert(start.bytes());
                            }
                            let mut d = Diagnostic::error(
                                codes::API_UNRETURNED_TABLE,
                                format!(
                                    "endpoint `{table_name}.{field_name}` is assigned to `{table_name}`, which is not the returned module table"
                                ),
                            )
                            .with_file(pf.source_file.clone())
                            .with_help(format!("return `{table_name}` at the bottom of the module"));
                            if let Some(span) = node_span(call) {
                                d = d.with_span(span);
                            }
                            diagnostics.push(d);
                        }
                    }
                }
            }
            // Form 2: `local <ReturnedTable> = { foo = RoGrid.event(...) }`
            Stmt::LocalAssignment(assign) => {
                let names: Vec<_> = assign.names().iter().collect();
                let exprs: Vec<_> = assign.expressions().iter().collect();
                if names.len() == 1 && exprs.len() == 1 {
                    let local_name = extract_ident(names[0]);
                    let type_spec = assign.type_specifiers().next().flatten();
                    let def_end = assign.range().map(|(_, e)| e.bytes()).unwrap_or(0);
                    if local_const_defs
                        .insert(local_name.clone(), (def_end, type_spec, exprs[0]))
                        .is_some()
                    {
                        poisoned_local_consts.insert(local_name.clone());
                    }
                    if pf.returned_ident.as_deref() == Some(local_name.as_str())
                        && let Expression::TableConstructor(tbl) = exprs[0]
                    {
                        collect_table_constructor_endpoints(
                            tbl,
                            rogrid_alias,
                            ds_aliases,
                            &mut recognized_call_bytes,
                            &mut candidates,
                        );
                    } else if let Some(tbl) = extract_static_table_literal(exprs[0]) {
                        if local_table_candidates
                            .insert(local_name.clone(), tbl)
                            .is_some()
                        {
                            poisoned_local_tables.insert(local_name);
                        }
                    } else {
                        poisoned_local_tables.insert(local_name);
                    }
                } else {
                    for n in names {
                        let ident = extract_ident(n);
                        poisoned_local_tables.insert(ident.clone());
                        poisoned_local_consts.insert(ident);
                    }
                }
            }
            // Form 4: Top-level `RoGrid.tag("TagName", ...)`, `RoGrid.onPlayer(...)`, and `RoGrid.checks({ ... })`
            Stmt::FunctionCall(call) => {
                if let Some(alias) = rogrid_alias
                    && let Some((method_name, _)) = extract_rogrid_call_args(call, alias)
                {
                    if method_name == "tag" {
                        if let Some((start, _)) = call.range() {
                            recognized_call_bytes.insert(start.bytes());
                        }
                        tag_candidates.push(call);
                    } else if method_name == "onPlayer" {
                        if let Some((start, _)) = call.range() {
                            recognized_call_bytes.insert(start.bytes());
                        }
                        on_player_candidates.push(call);
                    } else if method_name == "checks" {
                        if let Some((start, _)) = call.range() {
                            recognized_call_bytes.insert(start.bytes());
                        }
                        checks_candidates.push(call);
                    }
                }
            }
            _ => {}
        }
    }

    // Form 3: `return { foo = RoGrid.event(...) }` or `return { profile = ProfileStore.store(...) }`
    if pf.returns_inline_table
        && let Some(LastStmt::Return(ret)) = pf.ast.nodes().last_stmt()
        && let Some(Expression::TableConstructor(tbl)) = ret.returns().iter().next()
    {
        collect_table_constructor_endpoints(
            tbl,
            rogrid_alias,
            ds_aliases,
            &mut recognized_call_bytes,
            &mut candidates,
        );
    }

    // Walk the ENTIRE AST once to catch ANY unrecognized/dynamic/nested/indirect `RoGrid` or `<Adapter>.store` use!
    let mut collector = RoGridCallCollector {
        alias: rogrid_alias,
        ds_aliases,
        calls: Vec::new(),
        ds_store_calls: Vec::new(),
        indirect_uses: Vec::new(),
    };
    collector.visit_ast(&pf.ast);

    for (span, msg, help) in collector.indirect_uses {
        diagnostics.push(
            Diagnostic::error(codes::API_MALFORMED_CALL, msg)
                .with_file(pf.source_file.clone())
                .with_span(span)
                .with_help(help),
        );
    }

    for (start_byte, span, method_name) in collector.calls {
        if recognized_call_bytes.contains(&start_byte) {
            continue;
        }
        let (msg, help) = match method_name.as_str() {
            "state" => (
                "dynamic or non-top-level `RoGrid.state(...)` call is not allowed".to_string(),
                "declare global state at module top level as `<Module>.state = RoGrid.state({ ... })`, or use `RoGrid.playerState({ ... })` at module top level for per-player state",
            ),
            "playerState" => (
                "dynamic or non-top-level `RoGrid.playerState(...)` call is not allowed"
                    .to_string(),
                "declare per-player state statically at module top level as `<Module>.data = RoGrid.playerState({ ... })`",
            ),
            "savedState" => (
                "dynamic or non-top-level `RoGrid.savedState(...)` call is not allowed".to_string(),
                "declare saved per-player state statically at module top level as `<Module>.data = RoGrid.savedState(DEFAULTS)`",
            ),
            "mirrorState" => (
                "dynamic or non-top-level `RoGrid.mirrorState(...)` call is not allowed"
                    .to_string(),
                "declare mirrored per-player state statically at module top level as `<Module>.data = RoGrid.mirrorState(DEFAULTS)`",
            ),
            "publicMap" => (
                "dynamic or non-top-level `RoGrid.publicMap(...)` call is not allowed".to_string(),
                "declare a public state map statically at module top level as `<Module>.stats = RoGrid.publicMap(\"Player\", { kills = 0 })`",
            ),
            "privateMap" => (
                "dynamic or non-top-level `RoGrid.privateMap(...)` call is not allowed".to_string(),
                "declare a private state map statically at module top level as `<Module>.plans = RoGrid.privateMap(\"string\", { target = \"\" })`",
            ),
            "checks" => (
                "dynamic or non-top-level `RoGrid.checks(...)` call is not allowed".to_string(),
                "declare module-wide server checks once at module top level as `RoGrid.checks({ myCheck })`, or pass `{ checks = { myCheck } }` on an individual endpoint",
            ),
            "onPlayer" => (
                "dynamic or non-top-level `RoGrid.onPlayer(...)` call is not allowed".to_string(),
                "declare player lifecycle hooks at module top level as `RoGrid.onPlayer(function(player: Player) ... end)`",
            ),
            "event" | "unreliable" | "request" | "tag" => (
                format!("dynamic or non-top-level `RoGrid.{method_name}(...)` call is not allowed"),
                "declare endpoints/state statically at module top level on the returned module table, or tags/hooks/checks at top level as `RoGrid.tag(...)` / `RoGrid.onPlayer(...)` / `RoGrid.checks({ ... })`",
            ),
            other => (
                format!("unknown `RoGrid.{other}(...)` call"),
                "use `RoGrid.event`, `RoGrid.unreliable`, `RoGrid.request`, `RoGrid.checks`, `RoGrid.state`, `RoGrid.playerState`, `RoGrid.savedState`, `RoGrid.mirrorState`, `RoGrid.publicMap`, `RoGrid.privateMap`, `RoGrid.tag`, `RoGrid.onPlayer`, `RoGrid.onLeave`, `RoGrid.detach`, or `RoGrid.flush`",
            ),
        };
        diagnostics.push(
            Diagnostic::error(codes::API_MALFORMED_CALL, msg)
                .with_file(pf.source_file.clone())
                .with_span(span)
                .with_help(help),
        );
    }

    for (start_byte, span, alias) in collector.ds_store_calls {
        if recognized_call_bytes.contains(&start_byte) {
            continue;
        }
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                format!("dynamic or non-top-level `{alias}.store(...)` call is not allowed"),
            )
            .with_file(pf.source_file.clone())
            .with_span(span)
            .with_help(format!(
                "declare a replicated DataStore statically on the returned module table, e.g. `return {{ profile = {alias}.store(\"PlayerData_v1\", {{ ... }}) }}`"
            )),
        );
    }

    // Filter out any local table literal that is shadowed, reassigned, aliased, or referenced
    // anywhere outside direct `RoGrid.checks(X)` / `{ checks = X }` positions (or `table.unpack`).
    let candidate_names: HashSet<String> = local_table_candidates
        .keys()
        .filter(|k| !poisoned_local_tables.contains(*k))
        .cloned()
        .collect();
    let mut allowed_var_bytes: HashSet<usize> = HashSet::new();
    if let Some(alias) = rogrid_alias {
        for call in &checks_candidates {
            if let Some((_, FunctionArgs::Parentheses { arguments, .. })) =
                extract_rogrid_call_args(call, alias)
                && arguments.len() == 1
                && let Some(Expression::Var(Var::Name(tok))) = arguments.iter().next()
            {
                allowed_var_bytes.insert(tok.token().start_position().bytes());
            }
        }
        for (_, cand) in &candidates {
            if let CandidateCall::RoGrid {
                func_args: FunctionArgs::Parentheses { arguments, .. },
                ..
            } = cand
                && let Some(Expression::TableConstructor(opts_tbl)) = arguments.iter().nth(1)
            {
                for field in opts_tbl.fields().iter() {
                    if let Field::NameKey { key, value, .. } = field
                        && extract_ident(key) == "checks"
                        && let Expression::Var(Var::Name(tok)) = value.as_ref()
                    {
                        allowed_var_bytes.insert(tok.token().start_position().bytes());
                    }
                }
            }
        }
    }
    let mut mutation_scanner = LocalTableMutationScanner {
        candidate_names: &candidate_names,
        allowed_var_bytes,
        mutated: HashSet::new(),
    };
    if !candidate_names.is_empty() {
        mutation_scanner.visit_ast(&pf.ast);
    }
    let immutable_local_tables: HashMap<String, &TableConstructor> = local_table_candidates
        .into_iter()
        .filter(|(k, _)| {
            !poisoned_local_tables.contains(k) && !mutation_scanner.mutated.contains(k)
        })
        .collect();

    // Validate top-level `RoGrid.checks({ ... })` declarations
    let mut first_module_checks_span: Option<SourceSpan> = None;
    for (idx, call) in checks_candidates.iter().enumerate() {
        let call_span = node_span(call).unwrap_or_else(|| SourceSpan::new(1, 1, 1));
        if pf.realm != Realm::Server {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_DISALLOWED_REALM,
                    format!(
                        "`RoGrid.checks(...)` is only allowed in `src/server/`, not `src/{}/`",
                        pf.realm.as_str()
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span)
                .with_help("server checks protect client-to-server handlers inside `src/server/`"),
            );
            continue;
        }
        if idx > 0 {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_MALFORMED_CALL,
                    "duplicate `RoGrid.checks(...)` call in the same module",
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span)
                .with_help("combine module-wide checks into a single `RoGrid.checks({ checkA, checkB })` call"),
            );
            continue;
        }
        let Some((_, func_args)) = rogrid_alias.and_then(|a| extract_rogrid_call_args(call, a))
        else {
            continue;
        };
        let list_result = match func_args {
            FunctionArgs::Parentheses { arguments, .. } => {
                let arg_list: Vec<&Expression> = arguments.iter().collect();
                if arg_list.len() != 1 {
                    Err(Diagnostic::error(
                        codes::API_MALFORMED_CALL,
                        format!(
                            "`RoGrid.checks` expects 1 argument (a list of check functions), found {}",
                            arg_list.len()
                        ),
                    )
                    .with_file(pf.source_file.clone())
                    .with_span(call_span)
                    .with_help("call `RoGrid.checks({ checkA, checkB })`"))
                } else {
                    validate_checks_expr(
                        arg_list[0],
                        &immutable_local_tables,
                        &pf.source_file,
                        call_span,
                    )
                }
            }
            FunctionArgs::TableConstructor(tbl) => {
                validate_checks_table_constructor(tbl, &pf.source_file, call_span)
            }
            _ => Err(Diagnostic::error(
                codes::API_MALFORMED_CALL,
                "`RoGrid.checks` must be called with a list of check functions: `RoGrid.checks({ myCheck })`",
            )
            .with_file(pf.source_file.clone())
            .with_span(call_span)),
        };

        match list_result {
            Ok((inline_count, inline_labels)) => {
                has_module_checks = true;
                inline_module_check_count = inline_count;
                inline_module_check_labels = inline_labels;
                first_module_checks_span = Some(call_span);
            }
            Err(diag) => diagnostics.push(diag),
        }
    }

    // Validate top-level `RoGrid.onPlayer(...)` declarations
    let mut has_player_hooks = false;
    for call in on_player_candidates {
        let call_span = node_span(call).unwrap_or_else(|| SourceSpan::new(1, 1, 1));
        if matches!(pf.realm, Realm::Shared | Realm::First) {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_DISALLOWED_REALM,
                    format!(
                        "cannot declare `RoGrid.onPlayer` inside `src/{}/`",
                        pf.realm.as_str()
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span)
                .with_help("move player lifecycle hooks into `src/server/` or `src/client/`"),
            );
            continue;
        }

        let Some((_, FunctionArgs::Parentheses { arguments, .. })) =
            rogrid_alias.and_then(|a| extract_rogrid_call_args(call, a))
        else {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_MALFORMED_CALL,
                    "`RoGrid.onPlayer` must be called with parentheses: `RoGrid.onPlayer(function(player: Player) ... end)`",
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span),
            );
            continue;
        };

        let arg_count = arguments.len();
        if arg_count != 1 {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_MALFORMED_CALL,
                    format!(
                        "`RoGrid.onPlayer` expects 1 argument (handler function), found {arg_count}"
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span),
            );
            continue;
        }

        has_player_hooks = true;
    }

    // Validate top-level `RoGrid.tag(...)` declarations
    let current_key = (pf.scope.clone(), pf.realm, pf.module_path.clone());
    for call in tag_candidates {
        let call_span = node_span(call).unwrap_or_else(|| SourceSpan::new(1, 1, 1));
        if matches!(pf.realm, Realm::Shared | Realm::First) {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_DISALLOWED_REALM,
                    format!(
                        "cannot declare `RoGrid.tag` inside `src/{}/`",
                        pf.realm.as_str()
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span)
                .with_help("move tag behavior modules into `src/server/` or `src/client/`"),
            );
            continue;
        }

        let Some((_, FunctionArgs::Parentheses { arguments, .. })) =
            rogrid_alias.and_then(|a| extract_rogrid_call_args(call, a))
        else {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_MALFORMED_CALL,
                    "`RoGrid.tag` must be called with parentheses: `RoGrid.tag(\"TagName\", function(inst: Model) ... end)`",
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span),
            );
            continue;
        };

        let arg_list: Vec<&Expression> = arguments.iter().collect();
        if arg_list.len() != 2 {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_MALFORMED_CALL,
                    format!(
                        "`RoGrid.tag` expects 2 arguments (tag name string literal and inline handler function), found {}",
                        arg_list.len()
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span),
            );
            continue;
        }

        let tag_name = match arg_list[0] {
            Expression::String(tok) => unquote_string_token(tok).unwrap_or_default(),
            _ => {
                diagnostics.push(
                    Diagnostic::error(
                        codes::API_MALFORMED_CALL,
                        "`RoGrid.tag` first argument must be a static string literal (e.g. `\"Door\"`)",
                    )
                    .with_file(pf.source_file.clone())
                    .with_span(node_span(arg_list[0]).unwrap_or(call_span)),
                );
                continue;
            }
        };

        if tag_name.trim().is_empty() {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_MALFORMED_CALL,
                    "`RoGrid.tag` tag name cannot be empty",
                )
                .with_file(pf.source_file.clone())
                .with_span(node_span(arg_list[0]).unwrap_or(call_span)),
            );
            continue;
        }

        let func_body: &FunctionBody = match arg_list[1] {
            Expression::Function(f) => f.body(),
            _ => {
                diagnostics.push(
                    Diagnostic::error(
                        codes::API_MALFORMED_CALL,
                        "`RoGrid.tag` second argument must be an inline `function(instance: ...) ... end` literal",
                    )
                    .with_file(pf.source_file.clone())
                    .with_span(node_span(arg_list[1]).unwrap_or(call_span)),
                );
                continue;
            }
        };

        // Optional: inspect first parameter's type annotation to extract expected Roblox Instance class
        let raw_params: Vec<&Parameter> = func_body.parameters().iter().collect();
        let raw_types: Vec<Option<&full_moon::ast::luau::TypeSpecifier>> =
            func_body.type_specifiers().collect();

        let mut expected_class: Option<String> = None;
        if let Some(Parameter::Name(name_tok)) = raw_params.first()
            && let Some(Some(type_spec)) = raw_types.first()
        {
            match resolve_type_info(
                type_index,
                &current_key,
                type_spec.type_info(),
                &pf.source_file,
            ) {
                Ok(res) => match res.ty {
                    TypeIR::RobloxInstance(cls) => expected_class = Some(cls),
                    other => {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::TYPE_UNSUPPORTED,
                                format!(
                                    "`RoGrid.tag(\"{tag_name}\", ...)` handler parameter must be a Roblox `Instance` class, found `{}`",
                                    other.to_luau_type()
                                ),
                            )
                            .with_file(pf.source_file.clone())
                            .with_span(token_span(name_tok))
                            .with_help("annotate with a Roblox Instance class such as `Model`, `BasePart`, or `Instance`"),
                        );
                        continue;
                    }
                },
                Err(diag) => {
                    diagnostics.push(diag);
                    continue;
                }
            }
        }

        tags.push(TagBindingDef {
            tag: tag_name,
            expected_class,
            line: call_span.line,
        });
    }

    // Validate each recognized static endpoint candidate
    let mut saw_endpoint_declaration = false;
    let server_packages_dir = project_root.join(config.resolved_server_packages_rel());
    let client_packages_dir = project_root.join(config.resolved_packages_rel());

    for (ep_name, cand) in candidates {
        let (method_name, func_args, call_span) = match cand {
            CandidateCall::DataStore {
                adapter,
                alias: ds_alias,
                call,
                func_args,
            } => {
                let call_span = node_span(call).unwrap_or_else(|| SourceSpan::new(1, 1, 1));
                if let Some(st) = validate_datastore_store_declaration(
                    pf,
                    &ep_name,
                    adapter,
                    ds_alias,
                    func_args,
                    call_span,
                    type_index,
                    &current_key,
                    &local_const_defs,
                    &poisoned_local_consts,
                    &server_packages_dir,
                    &client_packages_dir,
                    &mut seen_names,
                    &mut diagnostics,
                ) {
                    states.push(st);
                }
                continue;
            }
            CandidateCall::RoGrid {
                call,
                method_name,
                func_args,
            } => {
                let call_span = node_span(call).unwrap_or_else(|| SourceSpan::new(1, 1, 1));
                (method_name, func_args, call_span)
            }
        };

        // Dispatch `RoGrid.state`, `RoGrid.playerState`, `RoGrid.savedState`, `RoGrid.mirrorState`, `RoGrid.publicMap`, and `RoGrid.privateMap` declarations
        if matches!(
            method_name.as_str(),
            "state" | "playerState" | "savedState" | "mirrorState" | "publicMap" | "privateMap"
        ) {
            let state_kind = match method_name.as_str() {
                "state" => StateKind::Global,
                "playerState" => StateKind::Player,
                "savedState" => StateKind::SavedPlayer,
                "mirrorState" => StateKind::MirrorPlayer,
                "publicMap" => StateKind::PublicMap,
                "privateMap" => StateKind::PrivateMap,
                _ => unreachable!(),
            };
            if let Some(st) = validate_state_declaration(
                pf,
                &ep_name,
                state_kind,
                func_args,
                call_span,
                type_index,
                &current_key,
                &local_const_defs,
                &poisoned_local_consts,
                &mut seen_names,
                &mut diagnostics,
            ) {
                states.push(st);
            }
            continue;
        }

        let kind = match method_name.as_str() {
            "event" => EndpointKind::Event,
            "unreliable" => EndpointKind::Unreliable,
            "request" => EndpointKind::Request,
            other => {
                diagnostics.push(
                    Diagnostic::error(
                        codes::API_MALFORMED_CALL,
                        format!("unknown `RoGrid.{other}` declaration"),
                    )
                    .with_file(pf.source_file.clone())
                    .with_span(call_span)
                    .with_help(
                        "use `RoGrid.event`, `RoGrid.unreliable`, `RoGrid.request`, `RoGrid.state`, `RoGrid.playerState`, `RoGrid.savedState`, `RoGrid.mirrorState`, `RoGrid.publicMap`, or `RoGrid.privateMap`",
                    ),
                );
                continue;
            }
        };
        saw_endpoint_declaration = true;

        // Realm restrictions
        if matches!(pf.realm, Realm::Shared | Realm::First) {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_DISALLOWED_REALM,
                    format!(
                        "cannot declare `RoGrid.{method_name}` inside `src/{}/`",
                        pf.realm.as_str()
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span)
                .with_help("move endpoint modules into `src/server/` or `src/client/`"),
            );
            continue;
        }

        if pf.realm == Realm::Client && kind == EndpointKind::Request {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_DISALLOWED_REALM,
                    "`RoGrid.request` is disallowed on the client".to_string(),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span)
                .with_note(
                    "invoking a client from the server (`InvokeClient`) is a Roblox anti-pattern that can hang server threads indefinitely",
                )
                .with_help("use `RoGrid.event` on the client and respond with a server event if needed"),
            );
            continue;
        }

        if !seen_names.insert(ep_name.clone()) {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_DUPLICATE_NAME,
                    format!(
                        "duplicate endpoint `{ep_name}` in module `{}`",
                        pf.module_path
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span),
            );
            continue;
        }

        // Extract arguments: `(function(...) ... end [, { timeout = ... }])`
        let FunctionArgs::Parentheses { arguments, .. } = func_args else {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_MALFORMED_CALL,
                    format!("`RoGrid.{method_name}` must be called with parentheses"),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span),
            );
            continue;
        };

        let arg_list: Vec<&Expression> = arguments.iter().collect();
        if arg_list.is_empty() || arg_list.len() > 2 {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_MALFORMED_CALL,
                    format!(
                        "`RoGrid.{method_name}` expects a handler function (and optional server options table), found {} arguments",
                        arg_list.len()
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span),
            );
            continue;
        }

        let func_body: &FunctionBody = match arg_list[0] {
            Expression::Function(f) => f.body(),
            _ => {
                diagnostics.push(
                    Diagnostic::error(
                        codes::API_MALFORMED_CALL,
                        format!(
                            "`RoGrid.{method_name}` first argument must be an inline `function(...) ... end` literal"
                        ),
                    )
                    .with_file(pf.source_file.clone())
                    .with_span(call_span)
                    .with_help("inline the handler function so RoGrid can statically extract and validate its parameter types"),
                );
                continue;
            }
        };

        let mut options = EndpointOptions::default();
        if let Some(opt_expr) = arg_list.get(1) {
            match parse_options_table(
                opt_expr,
                pf.realm,
                kind,
                &immutable_local_tables,
                &pf.source_file,
                call_span,
            ) {
                Ok(parsed_opts) => options = parsed_opts,
                Err(diag) => {
                    diagnostics.push(diag);
                    continue;
                }
            }
        }

        // Disallow generic handler functions `<T>(...)`
        if func_body.generics().is_some() {
            diagnostics.push(
                Diagnostic::error(
                    codes::TYPE_UNSUPPORTED,
                    format!("generic handler function is not supported on endpoint `{ep_name}`"),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span),
            );
            continue;
        }

        // Inspect parameters & type annotations
        let raw_params: Vec<&Parameter> = func_body.parameters().iter().collect();
        let raw_types: Vec<Option<&full_moon::ast::luau::TypeSpecifier>> =
            func_body.type_specifiers().collect();

        let mut all_params: Vec<(String, TypeIR, String, SourceSpan)> = Vec::new();
        let mut param_failed = false;

        for (i, param) in raw_params.iter().enumerate() {
            match param {
                Parameter::Ellipsis(tok) => {
                    diagnostics.push(
                        Diagnostic::error(
                            codes::TYPE_UNSUPPORTED,
                            format!(
                                "variadic `...` parameter is not allowed in endpoint `{ep_name}`"
                            ),
                        )
                        .with_file(pf.source_file.clone())
                        .with_span(token_span(tok)),
                    );
                    param_failed = true;
                }
                Parameter::Name(name_tok) => {
                    let param_name = extract_ident(name_tok);
                    let p_span = token_span(name_tok);
                    let Some(type_spec) = raw_types.get(i).and_then(|t| *t) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::TYPE_UNSUPPORTED,
                                format!(
                                    "missing type annotation on parameter `{param_name}` of endpoint `{ep_name}`"
                                ),
                            )
                            .with_file(pf.source_file.clone())
                            .with_span(p_span)
                            .with_help(format!("annotate it explicitly, e.g. `{param_name}: boolean`")),
                        );
                        param_failed = true;
                        continue;
                    };

                    let type_info = type_spec.type_info();
                    match resolve_type_info(type_index, &current_key, type_info, &pf.source_file) {
                        Ok(res) => {
                            let raw_type_str = type_info.to_string();
                            let display_type =
                                if res.used_local_alias || raw_type_str.contains("--") {
                                    res.ty.to_luau_type()
                                } else {
                                    for (k, v) in res.used_shared_imports {
                                        used_imports.insert(k, v);
                                    }
                                    clean_type_display(&raw_type_str)
                                };
                            all_params.push((param_name, res.ty, display_type, p_span));
                        }
                        Err(diag) => {
                            diagnostics.push(diag);
                            param_failed = true;
                        }
                    }
                }
                _ => {
                    param_failed = true;
                }
            }
        }

        if param_failed {
            continue;
        }

        // Server endpoints MUST take `player: Player` as their first parameter.
        let wire_params: Vec<ParamDef> = if pf.realm == Realm::Server {
            let Some((first_name, first_ty, _, first_span)) = all_params.first() else {
                diagnostics.push(
                    Diagnostic::error(
                        codes::API_MISSING_PLAYER,
                        format!(
                            "server endpoint `{ep_name}` must declare `player: Player` as its first parameter"
                        ),
                    )
                    .with_file(pf.source_file.clone())
                    .with_span(call_span)
                    .with_help("add `player: Player` as the first parameter of the handler"),
                );
                continue;
            };
            if *first_ty != TypeIR::RobloxInstance("Player".to_string()) {
                diagnostics.push(
                    Diagnostic::error(
                        codes::API_MISSING_PLAYER,
                        format!(
                            "first parameter `{first_name}` of server endpoint `{ep_name}` must have type `Player` (found `{}`)",
                            first_ty.to_luau_type()
                        ),
                    )
                    .with_file(pf.source_file.clone())
                    .with_span(*first_span)
                    .with_help("change the first parameter to `player: Player`"),
                );
                continue;
            }
            all_params
                .into_iter()
                .skip(1)
                .map(|(name, ty, display_type, _)| ParamDef {
                    name,
                    ty,
                    display_type,
                })
                .collect()
        } else {
            all_params
                .into_iter()
                .map(|(name, ty, display_type, _)| ParamDef {
                    name,
                    ty,
                    display_type,
                })
                .collect()
        };

        // Return type annotation (required on `RoGrid.request`, ignored/optional on `event`/`unreliable`)
        let (return_type, return_display_type) = if kind == EndpointKind::Request {
            let Some(ret_spec) = func_body.return_type() else {
                diagnostics.push(
                    Diagnostic::error(
                        codes::TYPE_UNSUPPORTED,
                        format!(
                            "`RoGrid.request` endpoint `{ep_name}` must declare an explicit return type annotation"
                        ),
                    )
                    .with_file(pf.source_file.clone())
                    .with_span(call_span)
                    .with_help("add a return type annotation, e.g. `function(player: Player, ...): MyResult`"),
                );
                continue;
            };
            let ret_info = ret_spec.type_info();
            match resolve_type_info(type_index, &current_key, ret_info, &pf.source_file) {
                Ok(res) => {
                    let raw_type_str = ret_info.to_string();
                    let display = if res.used_local_alias || raw_type_str.contains("--") {
                        res.ty.to_luau_type()
                    } else {
                        for (k, v) in res.used_shared_imports {
                            used_imports.insert(k, v);
                        }
                        clean_type_display(&raw_type_str)
                    };
                    (Some(res.ty), Some(display))
                }
                Err(diag) => {
                    diagnostics.push(diag);
                    continue;
                }
            }
        } else {
            (None, None)
        };

        endpoints.push(EndpointDef {
            name: ep_name,
            kind,
            params: wire_params,
            return_type,
            return_display_type,
            options,
            wire: EndpointWire::Standard,
            batched: false,
            line: call_span.line,
        });
    }

    if has_module_checks && endpoints.is_empty() && !saw_endpoint_declaration {
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                "`RoGrid.checks(...)` has no effect in a module with no server endpoints",
            )
            .with_file(pf.source_file.clone())
            .with_span(first_module_checks_span.unwrap_or_else(|| SourceSpan::new(1, 1, 1)))
            .with_help("declare at least one `RoGrid.event`, `RoGrid.unreliable`, or `RoGrid.request` in this module, or remove `RoGrid.checks(...)`"),
        );
    }

    ModuleDeclarations {
        endpoints,
        has_module_checks,
        inline_module_check_count,
        inline_module_check_labels,
        states,
        tags,
        has_player_hooks,
        type_imports: used_imports,
        diagnostics,
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_state_declaration<'a>(
    pf: &ParsedFile,
    state_name: &str,
    kind: StateKind,
    func_args: &'a FunctionArgs,
    call_span: SourceSpan,
    type_index: &TypeIndex,
    current_key: &(Scope, Realm, String),
    local_const_defs: &HashMap<
        String,
        (
            usize,
            Option<&'a full_moon::ast::luau::TypeSpecifier>,
            &'a Expression,
        ),
    >,
    poisoned_local_consts: &HashSet<String>,
    seen_names: &mut HashSet<String>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<StateDef> {
    let ctor_name = kind.as_str();

    // Realm check: replicated state is strictly server-authoritative
    if pf.realm != Realm::Server {
        let help = match pf.realm {
            Realm::Client => {
                "declare replicated state under `src/server/` and read/watch it from the client via `@net/server/...`"
            }
            Realm::Shared | Realm::First => "move replicated state declarations into `src/server/`",
            Realm::Server => unreachable!(),
        };
        diagnostics.push(
            Diagnostic::error(
                codes::API_DISALLOWED_REALM,
                format!(
                    "cannot declare `RoGrid.{ctor_name}` inside `src/{}/`",
                    pf.realm.as_str()
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(call_span)
            .with_help(help),
        );
        return None;
    }

    if !seen_names.insert(state_name.to_string()) {
        diagnostics.push(
            Diagnostic::error(
                codes::API_DUPLICATE_NAME,
                format!(
                    "duplicate RoGrid export `{state_name}` in module `{}`",
                    pf.module_path
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(call_span),
        );
        return None;
    }

    let FunctionArgs::Parentheses { arguments, .. } = func_args else {
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                format!("`RoGrid.{ctor_name}` must be called with parentheses"),
            )
            .with_file(pf.source_file.clone())
            .with_span(call_span),
        );
        return None;
    };

    let arg_list: Vec<&Expression> = arguments.iter().collect();

    if kind.is_map() {
        return validate_map_state_declaration(
            pf,
            state_name,
            kind,
            &arg_list,
            call_span,
            type_index,
            current_key,
            diagnostics,
        );
    }

    if arg_list.len() != 1 {
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                format!(
                    "`RoGrid.{ctor_name}` expects exactly 1 initial value argument, found {}",
                    arg_list.len()
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(call_span)
            .with_help(format!(
                "declare `RoGrid.{ctor_name}({{ ... }})` with the starting value directly"
            )),
        );
        return None;
    }

    let init_expr = arg_list[0];
    validate_state_value_expr(
        pf,
        state_name,
        kind,
        &format!("RoGrid.{ctor_name}"),
        kind != StateKind::MirrorPlayer,
        init_expr,
        call_span,
        type_index,
        current_key,
        local_const_defs,
        poisoned_local_consts,
        diagnostics,
    )
}

#[allow(clippy::too_many_arguments)]
fn validate_datastore_store_declaration<'a>(
    pf: &ParsedFile,
    state_name: &str,
    adapter: DataStoreAdapter,
    ds_alias: &str,
    func_args: &'a FunctionArgs,
    call_span: SourceSpan,
    type_index: &TypeIndex,
    current_key: &(Scope, Realm, String),
    local_const_defs: &HashMap<
        String,
        (
            usize,
            Option<&'a full_moon::ast::luau::TypeSpecifier>,
            &'a Expression,
        ),
    >,
    poisoned_local_consts: &HashSet<String>,
    server_packages_dir: &Path,
    client_packages_dir: &Path,
    seen_names: &mut HashSet<String>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<StateDef> {
    let ctor_label = format!("{ds_alias}.store");

    if pf.realm != Realm::Server {
        diagnostics.push(
            Diagnostic::error(
                codes::API_DISALLOWED_REALM,
                format!(
                    "cannot declare `{ctor_label}` inside `src/{}/`",
                    pf.realm.as_str()
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(call_span)
            .with_help("declare DataStore-backed player state under `src/server/` and watch it from the client via `@net/server/...`"),
        );
        return None;
    }

    if !seen_names.insert(state_name.to_string()) {
        diagnostics.push(
            Diagnostic::error(
                codes::API_DUPLICATE_NAME,
                format!(
                    "duplicate RoGrid export `{state_name}` in module `{}`",
                    pf.module_path
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(call_span),
        );
        return None;
    }

    let FunctionArgs::Parentheses { arguments, .. } = func_args else {
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                format!("`{ctor_label}` must be called with parentheses"),
            )
            .with_file(pf.source_file.clone())
            .with_span(call_span),
        );
        return None;
    };

    let arg_list: Vec<&Expression> = arguments.iter().collect();
    if arg_list.len() != 2 && arg_list.len() != 3 {
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                format!(
                    "`{ctor_label}` expects 2 or 3 arguments (store name, defaults table, and optional options table), found {}",
                    arg_list.len()
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(call_span)
            .with_help(format!(
                "declare `{ctor_label}(\"PlayerData_v1\", {{ coins = 0 }})`"
            )),
        );
        return None;
    }

    // Reject obvious non-string literals for the store name (arg 1).
    let mut name_expr = arg_list[0];
    while let Expression::Parentheses { expression, .. } = name_expr {
        name_expr = expression.as_ref();
    }
    let bad_name = match name_expr {
        Expression::Number(_) | Expression::TableConstructor(_) | Expression::Function(_) => true,
        Expression::Symbol(tok) => matches!(
            tok.token_type(),
            TokenType::Symbol {
                symbol: Symbol::True | Symbol::False | Symbol::Nil
            }
        ),
        _ => false,
    };
    if bad_name {
        let name_span = node_span(arg_list[0]).unwrap_or(call_span);
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                format!("`{ctor_label}` expects a store name string as its 1st argument"),
            )
            .with_file(pf.source_file.clone())
            .with_span(name_span)
            .with_help(format!(
                "pass a non-empty DataStore name string, e.g. `{ctor_label}(\"PlayerData_v1\", {{ ... }})`"
            )),
        );
        return None;
    }

    // Catch the common mistake of installing a server DataStore library in client `Packages/`
    // instead of `ServerPackages/` when no explicit `lib` override was provided.
    let has_explicit_lib = match arg_list.get(2) {
        Some(Expression::TableConstructor(tbl)) => tbl
            .fields()
            .iter()
            .any(|f| matches!(f, Field::NameKey { key, .. } if extract_ident(key) == "lib")),
        // If opts is a runtime variable/expression, we cannot statically rule out `opts.lib`.
        Some(_) => true,
        None => false,
    };
    if !has_explicit_lib {
        let pkg_name = adapter.package_name();
        if fs_util::find_package_module_exact_name(server_packages_dir, pkg_name).is_none()
            && fs_util::find_package_module_exact_name(client_packages_dir, pkg_name).is_some()
        {
            diagnostics.push(
                Diagnostic::error(
                    codes::IMPORT_CROSS_REALM,
                    format!(
                        "`{pkg_name}` was found in client `Packages/` instead of `ServerPackages/`"
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(call_span)
                .with_help(format!(
                    "install `{pkg_name}` as a server dependency (`ServerPackages/`) so DataStore code is not replicated to clients, or pass `{{ lib = ... }}`"
                )),
            );
            return None;
        }
    }

    validate_state_value_expr(
        pf,
        state_name,
        adapter.state_kind(),
        &ctor_label,
        true,
        arg_list[1],
        call_span,
        type_index,
        current_key,
        local_const_defs,
        poisoned_local_consts,
        diagnostics,
    )
}

#[allow(clippy::too_many_arguments)]
fn validate_state_value_expr<'a>(
    pf: &ParsedFile,
    state_name: &str,
    kind: StateKind,
    ctor_label: &str,
    forbid_top_level_read: bool,
    init_expr: &'a Expression,
    call_span: SourceSpan,
    type_index: &TypeIndex,
    current_key: &(Scope, Realm, String),
    local_const_defs: &HashMap<
        String,
        (
            usize,
            Option<&'a full_moon::ast::luau::TypeSpecifier>,
            &'a Expression,
        ),
    >,
    poisoned_local_consts: &HashSet<String>,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<StateDef> {
    let init_span = node_span(init_expr).unwrap_or(call_span);

    let mut unwrapped = init_expr;
    while let Expression::Parentheses { expression, .. } = unwrapped {
        unwrapped = expression.as_ref();
    }
    if matches!(unwrapped, Expression::Function(_)) {
        let example = if ctor_label.starts_with("RoGrid.") {
            format!("{ctor_label}({{ ... }})")
        } else {
            format!("{ctor_label}(\"PlayerData_v1\", {{ ... }})")
        };
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                format!(
                    "`{ctor_label}` takes the initial value directly, not a factory function"
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(init_span)
            .with_help(format!(
                "pass the starting value directly, e.g. `{example}` (use `:: MyType` if you want a strict type)"
            )),
        );
        return None;
    }

    let init_start_byte = init_expr.range().map(|(s, _)| s.bytes()).unwrap_or(0);
    let (res_ty, display_type) = if let Expression::Var(Var::Name(name_tok)) = unwrapped
        && let name = extract_ident(name_tok)
        && !poisoned_local_consts.contains(&name)
        && let Some((def_end_byte, opt_spec, const_expr)) = local_const_defs.get(&name)
        && *def_end_byte <= init_start_byte
    {
        if let Some(type_spec) = opt_spec {
            match resolve_type_info(
                type_index,
                current_key,
                type_spec.type_info(),
                &pf.source_file,
            ) {
                Ok(r) => {
                    let disp = if !r.used_local_alias {
                        clean_type_display(&type_spec.type_info().to_string())
                    } else {
                        r.ty.to_luau_type()
                    };
                    (r.ty, disp)
                }
                Err(diag) => {
                    diagnostics.push(diag);
                    return None;
                }
            }
        } else {
            match infer_literal_type(type_index, current_key, const_expr, &pf.source_file) {
                Ok(r) => {
                    let disp = if let Expression::TypeAssertion { type_assertion, .. } = const_expr
                        && !r.used_local_alias
                    {
                        clean_type_display(&type_assertion.cast_to().to_string())
                    } else {
                        r.ty.to_luau_type()
                    };
                    (r.ty, disp)
                }
                Err(diag) => {
                    diagnostics.push(diag);
                    return None;
                }
            }
        }
    } else {
        let res = match infer_literal_type(type_index, current_key, init_expr, &pf.source_file) {
            Ok(r) => r,
            Err(diag) => {
                diagnostics.push(diag);
                return None;
            }
        };
        let disp = if let Expression::TypeAssertion { type_assertion, .. } = unwrapped
            && !res.used_local_alias
        {
            clean_type_display(&type_assertion.cast_to().to_string())
        } else {
            res.ty.to_luau_type()
        };
        (res.ty, disp)
    };

    // Compile-time state type checks:
    // 1. Top-level record fields MUST NOT be marked `read` on stores that support `.update()` drafts.
    //    `RoGrid.mirrorState` is push-only (no `.update()`), so top-level `read` fields are allowed there.
    let mut state_type_ok = true;
    if forbid_top_level_read && let TypeIR::Record(fields) = &res_ty {
        for field in fields {
            if field.access == PropertyAccess::Read {
                diagnostics.push(
                    Diagnostic::error(
                        codes::STATE_INVALID_TYPE,
                        format!(
                            "top-level field `{}` on `{ctor_label}` `{state_name}` is marked `read`, so `.update()` drafts cannot mutate it",
                            field.name
                        ),
                    )
                    .with_file(pf.source_file.clone())
                    .with_span(init_span)
                    .with_help(
                        "remove `read` on top-level state fields (nested value types may still use `read`)",
                    ),
                );
                state_type_ok = false;
            }
        }
    }

    // 2. Replicable-type check: map keys MUST be `string` (explicitly catches `{ [Player]: T }`).
    if !validate_replicable_state_type(&res_ty, state_name, &pf.source_file, init_span, diagnostics)
    {
        state_type_ok = false;
    }

    // 3. DataStore-safe type check for `RoGrid.savedState` / `RoGrid.mirrorState` / `<Adapter>.store`.
    if kind.is_managed() {
        if !matches!(res_ty, TypeIR::Record(_)) {
            diagnostics.push(
                Diagnostic::error(
                    codes::STATE_INVALID_TYPE,
                    format!(
                        "`{ctor_label}` `{state_name}` must use a top-level record table (found `{display_type}`)"
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(init_span)
                .with_help("wrap your saved fields in a record table, e.g. `{ coins = 0 }`"),
            );
            state_type_ok = false;
        } else if !validate_datastore_safe_type(
            &res_ty,
            ctor_label,
            state_name,
            &pf.source_file,
            init_span,
            diagnostics,
        ) {
            state_type_ok = false;
        }
    }

    if !state_type_ok {
        return None;
    }

    Some(StateDef {
        name: state_name.to_string(),
        kind,
        key_kind: None,
        value_type: res_ty,
        display_type,
        line: call_span.line,
    })
}

#[allow(clippy::too_many_arguments)]
fn validate_map_state_declaration(
    pf: &ParsedFile,
    state_name: &str,
    kind: StateKind,
    arg_list: &[&Expression],
    call_span: SourceSpan,
    type_index: &TypeIndex,
    current_key: &(Scope, Realm, String),
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<StateDef> {
    let ctor_name = kind.as_str();
    if arg_list.len() != 2 {
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                format!(
                    "`RoGrid.{ctor_name}` expects 2 arguments (key kind and default row table), found {}",
                    arg_list.len()
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(call_span)
            .with_help(format!(
                "declare `RoGrid.{ctor_name}(\"Player\", {{ kills = 0 }})` or `RoGrid.{ctor_name}(\"string\", {{ score = 0 }})`"
            )),
        );
        return None;
    }

    let key_arg = arg_list[0];
    let key_span = node_span(key_arg).unwrap_or(call_span);
    let key_kind = match key_arg {
        Expression::String(tok) => {
            let raw = unquote_string_token(tok).unwrap_or_default();
            match MapKeyKind::from_literal(&raw) {
                Some(k) => k,
                None => {
                    diagnostics.push(
                        Diagnostic::error(
                            codes::API_MALFORMED_CALL,
                            format!(
                                "invalid key kind `{raw}` in `RoGrid.{ctor_name}` `{state_name}`"
                            ),
                        )
                        .with_file(pf.source_file.clone())
                        .with_span(key_span)
                        .with_help(
                            "supported key kinds are \"Player\", \"string\", and \"number\"",
                        ),
                    );
                    return None;
                }
            }
        }
        _ => {
            diagnostics.push(
                Diagnostic::error(
                    codes::API_MALFORMED_CALL,
                    format!(
                        "`RoGrid.{ctor_name}` first argument must be a string literal key kind (\"Player\", \"string\", or \"number\")"
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(key_span)
                .with_help(format!(
                    "declare `RoGrid.{ctor_name}(\"Player\", {{ kills = 0 }})`"
                )),
            );
            return None;
        }
    };

    let row_arg = arg_list[1];
    let row_span = node_span(row_arg).unwrap_or(call_span);

    // Ensure the defaultRow argument is a table literal (optionally parenthesized or `::` type-cast).
    let mut unwrapped = row_arg;
    loop {
        match unwrapped {
            Expression::Parentheses { expression, .. } => unwrapped = expression.as_ref(),
            Expression::TypeAssertion { expression, .. } => unwrapped = expression.as_ref(),
            _ => break,
        }
    }
    let Expression::TableConstructor(tbl) = unwrapped else {
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                format!(
                    "`RoGrid.{ctor_name}` default row for `{state_name}` must be a non-empty table literal"
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(row_span)
            .with_help(format!(
                "pass a table of starting fields, e.g. `RoGrid.{ctor_name}(\"{}\", {{ kills = 0 }})`",
                key_kind.as_str()
            )),
        );
        return None;
    };
    if tbl.fields().is_empty() {
        diagnostics.push(
            Diagnostic::error(
                codes::API_MALFORMED_CALL,
                format!(
                    "`RoGrid.{ctor_name}` default row for `{state_name}` cannot be an empty table literal `{{}}`"
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(row_span)
            .with_help(format!(
                "include the starting fields in the table literal, e.g. `RoGrid.{ctor_name}(\"{}\", {{ kills = 0 }})`",
                key_kind.as_str()
            )),
        );
        return None;
    }

    let res = match infer_literal_type(type_index, current_key, row_arg, &pf.source_file) {
        Ok(r) => r,
        Err(diag) => {
            diagnostics.push(diag);
            return None;
        }
    };

    let fields = match &res.ty {
        TypeIR::Record(fields) if !fields.is_empty() => fields,
        _ => {
            diagnostics.push(
                Diagnostic::error(
                    codes::STATE_INVALID_TYPE,
                    format!(
                        "`RoGrid.{ctor_name}` `{state_name}` default row must be a non-empty record table (found `{}`)",
                        res.ty.to_luau_type()
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(row_span)
                .with_help(format!(
                    "pass named starting fields, e.g. `RoGrid.{ctor_name}(\"{}\", {{ kills = 0 }})`",
                    key_kind.as_str()
                )),
            );
            return None;
        }
    };

    let mut state_type_ok = true;
    for field in fields {
        if field.access == PropertyAccess::Read {
            diagnostics.push(
                Diagnostic::error(
                    codes::STATE_INVALID_TYPE,
                    format!(
                        "top-level field `{}` on `RoGrid.{ctor_name}` `{state_name}` is marked `read`, so `.update()` drafts cannot mutate it",
                        field.name
                    ),
                )
                .with_file(pf.source_file.clone())
                .with_span(row_span)
                .with_help(
                    "remove `read` on top-level row fields (nested value types may still use `read`)",
                ),
            );
            state_type_ok = false;
        }
    }

    if !validate_replicable_state_type(&res.ty, state_name, &pf.source_file, row_span, diagnostics)
    {
        state_type_ok = false;
    }

    if !state_type_ok {
        return None;
    }

    let display_type = format!("{{ [{}]: {} }}", key_kind.as_str(), res.ty.to_luau_type());

    Some(StateDef {
        name: state_name.to_string(),
        kind,
        key_kind: Some(key_kind),
        value_type: res.ty,
        display_type,
        line: call_span.line,
    })
}

fn validate_replicable_state_type(
    ty: &TypeIR,
    state_name: &str,
    source_file: &Path,
    span: SourceSpan,
    diagnostics: &mut Vec<Diagnostic>,
) -> bool {
    match ty {
        TypeIR::Map { key, value } => {
            let mut ok = true;
            if *key.as_ref() != TypeIR::String {
                let key_desc = key.to_luau_type();
                let help = if *key.as_ref() == TypeIR::RobloxInstance("Player".to_string()) {
                    "use `{ [string]: T }` keyed by `tostring(player.UserId)`".to_string()
                } else {
                    "use `{ [string]: T }` with string keys (for players, key by `tostring(player.UserId)`)"
                        .to_string()
                };
                diagnostics.push(
                    Diagnostic::error(
                        codes::STATE_INVALID_TYPE,
                        format!(
                            "map key type `{key_desc}` is not replicable in RoGrid state `{state_name}`"
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help(help),
                );
                ok = false;
            }
            if !validate_replicable_state_type(value, state_name, source_file, span, diagnostics) {
                ok = false;
            }
            ok
        }
        TypeIR::Optional(inner) | TypeIR::Array(inner) => {
            validate_replicable_state_type(inner, state_name, source_file, span, diagnostics)
        }
        TypeIR::Record(fields) => {
            let mut ok = true;
            for f in fields {
                if !validate_replicable_state_type(
                    &f.ty,
                    state_name,
                    source_file,
                    span,
                    diagnostics,
                ) {
                    ok = false;
                }
            }
            ok
        }
        TypeIR::Union(variants) => {
            let mut ok = true;
            for v in variants {
                if !validate_replicable_state_type(v, state_name, source_file, span, diagnostics) {
                    ok = false;
                }
            }
            ok
        }
        _ => true,
    }
}

fn validate_datastore_safe_type(
    ty: &TypeIR,
    ctor_name: &str,
    state_name: &str,
    source_file: &Path,
    span: SourceSpan,
    diagnostics: &mut Vec<Diagnostic>,
) -> bool {
    match ty {
        TypeIR::RobloxInstance(_)
        | TypeIR::RobloxDataType(_)
        | TypeIR::RobloxEnum(_)
        | TypeIR::RobloxEnumItem { .. }
        | TypeIR::Buffer => {
            diagnostics.push(
                Diagnostic::error(
                    codes::STATE_INVALID_TYPE,
                    format!(
                        "type `{}` cannot be stored in Roblox DataStores for `{ctor_name}` `{state_name}`",
                        ty.to_luau_type()
                    ),
                )
                .with_file(source_file.to_path_buf())
                .with_span(span)
                .with_help(
                    "use JSON-safe types (`boolean`, `number`, `string`, arrays, records, string-keyed maps, and literal unions) in saved/mirrored state",
                ),
            );
            false
        }
        TypeIR::Array(inner) => {
            if matches!(inner.as_ref(), TypeIR::Optional(_) | TypeIR::Nil) {
                diagnostics.push(
                    Diagnostic::error(
                        codes::STATE_INVALID_TYPE,
                        format!(
                            "array of optional values `{}` is not allowed in `{ctor_name}` `{state_name}` (nil holes corrupt DataStore JSON arrays)",
                            ty.to_luau_type()
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help("use a dense array `{ T }` or a string-keyed map `{ [string]: T }` instead"),
                );
                return false;
            }
            validate_datastore_safe_type(
                inner,
                ctor_name,
                state_name,
                source_file,
                span,
                diagnostics,
            )
        }
        TypeIR::Optional(inner) => validate_datastore_safe_type(
            inner,
            ctor_name,
            state_name,
            source_file,
            span,
            diagnostics,
        ),
        TypeIR::Map { key, value } => {
            let ok_k = validate_datastore_safe_type(
                key,
                ctor_name,
                state_name,
                source_file,
                span,
                diagnostics,
            );
            let ok_v = validate_datastore_safe_type(
                value,
                ctor_name,
                state_name,
                source_file,
                span,
                diagnostics,
            );
            ok_k && ok_v
        }
        TypeIR::Record(fields) => {
            let mut ok = true;
            for f in fields {
                if !validate_datastore_safe_type(
                    &f.ty,
                    ctor_name,
                    state_name,
                    source_file,
                    span,
                    diagnostics,
                ) {
                    ok = false;
                }
            }
            ok
        }
        TypeIR::Union(variants) => {
            let mut ok = true;
            for v in variants {
                if !validate_datastore_safe_type(
                    v,
                    ctor_name,
                    state_name,
                    source_file,
                    span,
                    diagnostics,
                ) {
                    ok = false;
                }
            }
            ok
        }
        _ => true,
    }
}

fn extract_simple_table_field(var_expr: &VarExpression) -> Option<(String, String)> {
    let Prefix::Name(prefix_tok) = var_expr.prefix() else {
        return None;
    };
    let mut suffixes = var_expr.suffixes();
    let Some(Suffix::Index(Index::Dot { name, .. })) = suffixes.next() else {
        return None;
    };
    if suffixes.next().is_some() {
        return None;
    }
    Some((extract_ident(prefix_tok), extract_ident(name)))
}

fn collect_table_constructor_endpoints<'a>(
    tbl: &'a TableConstructor,
    rogrid_alias: Option<&str>,
    ds_aliases: &'a [(String, DataStoreAdapter)],
    recognized: &mut HashSet<usize>,
    candidates: &mut Vec<(String, CandidateCall<'a>)>,
) {
    for field in tbl.fields().iter() {
        if let Field::NameKey { key, value, .. } = field
            && let Expression::FunctionCall(call) = value.as_ref()
        {
            if let Some((method_name, func_args)) =
                rogrid_alias.and_then(|a| extract_rogrid_call_args(call, a))
            {
                if let Some((start, _)) = call.range() {
                    recognized.insert(start.bytes());
                }
                candidates.push((
                    extract_ident(key),
                    CandidateCall::RoGrid {
                        call,
                        method_name,
                        func_args,
                    },
                ));
            } else if let Some((adapter, alias, func_args)) =
                extract_datastore_store_call(call, ds_aliases)
            {
                if let Some((start, _)) = call.range() {
                    recognized.insert(start.bytes());
                }
                candidates.push((
                    extract_ident(key),
                    CandidateCall::DataStore {
                        adapter,
                        alias,
                        call,
                        func_args,
                    },
                ));
            }
        }
    }
}

fn parse_options_table(
    expr: &Expression,
    realm: Realm,
    kind: EndpointKind,
    local_tables: &HashMap<String, &TableConstructor>,
    source_file: &Path,
    fallback_span: SourceSpan,
) -> Result<EndpointOptions, Diagnostic> {
    let span = node_span(expr).unwrap_or(fallback_span);
    let kind_name = kind.as_str();
    let allowed_keys_help = if realm == Realm::Server {
        if kind == EndpointKind::Unreliable {
            "supported options: `checks`, `wire`"
        } else {
            "supported options: `checks`, `wire`, `batch`"
        }
    } else if kind == EndpointKind::Unreliable {
        "supported client option: `wire` (`\"standard\"` or `\"buffer\"`)"
    } else {
        "supported client options: `wire` (`\"standard\"` or `\"buffer\"`), `batch` (`true` or `false`)"
    };

    let Expression::TableConstructor(tbl) = expr else {
        return Err(Diagnostic::error(
            codes::API_INVALID_OPTIONS,
            format!("`RoGrid.{kind_name}` options must be a static table literal (e.g. `{{ wire = \"buffer\" }}`)"),
        )
        .with_file(source_file.to_path_buf())
        .with_span(span));
    };

    let mut opts = EndpointOptions::default();
    for field in tbl.fields().iter() {
        let Field::NameKey { key, value, .. } = field else {
            return Err(Diagnostic::error(
                codes::API_INVALID_OPTIONS,
                format!("options table only supports named keys ({allowed_keys_help})"),
            )
            .with_file(source_file.to_path_buf())
            .with_span(span));
        };
        let key_name = extract_ident(key);
        let key_span = token_span(key);
        match key_name.as_str() {
            "checks" => {
                if realm != Realm::Server {
                    return Err(Diagnostic::error(
                        codes::API_INVALID_OPTIONS,
                        format!(
                            "`checks` is only supported on server endpoints in `src/server/`, not `RoGrid.{kind_name}` in `src/{}/`",
                            realm.as_str()
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(key_span));
                }
                let (inline_count, inline_labels) =
                    validate_checks_expr(value, local_tables, source_file, key_span)?;
                opts.has_checks = true;
                opts.inline_check_count = inline_count;
                opts.inline_check_labels = inline_labels;
            }
            "wire" => {
                let val_span = node_span(value).unwrap_or(key_span);
                let parsed_wire = match &**value {
                    Expression::String(tok) => match unquote_string_token(tok).as_deref() {
                        Some("standard") => Ok(EndpointWire::Standard),
                        Some("buffer") => Ok(EndpointWire::Buffer),
                        Some(other) => Err(Diagnostic::error(
                            codes::API_INVALID_OPTIONS,
                            format!(
                                "invalid `wire` option `\"{other}\"` on `RoGrid.{kind_name}`"
                            ),
                        )
                        .with_file(source_file.to_path_buf())
                        .with_span(val_span)
                        .with_help(
                            "use `wire = \"standard\"` or `wire = \"buffer\"` (configure project-wide `wire = \"auto\"` in `rogrid.toml`)",
                        )),
                        None => Err(Diagnostic::error(
                            codes::API_INVALID_OPTIONS,
                            format!(
                                "`wire` option on `RoGrid.{kind_name}` must be a string literal (`\"standard\"` or `\"buffer\"`)"
                            ),
                        )
                        .with_file(source_file.to_path_buf())
                        .with_span(val_span)),
                    },
                    _ => Err(Diagnostic::error(
                        codes::API_INVALID_OPTIONS,
                        format!(
                            "`wire` option on `RoGrid.{kind_name}` must be a static string literal (`\"standard\"` or `\"buffer\"`)"
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(val_span)),
                }?;
                opts.wire = Some(parsed_wire);
            }
            "batch" => {
                if kind == EndpointKind::Unreliable {
                    return Err(Diagnostic::error(
                        codes::API_INVALID_OPTIONS,
                        "`batch` option is not supported on `RoGrid.unreliable` endpoints",
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(key_span)
                    .with_help(
                        "unreliable endpoints always send immediately to avoid ~900 B MTU fate-sharing",
                    ));
                }
                let val_span = node_span(value).unwrap_or(key_span);
                let parsed_batch = match &**value {
                    Expression::Symbol(tok) => match tok.token_type() {
                        TokenType::Symbol {
                            symbol: Symbol::True,
                        } => Ok(true),
                        TokenType::Symbol {
                            symbol: Symbol::False,
                        } => Ok(false),
                        _ => Err(Diagnostic::error(
                            codes::API_INVALID_OPTIONS,
                            format!(
                                "`batch` option on `RoGrid.{kind_name}` must be a boolean literal (`true` or `false`)"
                            ),
                        )
                        .with_file(source_file.to_path_buf())
                        .with_span(val_span)),
                    },
                    _ => Err(Diagnostic::error(
                        codes::API_INVALID_OPTIONS,
                        format!(
                            "`batch` option on `RoGrid.{kind_name}` must be a static boolean literal (`true` or `false`)"
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(val_span)),
                }?;
                opts.batch = Some(parsed_batch);
            }
            "timeout" => {
                return Err(Diagnostic::error(
                    codes::API_INVALID_OPTIONS,
                    format!("`timeout` is not a server option on `RoGrid.{kind_name}`"),
                )
                .with_file(source_file.to_path_buf())
                .with_span(key_span)
                .with_help(
                    "pass a per-call timeout on the client with `.invokeWithTimeout(seconds, ...)` instead",
                ));
            }
            "maxInFlight" => {
                return Err(Diagnostic::error(
                    codes::API_INVALID_OPTIONS,
                    format!("`maxInFlight` is not an option on `RoGrid.{kind_name}`"),
                )
                .with_file(source_file.to_path_buf())
                .with_span(key_span)
                .with_help(
                    "enforce rate limits with `checks` or per-key concurrency locks inside your handler",
                ));
            }
            other => {
                return Err(Diagnostic::error(
                    codes::API_INVALID_OPTIONS,
                    format!("unknown option `{other}` in `RoGrid.{kind_name}` options table"),
                )
                .with_file(source_file.to_path_buf())
                .with_span(key_span)
                .with_help(allowed_keys_help));
            }
        }
    }

    Ok(opts)
}

fn extract_static_table_literal(expr: &Expression) -> Option<&TableConstructor> {
    match expr {
        Expression::TableConstructor(tbl) => Some(tbl),
        Expression::FunctionCall(call) => {
            let Prefix::Name(prefix_tok) = call.prefix() else {
                return None;
            };
            if extract_ident(prefix_tok) != "table" {
                return None;
            }
            let mut suffixes = call.suffixes();
            let Some(Suffix::Index(Index::Dot { name, .. })) = suffixes.next() else {
                return None;
            };
            if extract_ident(name) != "freeze" {
                return None;
            }
            let Some(Suffix::Call(Call::AnonymousCall(args))) = suffixes.next() else {
                return None;
            };
            if suffixes.next().is_some() {
                return None;
            }
            match &**args {
                FunctionArgs::TableConstructor(tbl) => Some(tbl),
                FunctionArgs::Parentheses { arguments, .. } => {
                    let mut iter = arguments.iter();
                    let first = iter.next()?;
                    if iter.next().is_some() {
                        return None;
                    }
                    match first {
                        Expression::TableConstructor(tbl) => Some(tbl),
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

fn is_unpack_call(call: &FunctionCall) -> bool {
    let Prefix::Name(prefix_tok) = call.prefix() else {
        return false;
    };
    let head = extract_ident(prefix_tok);
    let mut suffixes = call.suffixes();
    if head == "unpack" {
        return matches!(suffixes.next(), Some(Suffix::Call(Call::AnonymousCall(_))))
            && suffixes.next().is_none();
    }
    if head == "table" {
        let Some(Suffix::Index(Index::Dot { name, .. })) = suffixes.next() else {
            return false;
        };
        return extract_ident(name) == "unpack"
            && matches!(suffixes.next(), Some(Suffix::Call(Call::AnonymousCall(_))))
            && suffixes.next().is_none();
    }
    false
}

fn is_multi_return_tail(expr: &Expression) -> bool {
    match expr {
        Expression::Symbol(tok) => matches!(
            tok.token_type(),
            TokenType::Symbol {
                symbol: Symbol::Ellipsis
            }
        ),
        // In Luau, ANY function call in the final slot of a table constructor expands to all
        // returned values (0, 1, 2, ...), so its runtime element count is not statically known.
        Expression::FunctionCall(_) => true,
        _ => false,
    }
}

fn format_check_expr_label(
    expr: &Expression,
    source_file: &Path,
    fallback_span: SourceSpan,
) -> String {
    if matches!(expr, Expression::Function(_)) {
        let line = node_span(expr).unwrap_or(fallback_span).line;
        let file = source_file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("module.luau");
        return format!("<fn @ {file}:{line}>");
    }
    let compact = clean_type_display(&expr.to_string());
    if compact.len() <= 48 {
        compact
    } else {
        let mut end = 45;
        while end > 0 && !compact.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &compact[..end])
    }
}

fn validate_checks_expr(
    expr: &Expression,
    local_tables: &HashMap<String, &TableConstructor>,
    source_file: &Path,
    fallback_span: SourceSpan,
) -> Result<(Option<usize>, Option<Vec<String>>), Diagnostic> {
    let span = node_span(expr).unwrap_or(fallback_span);
    if let Some(tbl) = extract_static_table_literal(expr) {
        return validate_checks_table_constructor(tbl, source_file, span);
    }
    match expr {
        Expression::Var(Var::Name(tok)) => {
            let name = extract_ident(tok);
            if let Some(tbl) = local_tables.get(&name) {
                validate_checks_table_constructor(tbl, source_file, span)
            } else {
                Ok((None, None))
            }
        }
        Expression::Function(_) => Err(Diagnostic::error(
            codes::API_INVALID_OPTIONS,
            "`checks` must be a list of check functions, not a bare function",
        )
        .with_file(source_file.to_path_buf())
        .with_span(span)
        .with_help("wrap the check in a table list: `{ myCheck }`")),
        Expression::Number(_)
        | Expression::String(_)
        | Expression::Symbol(_)
        | Expression::InterpolatedString(_) => Err(Diagnostic::error(
            codes::API_INVALID_OPTIONS,
            "`checks` must be a non-empty list of check functions",
        )
        .with_file(source_file.to_path_buf())
        .with_span(span)
        .with_help("pass a list of check functions, e.g. `{ isAlive, isAdmin }`")),
        // Allow external/dynamic expressions (e.g. `checks = Checks.standard`), validated at boot.
        _ => Ok((None, None)),
    }
}

fn validate_checks_table_constructor(
    tbl: &TableConstructor,
    source_file: &Path,
    span: SourceSpan,
) -> Result<(Option<usize>, Option<Vec<String>>), Diagnostic> {
    let fields: Vec<&Field> = tbl.fields().iter().collect();
    let total = fields.len();
    let mut has_multi_return_tail = false;
    let mut labels: Vec<String> = Vec::with_capacity(total);

    for (idx, field) in fields.into_iter().enumerate() {
        let Field::NoKey(elem) = field else {
            return Err(Diagnostic::error(
                codes::API_INVALID_OPTIONS,
                "`checks` list must be a positional array of check functions without named or bracketed keys",
            )
            .with_file(source_file.to_path_buf())
            .with_span(span)
            .with_help("write `{ isAlive, isAdmin }` instead of `{ alive = isAlive }`"));
        };
        let is_last = idx + 1 == total;
        if is_last && is_multi_return_tail(elem) {
            has_multi_return_tail = true;
            if !matches!(elem, Expression::Symbol(_)) {
                labels.push(format_check_expr_label(elem, source_file, span));
            }
            continue;
        }
        if matches!(
            elem,
            Expression::Number(_)
                | Expression::String(_)
                | Expression::Symbol(_)
                | Expression::InterpolatedString(_)
                | Expression::TableConstructor(_)
        ) {
            return Err(Diagnostic::error(
                codes::API_INVALID_OPTIONS,
                "every entry in `checks` must be a check function",
            )
            .with_file(source_file.to_path_buf())
            .with_span(node_span(elem).unwrap_or(span))
            .with_help("pass check functions such as `isAlive` or `minRank(200)`"));
        }
        labels.push(format_check_expr_label(elem, source_file, span));
    }
    if total == 0 {
        return Err(
            Diagnostic::error(codes::API_INVALID_OPTIONS, "`checks` list cannot be empty")
                .with_file(source_file.to_path_buf())
                .with_span(span)
                .with_help("add at least one check function or remove the empty `checks` option"),
        );
    }
    let maybe_labels = if labels.is_empty() {
        None
    } else {
        Some(labels)
    };
    if has_multi_return_tail {
        Ok((None, maybe_labels))
    } else {
        Ok((Some(total), maybe_labels))
    }
}

fn clean_type_display(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Detects syntactically top-level `Boot.waitUntilReady(...)` calls (and aliases / value uses
/// such as `local B2 = Boot; B2.waitUntilReady()`, `local w = Boot.waitUntilReady; w()`, or
/// `pcall(Boot.waitUntilReady)`) inside `src/client/*` modules (excluding function bodies), which
/// would deadlock client startup because `"ready"` waits for the client module require chain to finish.
fn check_top_level_boot_wait_deadlock(pf: &ParsedFile, diagnostics: &mut Vec<Diagnostic>) {
    fn emit_deadlock_diag(
        pf: &ParsedFile,
        span: SourceSpan,
        alias: &str,
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        diagnostics.push(
            Diagnostic::error(
                codes::API_DISALLOWED_REALM,
                format!(
                    "calling `{alias}.waitUntilReady()` at module top level inside `src/client/` deadlocks client startup"
                ),
            )
            .with_file(pf.source_file.clone())
            .with_span(span)
            .with_help(format!(
                "use `{alias}.onReady(function() ... end)` inside `src/client/`, or call `{alias}.waitUntilReady()` from `src/first/main.luau`"
            )),
        );
    }

    fn is_boot_wait_expr(expr: &Expression, boot_aliases: &[String]) -> Option<String> {
        let Expression::Var(Var::Expression(var_expr)) = expr else {
            return None;
        };
        let Prefix::Name(tok) = var_expr.prefix() else {
            return None;
        };
        let name = extract_ident(tok);
        if !boot_aliases.iter().any(|a| a == &name) {
            return None;
        }
        let mut suffixes = var_expr.suffixes();
        if let Some(Suffix::Index(Index::Dot { name: field, .. })) = suffixes.next()
            && extract_ident(field) == "waitUntilReady"
            && suffixes.next().is_none()
        {
            return Some(name);
        }
        None
    }

    fn is_boot_alias_expr(expr: &Expression, boot_aliases: &[String]) -> bool {
        let Expression::Var(Var::Name(tok)) = expr else {
            return false;
        };
        let name = extract_ident(tok);
        boot_aliases.iter().any(|a| a == &name)
    }

    fn is_boot_wait_call(
        call: &FunctionCall,
        boot_aliases: &[String],
        wait_fn_aliases: &[String],
    ) -> Option<String> {
        let Prefix::Name(tok) = call.prefix() else {
            return None;
        };
        let prefix_name = extract_ident(tok);
        if wait_fn_aliases.iter().any(|a| a == &prefix_name)
            && matches!(call.suffixes().next(), Some(Suffix::Call(_)))
        {
            return Some(boot_aliases.first().cloned().unwrap_or(prefix_name));
        }
        if !boot_aliases.iter().any(|a| a == &prefix_name) {
            return None;
        }
        let mut suffixes = call.suffixes();
        match suffixes.next()? {
            Suffix::Index(Index::Dot { name, .. }) if extract_ident(name) == "waitUntilReady" => {
                if matches!(suffixes.next(), Some(Suffix::Call(_))) {
                    return Some(prefix_name);
                }
            }
            Suffix::Call(Call::MethodCall(mc)) if extract_ident(mc.name()) == "waitUntilReady" => {
                return Some(prefix_name);
            }
            _ => {}
        }
        None
    }

    fn scan_expr(
        expr: &Expression,
        pf: &ParsedFile,
        boot_aliases: &[String],
        wait_fn_aliases: &[String],
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        if let Some(alias) = is_boot_wait_expr(expr, boot_aliases) {
            let span = node_span(expr).unwrap_or_else(|| SourceSpan::new(1, 1, 1));
            emit_deadlock_diag(pf, span, &alias, diagnostics);
            return;
        }
        match expr {
            Expression::Function(_) => {}
            Expression::FunctionCall(call) => {
                scan_call(call, pf, boot_aliases, wait_fn_aliases, diagnostics)
            }
            Expression::Parentheses { expression, .. } => {
                scan_expr(expression, pf, boot_aliases, wait_fn_aliases, diagnostics)
            }
            Expression::UnaryOperator { expression, .. } => {
                scan_expr(expression, pf, boot_aliases, wait_fn_aliases, diagnostics)
            }
            Expression::BinaryOperator { lhs, rhs, .. } => {
                scan_expr(lhs, pf, boot_aliases, wait_fn_aliases, diagnostics);
                scan_expr(rhs, pf, boot_aliases, wait_fn_aliases, diagnostics);
            }
            Expression::TableConstructor(tbl) => {
                for field in tbl.fields() {
                    match field {
                        Field::ExpressionKey { key, value, .. } => {
                            scan_expr(key, pf, boot_aliases, wait_fn_aliases, diagnostics);
                            scan_expr(value, pf, boot_aliases, wait_fn_aliases, diagnostics);
                        }
                        Field::NameKey { value, .. } => {
                            scan_expr(value, pf, boot_aliases, wait_fn_aliases, diagnostics);
                        }
                        Field::NoKey(value) => {
                            scan_expr(value, pf, boot_aliases, wait_fn_aliases, diagnostics);
                        }
                        _ => {}
                    }
                }
            }
            Expression::IfExpression(if_expr) => {
                scan_expr(
                    if_expr.condition(),
                    pf,
                    boot_aliases,
                    wait_fn_aliases,
                    diagnostics,
                );
                scan_expr(
                    if_expr.if_expression(),
                    pf,
                    boot_aliases,
                    wait_fn_aliases,
                    diagnostics,
                );
                if let Some(else_ifs) = if_expr.else_if_expressions() {
                    for ei in else_ifs {
                        scan_expr(
                            ei.condition(),
                            pf,
                            boot_aliases,
                            wait_fn_aliases,
                            diagnostics,
                        );
                        scan_expr(
                            ei.expression(),
                            pf,
                            boot_aliases,
                            wait_fn_aliases,
                            diagnostics,
                        );
                    }
                }
                scan_expr(
                    if_expr.else_expression(),
                    pf,
                    boot_aliases,
                    wait_fn_aliases,
                    diagnostics,
                );
            }
            Expression::TypeAssertion { expression, .. } => {
                scan_expr(expression, pf, boot_aliases, wait_fn_aliases, diagnostics)
            }
            Expression::InterpolatedString(interp) => {
                for seg in interp.segments() {
                    scan_expr(
                        &seg.expression,
                        pf,
                        boot_aliases,
                        wait_fn_aliases,
                        diagnostics,
                    );
                }
            }
            Expression::Var(Var::Expression(var_expr)) => {
                if let Prefix::Expression(inner) = var_expr.prefix() {
                    scan_expr(inner, pf, boot_aliases, wait_fn_aliases, diagnostics);
                }
                for suf in var_expr.suffixes() {
                    scan_suffix(suf, pf, boot_aliases, wait_fn_aliases, diagnostics);
                }
            }
            _ => {}
        }
    }

    fn scan_suffix(
        suf: &Suffix,
        pf: &ParsedFile,
        boot_aliases: &[String],
        wait_fn_aliases: &[String],
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        match suf {
            Suffix::Index(Index::Brackets { expression, .. }) => {
                scan_expr(expression, pf, boot_aliases, wait_fn_aliases, diagnostics);
            }
            Suffix::Call(Call::AnonymousCall(args)) => {
                scan_args(args, pf, boot_aliases, wait_fn_aliases, diagnostics)
            }
            Suffix::Call(Call::MethodCall(mc)) => {
                scan_args(mc.args(), pf, boot_aliases, wait_fn_aliases, diagnostics)
            }
            _ => {}
        }
    }

    fn scan_args(
        args: &FunctionArgs,
        pf: &ParsedFile,
        boot_aliases: &[String],
        wait_fn_aliases: &[String],
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        match args {
            FunctionArgs::Parentheses { arguments, .. } => {
                for arg in arguments {
                    scan_expr(arg, pf, boot_aliases, wait_fn_aliases, diagnostics);
                }
            }
            FunctionArgs::TableConstructor(tbl) => {
                for field in tbl.fields() {
                    match field {
                        Field::ExpressionKey { key, value, .. } => {
                            scan_expr(key, pf, boot_aliases, wait_fn_aliases, diagnostics);
                            scan_expr(value, pf, boot_aliases, wait_fn_aliases, diagnostics);
                        }
                        Field::NameKey { value, .. } => {
                            scan_expr(value, pf, boot_aliases, wait_fn_aliases, diagnostics);
                        }
                        Field::NoKey(value) => {
                            scan_expr(value, pf, boot_aliases, wait_fn_aliases, diagnostics);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    fn scan_call(
        call: &FunctionCall,
        pf: &ParsedFile,
        boot_aliases: &[String],
        wait_fn_aliases: &[String],
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        if let Some(alias) = is_boot_wait_call(call, boot_aliases, wait_fn_aliases) {
            let span = node_span(call).unwrap_or_else(|| SourceSpan::new(1, 1, 1));
            emit_deadlock_diag(pf, span, &alias, diagnostics);
        }
        if let Prefix::Expression(inner) = call.prefix() {
            scan_expr(inner, pf, boot_aliases, wait_fn_aliases, diagnostics);
        }
        for suf in call.suffixes() {
            scan_suffix(suf, pf, boot_aliases, wait_fn_aliases, diagnostics);
        }
    }

    fn scan_block(
        block: &full_moon::ast::Block,
        pf: &ParsedFile,
        boot_aliases: &mut Vec<String>,
        wait_fn_aliases: &mut Vec<String>,
        diagnostics: &mut Vec<Diagnostic>,
    ) {
        for stmt in block.stmts() {
            match stmt {
                Stmt::LocalFunction(_) | Stmt::FunctionDeclaration(_) => {}
                Stmt::FunctionCall(call) => {
                    scan_call(call, pf, boot_aliases, wait_fn_aliases, diagnostics)
                }
                Stmt::LocalAssignment(la) => {
                    let names: Vec<String> = la.names().iter().map(extract_ident).collect();
                    let exprs: Vec<&Expression> = la.expressions().iter().collect();
                    for (idx, expr) in exprs.iter().enumerate() {
                        if let Some(lhs) = names.get(idx) {
                            if is_boot_alias_expr(expr, boot_aliases) {
                                boot_aliases.push(lhs.clone());
                                continue;
                            }
                            if is_boot_wait_expr(expr, boot_aliases).is_some() {
                                wait_fn_aliases.push(lhs.clone());
                                continue;
                            }
                        }
                        scan_expr(expr, pf, boot_aliases, wait_fn_aliases, diagnostics);
                    }
                }
                Stmt::Assignment(assign) => {
                    for expr in assign.expressions() {
                        scan_expr(expr, pf, boot_aliases, wait_fn_aliases, diagnostics);
                    }
                }
                Stmt::CompoundAssignment(ca) => {
                    scan_expr(ca.rhs(), pf, boot_aliases, wait_fn_aliases, diagnostics);
                }
                Stmt::Do(do_stmt) => {
                    scan_block(
                        do_stmt.block(),
                        pf,
                        boot_aliases,
                        wait_fn_aliases,
                        diagnostics,
                    );
                }
                Stmt::If(if_stmt) => {
                    scan_expr(
                        if_stmt.condition(),
                        pf,
                        boot_aliases,
                        wait_fn_aliases,
                        diagnostics,
                    );
                    scan_block(
                        if_stmt.block(),
                        pf,
                        boot_aliases,
                        wait_fn_aliases,
                        diagnostics,
                    );
                    if let Some(else_ifs) = if_stmt.else_if() {
                        for ei in else_ifs {
                            scan_expr(
                                ei.condition(),
                                pf,
                                boot_aliases,
                                wait_fn_aliases,
                                diagnostics,
                            );
                            scan_block(ei.block(), pf, boot_aliases, wait_fn_aliases, diagnostics);
                        }
                    }
                    if let Some(else_blk) = if_stmt.else_block() {
                        scan_block(else_blk, pf, boot_aliases, wait_fn_aliases, diagnostics);
                    }
                }
                Stmt::NumericFor(nf) => {
                    scan_expr(nf.start(), pf, boot_aliases, wait_fn_aliases, diagnostics);
                    scan_expr(nf.end(), pf, boot_aliases, wait_fn_aliases, diagnostics);
                    if let Some(step) = nf.step() {
                        scan_expr(step, pf, boot_aliases, wait_fn_aliases, diagnostics);
                    }
                    scan_block(nf.block(), pf, boot_aliases, wait_fn_aliases, diagnostics);
                }
                Stmt::GenericFor(gf) => {
                    for expr in gf.expressions() {
                        scan_expr(expr, pf, boot_aliases, wait_fn_aliases, diagnostics);
                    }
                    scan_block(gf.block(), pf, boot_aliases, wait_fn_aliases, diagnostics);
                }
                Stmt::While(w) => {
                    scan_expr(
                        w.condition(),
                        pf,
                        boot_aliases,
                        wait_fn_aliases,
                        diagnostics,
                    );
                    scan_block(w.block(), pf, boot_aliases, wait_fn_aliases, diagnostics);
                }
                Stmt::Repeat(r) => {
                    scan_block(r.block(), pf, boot_aliases, wait_fn_aliases, diagnostics);
                    scan_expr(r.until(), pf, boot_aliases, wait_fn_aliases, diagnostics);
                }
                _ => {}
            }
        }
        if let Some(LastStmt::Return(ret)) = block.last_stmt() {
            for expr in ret.returns() {
                scan_expr(expr, pf, boot_aliases, wait_fn_aliases, diagnostics);
            }
        }
    }

    let mut boot_aliases = pf.boot_aliases.clone();
    let mut wait_fn_aliases: Vec<String> = Vec::new();
    scan_block(
        pf.ast.nodes(),
        pf,
        &mut boot_aliases,
        &mut wait_fn_aliases,
        diagnostics,
    );
}
