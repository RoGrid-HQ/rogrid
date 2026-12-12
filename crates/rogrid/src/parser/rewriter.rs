use std::path::{Path, PathBuf};

use full_moon::ast::{Ast, Expression, FunctionArgs, FunctionCall, Prefix, Suffix};
use full_moon::tokenizer::{TokenReference, TokenType};
use full_moon::visitors::Visitor;

use crate::assets::{self, SubmoduleRealm};
use crate::config::RoGridConfig;
use crate::diagnostics::{Diagnostic, SourceSpan, codes};
use crate::fs_util::{self, PathResolution};
use crate::ir::{Realm, Scope};
use crate::parser::types::token_span;

#[derive(Debug, Clone)]
struct ByteEdit {
    start: usize,
    end: usize,
    replacement: String,
}

#[derive(Debug, Clone)]
pub struct RequireOccurrence {
    pub raw_literal: String,
    pub quote_char: char,
    pub start_byte: usize,
    pub end_byte: usize,
    pub token: TokenReference,
}

struct RequireFinder {
    found: Vec<RequireOccurrence>,
}

impl Visitor for RequireFinder {
    fn visit_function_call(&mut self, call: &FunctionCall) {
        let is_require = match call.prefix() {
            Prefix::Name(tok) => tok.token().to_string().trim() == "require",
            _ => false,
        };
        if !is_require {
            return;
        }

        let Some(Suffix::Call(first_call)) = call.suffixes().next() else {
            return;
        };

        let str_tok = match first_call {
            full_moon::ast::Call::AnonymousCall(args) => extract_single_string_arg(args),
            full_moon::ast::Call::MethodCall(_) => None,
            _ => None,
        };

        if let Some(tok) = str_tok
            && let TokenType::StringLiteral {
                literal,
                quote_type,
                ..
            } = tok.token_type()
        {
            let quote_char = match quote_type {
                full_moon::tokenizer::StringLiteralQuoteType::Single => '\'',
                _ => '"',
            };
            self.found.push(RequireOccurrence {
                raw_literal: literal.to_string(),
                quote_char,
                start_byte: tok.token().start_position().bytes(),
                end_byte: tok.token().end_position().bytes(),
                token: tok.clone(),
            });
        }
    }
}

fn extract_single_string_arg(args: &FunctionArgs) -> Option<&TokenReference> {
    match args {
        FunctionArgs::String(tok) => Some(tok),
        FunctionArgs::Parentheses { arguments, .. } => {
            if arguments.len() != 1 {
                return None;
            }
            match arguments.iter().next()? {
                Expression::String(tok) => Some(tok),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Computes a Roblox require-by-string relative path from one client module to another
/// inside `StarterPlayerScripts/RoGrid/` (across `Client/`, `Groups/<g>/Client/`, and
/// `Places/<p>/Client/`), avoiding the `StarterPlayerScripts` vs `PlayerScripts` double-module bug.
pub(crate) fn compute_client_relative_path(
    from_emitted: &str,
    from_is_init: bool,
    target_emitted: &str,
) -> String {
    let from_parts: Vec<&str> = from_emitted.split('/').filter(|s| !s.is_empty()).collect();
    let base_dir: &[&str] = from_parts
        .split_last()
        .map_or(&[][..], |(_, parent)| parent);

    let target_parts: Vec<&str> = target_emitted
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();

    if from_is_init
        && target_parts.len() > from_parts.len()
        && target_parts[..from_parts.len()] == from_parts[..]
    {
        let rest = target_parts[from_parts.len()..].join("/");
        return format!("@self/{rest}");
    }

    let mut common = 0;
    while common < base_dir.len()
        && common < target_parts.len()
        && base_dir[common] == target_parts[common]
    {
        common += 1;
    }

    if common == target_parts.len() && common > 0 {
        common -= 1;
    }

    let ups = base_dir.len() - common;
    let mut segs: Vec<String> = Vec::new();
    if ups == 0 {
        segs.push(".".to_string());
    } else {
        for _ in 0..ups {
            segs.push("..".to_string());
        }
    }
    for part in &target_parts[common..] {
        segs.push((*part).to_string());
    }
    segs.join("/")
}

/// Returns the on-disk directory for `(scope, realm)` under `project_root`.
pub fn scope_realm_root(
    project_root: &Path,
    config: &RoGridConfig,
    scope: &Scope,
    realm: Realm,
) -> PathBuf {
    match scope {
        Scope::Global => match realm {
            Realm::Server => project_root.join(&config.paths.server),
            Realm::Client => project_root.join(&config.paths.client),
            Realm::Shared => project_root.join(&config.paths.shared),
            Realm::First => project_root.join(config.resolved_first_rel()),
        },
        Scope::Group(g) => project_root
            .join(&config.paths.groups)
            .join(g)
            .join(realm.as_str()),
        Scope::Place(p) => project_root
            .join(&config.paths.places)
            .join(p)
            .join(realm.as_str()),
    }
}

fn parse_realm_segment(seg: &str) -> Option<Realm> {
    match seg {
        "server" => Some(Realm::Server),
        "client" => Some(Realm::Client),
        "shared" => Some(Realm::Shared),
        "first" => Some(Realm::First),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct NetImportRef {
    pub target_scope: Scope,
    pub target_realm: Realm,
    pub target_module: String,
    pub raw_req: String,
    pub span: SourceSpan,
}

#[derive(Debug, Clone)]
pub struct RewriteOutput {
    pub rewritten_source: String,
    pub diagnostics: Vec<Diagnostic>,
    pub net_imports: Vec<NetImportRef>,
    pub rogrid_submodules: Vec<String>,
}

/// Walks `ast` once to collect every string-literal `require(...)` call.
pub fn find_requires(ast: &Ast) -> Vec<RequireOccurrence> {
    let mut finder = RequireFinder { found: Vec::new() };
    finder.visit_ast(ast);
    finder.found
}

/// Rewrites all `@alias` string literals inside `require("...")` while preserving
/// exact line numbers, comments, and formatting 1:1 with `src/`.
#[allow(clippy::too_many_arguments)]
pub fn rewrite_module(
    source: &str,
    ast: &Ast,
    scope: &Scope,
    realm: Realm,
    module_path: &str,
    is_init: bool,
    source_file: &Path,
    project_root: &Path,
    config: &RoGridConfig,
    has_first_modules: bool,
) -> RewriteOutput {
    rewrite_module_with_requires(
        source,
        &find_requires(ast),
        scope,
        realm,
        module_path,
        is_init,
        source_file,
        project_root,
        config,
        has_first_modules,
    )
}

/// Like `rewrite_module`, reusing pre-collected `require(...)` occurrences from Pass 1
/// to avoid a second full-AST traversal.
#[allow(clippy::too_many_arguments)]
pub fn rewrite_module_with_requires(
    source: &str,
    found: &[RequireOccurrence],
    scope: &Scope,
    realm: Realm,
    module_path: &str,
    is_init: bool,
    source_file: &Path,
    project_root: &Path,
    config: &RoGridConfig,
    has_first_modules: bool,
) -> RewriteOutput {
    let mut edits: Vec<ByteEdit> = Vec::new();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let mut net_imports: Vec<NetImportRef> = Vec::new();
    let mut rogrid_submodules: Vec<String> = Vec::new();

    let pm = crate::adapters::create_package_manager(config.package_manager());
    let packages_root = pm
        .packages_dir(project_root, config)
        .unwrap_or_else(|| project_root.join(config.resolved_packages_rel()));
    let server_packages_root = pm
        .server_packages_dir(project_root, config)
        .unwrap_or_else(|| project_root.join(config.resolved_server_packages_rel()));
    let own_realm_root = scope_realm_root(project_root, config, scope, realm);
    let own_emitted_path = scope.emitted_rel_path(realm, module_path);

    for occ in found {
        let req = occ.raw_literal.as_str();
        let span = token_span(&occ.token);

        if let Some(rest) = req.strip_prefix('@') {
            let (alias, subpath) = match rest.split_once('/') {
                Some((a, p)) => (a, Some(p)),
                None => (rest, None),
            };

            if alias == "game" {
                if realm == Realm::First
                    && let Some(sub) = subpath
                {
                    let service = sub.split('/').next().unwrap_or("");
                    if matches!(
                        service,
                        "ReplicatedStorage"
                            | "ServerScriptService"
                            | "ServerStorage"
                            | "StarterPlayer"
                    ) {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_CROSS_REALM,
                                format!(
                                    "ReplicatedFirst module cannot import `{req}` (`{service}` is not available before `game:IsLoaded()`)"
                                ),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span)
                            .with_help(format!(
                                "keep early-startup modules inside `{}/` and use `@first/...`, `@rogrid/boot`, or `@rogrid/place`",
                                config.paths.first
                            )),
                        );
                    }
                }
                continue;
            }
            if alias == "self" {
                continue;
            }

            match alias {
                "rogrid" => match subpath {
                    None => {
                        if realm == Realm::First {
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_CROSS_REALM,
                                    "ReplicatedFirst module cannot import `@rogrid` runtime (ReplicatedStorage may not have replicated before `game:IsLoaded()`)"
                                        .to_string(),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(format!(
                                    "use `require(\"@rogrid/boot\")` or `require(\"@rogrid/place\")` inside `{}/`",
                                    config.paths.first
                                )),
                            );
                        } else {
                            edits.push(ByteEdit {
                                start: occ.start_byte,
                                end: occ.end_byte,
                                replacement: format!(
                                    "{q}@game/ReplicatedStorage/RoGrid/Runtime{q}",
                                    q = occ.quote_char
                                ),
                            });
                        }
                    }
                    Some(sub) if sub.is_empty() || sub.contains('/') => {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                format!(
                                    "invalid `@rogrid` subpath `{req}`; use `require(\"@rogrid\")` or a bundled `@rogrid/<name>` submodule"
                                ),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span)
                            .with_help(format!(
                                "available submodules: {}",
                                assets::submodule_names_list()
                            )),
                        );
                    }
                    Some(sub) => {
                        if let Some(def) = assets::find_submodule(sub) {
                            let allowed = matches!(
                                (def.realm, realm),
                                (SubmoduleRealm::Client, Realm::Client)
                                    | (
                                        SubmoduleRealm::ClientAndFirst,
                                        Realm::Client | Realm::First
                                    )
                                    | (SubmoduleRealm::Server, Realm::Server)
                                    | (SubmoduleRealm::All, _)
                            );
                            if allowed {
                                let target_path = match def.realm {
                                    SubmoduleRealm::Client => {
                                        format!(
                                            "@game/ReplicatedStorage/RoGrid/Modules/{}",
                                            def.name
                                        )
                                    }
                                    SubmoduleRealm::ClientAndFirst => {
                                        if has_first_modules {
                                            format!("@game/ReplicatedFirst/RoGrid/{}", def.name)
                                        } else {
                                            format!(
                                                "@game/ReplicatedStorage/RoGrid/Modules/{}",
                                                def.name
                                            )
                                        }
                                    }
                                    SubmoduleRealm::Server => {
                                        format!(
                                            "@game/ServerScriptService/RoGrid/Modules/{}",
                                            def.name
                                        )
                                    }
                                    SubmoduleRealm::All => {
                                        if realm == Realm::First {
                                            format!("@game/ReplicatedFirst/RoGrid/{}", def.name)
                                        } else {
                                            format!(
                                                "@game/ReplicatedStorage/RoGrid/Modules/{}",
                                                def.name
                                            )
                                        }
                                    }
                                };
                                if !rogrid_submodules.iter().any(|s| s == def.name) {
                                    rogrid_submodules.push(def.name.to_string());
                                }
                                edits.push(ByteEdit {
                                    start: occ.start_byte,
                                    end: occ.end_byte,
                                    replacement: format!("{q}{target_path}{q}", q = occ.quote_char),
                                });
                            } else {
                                let help = match def.realm {
                                    SubmoduleRealm::ClientAndFirst => format!(
                                        "`@rogrid/{}` can only be imported from `{}/` or `{}/`",
                                        def.name, config.paths.client, config.paths.first
                                    ),
                                    SubmoduleRealm::Client | SubmoduleRealm::Server => format!(
                                        "`@rogrid/{}` can only be imported from `{}` modules",
                                        def.name,
                                        def.realm.as_str()
                                    ),
                                    SubmoduleRealm::All => String::new(),
                                };
                                let realm_label = if realm == Realm::First {
                                    "ReplicatedFirst"
                                } else {
                                    realm.as_str()
                                };
                                diagnostics.push(
                                    Diagnostic::error(
                                        codes::IMPORT_CROSS_REALM,
                                        format!(
                                            "{realm_label} module cannot import {}-only submodule `{req}`",
                                            def.realm.as_str()
                                        ),
                                    )
                                    .with_file(source_file.to_path_buf())
                                    .with_span(span)
                                    .with_help(help),
                                );
                            }
                        } else if let Some(def) = assets::find_submodule_case_insensitive(sub) {
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_CASE_MISMATCH,
                                    format!(
                                        "case-sensitivity mismatch in `require(\"{req}\")`: `@rogrid/*` submodules use lowercase names"
                                    ),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(format!(
                                    "use `require(\"@rogrid/{}\")` instead",
                                    def.name
                                )),
                            );
                        } else {
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_UNKNOWN_ALIAS,
                                    format!("unknown `@rogrid` submodule `{req}`"),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(format!(
                                    "available submodules: {}",
                                    assets::submodule_names_list()
                                )),
                            );
                        }
                    }
                },

                "shared" | "first" | "server" | "client" => {
                    let target_realm = parse_realm_segment(alias).unwrap();
                    let Some(sub) = subpath.filter(|s| !s.is_empty()) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                format!("missing module path after `@{alias}/`"),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    };
                    handle_direct_module_import(
                        occ,
                        req,
                        span,
                        scope,
                        realm,
                        &own_emitted_path,
                        is_init,
                        &Scope::Global,
                        target_realm,
                        sub,
                        source_file,
                        project_root,
                        config,
                        has_first_modules,
                        &mut edits,
                        &mut diagnostics,
                    );
                }

                "places" | "groups" => {
                    let is_places = alias == "places";
                    let Some(sub) = subpath.filter(|s| !s.is_empty()) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                format!("expected `@{alias}/<id>/<realm>/<Module>` in `{req}`"),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    };
                    let parts: Vec<&str> = sub.splitn(3, '/').collect();
                    if parts.len() < 3 || parts[0].is_empty() || parts[2].is_empty() {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                format!(
                                    "invalid `@{alias}` path `{req}`; expected `@{alias}/<id>/<realm>/<Module>`"
                                ),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    }
                    let scope_name = parts[0];
                    let Some(target_realm) = parse_realm_segment(parts[1]) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                format!(
                                    "invalid realm `{}` in `{req}`; expected `server`, `client`, `shared`, or `first`",
                                    parts[1]
                                ),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    };
                    let target_mod = parts[2];

                    let target_scope = if is_places {
                        if !config.places.contains_key(scope_name) {
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_NOT_FOUND,
                                    format!(
                                        "unknown place `{scope_name}` in `require(\"{req}\")`"
                                    ),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(format!(
                                    "declare `[places.{scope_name}]` in `rogrid.toml` or check the place ID"
                                )),
                            );
                            continue;
                        }
                        Scope::Place(scope_name.to_string())
                    } else {
                        if !config.groups.contains_key(scope_name) {
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_NOT_FOUND,
                                    format!(
                                        "unknown group `{scope_name}` in `require(\"{req}\")`"
                                    ),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(format!(
                                    "declare `[groups.{scope_name}]` in `rogrid.toml` or check the group ID"
                                )),
                            );
                            continue;
                        }
                        Scope::Group(scope_name.to_string())
                    };

                    handle_direct_module_import(
                        occ,
                        req,
                        span,
                        scope,
                        realm,
                        &own_emitted_path,
                        is_init,
                        &target_scope,
                        target_realm,
                        target_mod,
                        source_file,
                        project_root,
                        config,
                        has_first_modules,
                        &mut edits,
                        &mut diagnostics,
                    );
                }

                "net" => {
                    let Some(sub) = subpath.filter(|s| !s.is_empty()) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                "expected `@net/server/<Module>`, `@net/client/<Module>`, `@net/groups/<group>/{server,client}/<Module>`, or `@net/places/<place>/{server,client}/<Module>`"
                                    .to_string(),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    };

                    let parsed_net = parse_net_subpath(sub, req, source_file, span, config);
                    let (target_scope, target_realm, target_mod) = match parsed_net {
                        Ok(v) => v,
                        Err(d) => {
                            diagnostics.push(d);
                            continue;
                        }
                    };

                    if !scope.can_import(&target_scope, config) {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_CROSS_PLACE,
                                format!(
                                    "{} module cannot import `{req}` from {}",
                                    scope.display_label(),
                                    target_scope.display_label()
                                ),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span)
                            .with_help(
                                "a module can only import from global code, its own scope, or groups attached to its place",
                            ),
                        );
                        continue;
                    }

                    let target_root =
                        scope_realm_root(project_root, config, &target_scope, target_realm);
                    match (target_realm, realm) {
                        (Realm::Server, Realm::Client) | (Realm::Client, Realm::Server) => {
                            if check_module_exists(
                                &target_root,
                                target_mod,
                                req,
                                source_file,
                                span,
                                &mut diagnostics,
                            ) {
                                let runtime_rel =
                                    target_scope.net_runtime_rel_path(target_realm, target_mod);
                                net_imports.push(NetImportRef {
                                    target_scope: target_scope.clone(),
                                    target_realm,
                                    target_module: target_mod.to_string(),
                                    raw_req: req.to_string(),
                                    span,
                                });
                                edits.push(ByteEdit {
                                    start: occ.start_byte,
                                    end: occ.end_byte,
                                    replacement: format!(
                                        "{q}@game/ReplicatedStorage/RoGrid/Net/{runtime_rel}{q}",
                                        q = occ.quote_char
                                    ),
                                });
                            }
                        }
                        (Realm::Server, Realm::Server) => {
                            let direct = target_scope.alias_path(Realm::Server, target_mod);
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_CROSS_REALM,
                                    format!(
                                        "server module should not import client network view `{req}`"
                                    ),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(format!("use \"{direct}\" directly")),
                            );
                        }
                        (Realm::Client, Realm::Client) => {
                            let direct = target_scope.alias_path(Realm::Client, target_mod);
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_CROSS_REALM,
                                    format!(
                                        "client module should not import server network view `{req}`"
                                    ),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(format!("use \"{direct}\" directly")),
                            );
                        }
                        (_, Realm::Shared | Realm::First) => {
                            let realm_label = if realm == Realm::First {
                                "ReplicatedFirst"
                            } else {
                                realm.as_str()
                            };
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_CROSS_REALM,
                                    format!(
                                        "{realm_label} module cannot import network view `{req}`"
                                    ),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span),
                            );
                        }
                        _ => {}
                    }
                }

                "packages" => {
                    let Some(sub) = subpath.filter(|s| !s.is_empty()) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                "missing package path after `@packages/`".to_string(),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    };
                    if realm == Realm::First {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_CROSS_REALM,
                                format!(
                                    "ReplicatedFirst module cannot import `{req}` (ReplicatedStorage/Packages may not have replicated before `game:IsLoaded()`)"
                                ),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span)
                            .with_help(format!(
                                "keep `{}/` self-contained using `@first/*`, `@rogrid/boot`, and `@rogrid/place`",
                                config.paths.first
                            )),
                        );
                        continue;
                    }
                    if check_package_exists(
                        &packages_root,
                        sub,
                        req,
                        source_file,
                        span,
                        &mut diagnostics,
                    ) {
                        edits.push(ByteEdit {
                            start: occ.start_byte,
                            end: occ.end_byte,
                            replacement: format!(
                                "{q}@game/ReplicatedStorage/Packages/{sub}{q}",
                                q = occ.quote_char
                            ),
                        });
                    }
                }

                "serverpackages" => {
                    let Some(sub) = subpath.filter(|s| !s.is_empty()) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                "missing package path after `@serverpackages/`".to_string(),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    };
                    if realm != Realm::Server {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_CROSS_REALM,
                                format!(
                                    "{} module cannot import server-only package `{req}`",
                                    realm.as_str()
                                ),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    }
                    if check_package_exists(
                        &server_packages_root,
                        sub,
                        req,
                        source_file,
                        span,
                        &mut diagnostics,
                    ) {
                        edits.push(ByteEdit {
                            start: occ.start_byte,
                            end: occ.end_byte,
                            replacement: format!(
                                "{q}@game/ServerStorage/ServerPackages/{sub}{q}",
                                q = occ.quote_char
                            ),
                        });
                    }
                }

                unknown => {
                    diagnostics.push(
                        Diagnostic::error(
                            codes::IMPORT_UNKNOWN_ALIAS,
                            format!("unknown RoGrid require alias `@{unknown}` in `{req}`"),
                        )
                        .with_file(source_file.to_path_buf())
                        .with_span(span)
                        .with_help(
                            "supported aliases: `@rogrid`, `@rogrid/*`, `@shared/*`, `@server/*`, `@client/*`, `@first/*`, `@places/*`, `@groups/*`, `@net/*`, `@packages/*`, `@serverpackages/*`",
                        ),
                    );
                }
            }
        } else if req.starts_with("./") || req.starts_with("../") {
            let own_dir = source_file.parent().unwrap_or(&own_realm_root);
            let base_dir = if is_init {
                own_dir.parent().unwrap_or(own_dir)
            } else {
                own_dir
            };
            let target_rel = fs_util::normalize_lexical(&base_dir.join(req));
            let realm_norm = fs_util::normalize_lexical(&own_realm_root);

            if let Ok(inside_realm) = target_rel.strip_prefix(&realm_norm) {
                let posix = fs_util::to_posix(inside_realm);
                if realm == Realm::First && (posix == "main" || posix == "main/init") {
                    diagnostics.push(
                        Diagnostic::error(
                            codes::IMPORT_CROSS_REALM,
                            format!(
                                "cannot import entry module `{req}`; requiring `first/main.luau` can deadlock startup"
                            ),
                        )
                        .with_file(source_file.to_path_buf())
                        .with_span(span)
                        .with_help(
                            "move shared early-startup helpers into another module under `first/`",
                        ),
                    );
                    continue;
                }
                let before_len = diagnostics.len();
                let found = check_module_exists(
                    &own_realm_root,
                    &posix,
                    req,
                    source_file,
                    span,
                    &mut diagnostics,
                );
                if !found
                    && is_init
                    && let Some(sub) = req.strip_prefix("./")
                {
                    let child_candidate = fs_util::normalize_lexical(&own_dir.join(sub));
                    if let Ok(child_rel) = child_candidate.strip_prefix(&realm_norm)
                        && !matches!(
                            fs_util::resolve_luau_module(
                                &own_realm_root,
                                &fs_util::to_posix(child_rel)
                            ),
                            PathResolution::NotFound
                        )
                        && let Some(diag) = diagnostics.get_mut(before_len)
                    {
                        diag.help = Some(
                            format!(
                                "inside an `init.luau` module, `./` resolves sibling modules; use `@self/{sub}` to require a child module"
                            )
                            .into(),
                        );
                    }
                }
            } else {
                diagnostics.push(
                    Diagnostic::error(
                        codes::IMPORT_CROSS_REALM,
                        format!(
                            "relative require `{req}` escapes `{}` ({}) boundary",
                            realm.as_str(),
                            scope.display_label()
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help("use `@shared/*`, `@places/*`, `@groups/*`, or `@net/*` for cross-realm or cross-scope imports"),
                );
            }
        }
    }

    // Apply edits from right to left so earlier byte offsets stay valid.
    edits.sort_by_key(|a| std::cmp::Reverse(a.start));
    let mut rewritten = source.to_string();
    for edit in edits {
        if edit.start <= edit.end && edit.end <= rewritten.len() {
            rewritten.replace_range(edit.start..edit.end, &edit.replacement);
        }
    }

    debug_assert_eq!(
        source.lines().count(),
        rewritten.lines().count(),
        "line-preserving rewriter must never change line count"
    );

    RewriteOutput {
        rewritten_source: rewritten,
        diagnostics,
        net_imports,
        rogrid_submodules,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_direct_module_import(
    occ: &RequireOccurrence,
    req: &str,
    span: SourceSpan,
    from_scope: &Scope,
    from_realm: Realm,
    from_emitted_path: &str,
    from_is_init: bool,
    target_scope: &Scope,
    target_realm: Realm,
    target_mod: &str,
    source_file: &Path,
    project_root: &Path,
    config: &RoGridConfig,
    has_first_modules: bool,
    edits: &mut Vec<ByteEdit>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    // 1. Scope visibility check (cross-place / cross-group boundary)
    if !from_scope.can_import(target_scope, config) {
        diagnostics.push(
            Diagnostic::error(
                codes::IMPORT_CROSS_PLACE,
                format!(
                    "{} module cannot import `{req}` from {}",
                    from_scope.display_label(),
                    target_scope.display_label()
                ),
            )
            .with_file(source_file.to_path_buf())
            .with_span(span)
            .with_help(
                "a module can only import from global code (`src/`), its own scope, or groups attached to its place",
            ),
        );
        return;
    }

    let target_root = scope_realm_root(project_root, config, target_scope, target_realm);
    let target_emitted = target_scope.emitted_rel_path(target_realm, target_mod);

    // 2. Realm boundary check
    match target_realm {
        Realm::Shared => {
            if from_realm == Realm::First {
                diagnostics.push(
                    Diagnostic::error(
                        codes::IMPORT_CROSS_REALM,
                        format!(
                            "ReplicatedFirst module cannot import `{req}` (ReplicatedStorage may not have replicated before `game:IsLoaded()`)"
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help(
                        "move modules needed during early startup into `first/` and import via `@first/...` or `@places/<id>/first/...`",
                    ),
                );
                return;
            }
            if check_module_exists(
                &target_root,
                target_mod,
                req,
                source_file,
                span,
                diagnostics,
            ) {
                edits.push(ByteEdit {
                    start: occ.start_byte,
                    end: occ.end_byte,
                    replacement: format!(
                        "{q}@game/ReplicatedStorage/RoGrid/{target_emitted}{q}",
                        q = occ.quote_char
                    ),
                });
            }
        }
        Realm::First => match from_realm {
            Realm::First | Realm::Client => {
                if !has_first_modules && !target_root.is_dir() {
                    diagnostics.push(
                        Diagnostic::error(
                            codes::IMPORT_NOT_FOUND,
                            format!(
                                "cannot import `{req}` because `{}` has no Luau modules",
                                fs_util::to_posix(&target_root)
                            ),
                        )
                        .with_file(source_file.to_path_buf())
                        .with_span(span),
                    );
                    return;
                }
                let normalized_sub = target_mod.trim_end_matches('/');
                if normalized_sub == "main" || normalized_sub == "main/init" {
                    diagnostics.push(
                        Diagnostic::error(
                            codes::IMPORT_CROSS_REALM,
                            format!(
                                "cannot import entry module `{req}`; requiring a `first/main` module can deadlock startup"
                            ),
                        )
                        .with_file(source_file.to_path_buf())
                        .with_span(span)
                        .with_help(
                            "move shared early-startup helpers into another module under `first/` (for example `@first/Theme`)",
                        ),
                    );
                    return;
                }
                if check_module_exists(
                    &target_root,
                    target_mod,
                    req,
                    source_file,
                    span,
                    diagnostics,
                ) {
                    edits.push(ByteEdit {
                        start: occ.start_byte,
                        end: occ.end_byte,
                        replacement: format!(
                            "{q}@game/ReplicatedFirst/RoGrid/{target_emitted}{q}",
                            q = occ.quote_char
                        ),
                    });
                }
            }
            Realm::Server | Realm::Shared => {
                diagnostics.push(
                    Diagnostic::error(
                        codes::IMPORT_CROSS_REALM,
                        format!(
                            "{} module cannot import ReplicatedFirst module `{req}`",
                            from_realm.as_str()
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help(
                        "ReplicatedFirst modules can only be imported from `first` and `client` modules",
                    ),
                );
            }
        },
        Realm::Server => match from_realm {
            Realm::Server => {
                if check_module_exists(
                    &target_root,
                    target_mod,
                    req,
                    source_file,
                    span,
                    diagnostics,
                ) {
                    edits.push(ByteEdit {
                        start: occ.start_byte,
                        end: occ.end_byte,
                        replacement: format!(
                            "{q}@game/ServerScriptService/RoGrid/{target_emitted}{q}",
                            q = occ.quote_char
                        ),
                    });
                }
            }
            Realm::Client => {
                let net_alt = target_scope.net_alias_path(Realm::Server, target_mod);
                diagnostics.push(
                    Diagnostic::error(
                        codes::IMPORT_CROSS_REALM,
                        format!("client module cannot import server module `{req}`"),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help(format!("use \"{net_alt}\" instead")),
                );
            }
            Realm::Shared | Realm::First => {
                let realm_label = if from_realm == Realm::First {
                    "ReplicatedFirst"
                } else {
                    from_realm.as_str()
                };
                diagnostics.push(
                    Diagnostic::error(
                        codes::IMPORT_CROSS_REALM,
                        format!("{realm_label} module cannot import server-only module `{req}`"),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help(format!(
                        "move shared types/utilities into `{}/` and import via `@shared/...`",
                        config.paths.shared
                    )),
                );
            }
        },
        Realm::Client => match from_realm {
            Realm::Client => {
                if check_module_exists(
                    &target_root,
                    target_mod,
                    req,
                    source_file,
                    span,
                    diagnostics,
                ) {
                    let rel = compute_client_relative_path(
                        from_emitted_path,
                        from_is_init,
                        &target_emitted,
                    );
                    edits.push(ByteEdit {
                        start: occ.start_byte,
                        end: occ.end_byte,
                        replacement: format!("{q}{rel}{q}", q = occ.quote_char),
                    });
                }
            }
            Realm::Server => {
                let net_alt = target_scope.net_alias_path(Realm::Client, target_mod);
                diagnostics.push(
                    Diagnostic::error(
                        codes::IMPORT_CROSS_REALM,
                        format!("server module cannot import client module `{req}`"),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help(format!("use \"{net_alt}\" instead")),
                );
            }
            Realm::Shared => {
                diagnostics.push(
                    Diagnostic::error(
                        codes::IMPORT_CROSS_REALM,
                        format!("shared module cannot import client-only module `{req}`"),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help(
                        "move shared types/utilities into `src/shared/` and import via `@shared/...`",
                    ),
                );
            }
            Realm::First => {
                diagnostics.push(
                    Diagnostic::error(
                        codes::IMPORT_CROSS_REALM,
                        format!(
                            "ReplicatedFirst module cannot import client module `{req}` (StarterPlayerScripts is not available at frame 0)"
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help(format!(
                        "move shared early-startup modules into `{}/` and import them via `@first/...` from `{}/`",
                        config.paths.first, config.paths.client
                    )),
                );
            }
        },
    }
}

fn parse_net_subpath<'a>(
    sub: &'a str,
    full_req: &str,
    source_file: &Path,
    span: SourceSpan,
    config: &RoGridConfig,
) -> Result<(Scope, Realm, &'a str), Diagnostic> {
    if let Some(target) = sub.strip_prefix("server/")
        && !target.is_empty()
    {
        return Ok((Scope::Global, Realm::Server, target));
    }
    if let Some(target) = sub.strip_prefix("client/")
        && !target.is_empty()
    {
        return Ok((Scope::Global, Realm::Client, target));
    }
    if let Some(rest) = sub.strip_prefix("places/") {
        let parts: Vec<&str> = rest.splitn(3, '/').collect();
        if parts.len() == 3 && !parts[0].is_empty() && !parts[2].is_empty() {
            let place_id = parts[0];
            if !config.places.contains_key(place_id) {
                return Err(Diagnostic::error(
                    codes::IMPORT_NOT_FOUND,
                    format!("unknown place `{place_id}` in `require(\"{full_req}\")`"),
                )
                .with_file(source_file.to_path_buf())
                .with_span(span));
            }
            return match parts[1] {
                "server" => Ok((Scope::Place(place_id.to_string()), Realm::Server, parts[2])),
                "client" => Ok((Scope::Place(place_id.to_string()), Realm::Client, parts[2])),
                other => Err(Diagnostic::error(
                    codes::IMPORT_UNKNOWN_ALIAS,
                    format!(
                        "invalid `@net` realm `{other}` in `{full_req}`; expected `server` or `client`"
                    ),
                )
                .with_file(source_file.to_path_buf())
                .with_span(span)),
            };
        }
    }
    if let Some(rest) = sub.strip_prefix("groups/") {
        let parts: Vec<&str> = rest.splitn(3, '/').collect();
        if parts.len() == 3 && !parts[0].is_empty() && !parts[2].is_empty() {
            let group_id = parts[0];
            if !config.groups.contains_key(group_id) {
                return Err(Diagnostic::error(
                    codes::IMPORT_NOT_FOUND,
                    format!("unknown group `{group_id}` in `require(\"{full_req}\")`"),
                )
                .with_file(source_file.to_path_buf())
                .with_span(span));
            }
            return match parts[1] {
                "server" => Ok((Scope::Group(group_id.to_string()), Realm::Server, parts[2])),
                "client" => Ok((Scope::Group(group_id.to_string()), Realm::Client, parts[2])),
                other => Err(Diagnostic::error(
                    codes::IMPORT_UNKNOWN_ALIAS,
                    format!(
                        "invalid `@net` realm `{other}` in `{full_req}`; expected `server` or `client`"
                    ),
                )
                .with_file(source_file.to_path_buf())
                .with_span(span)),
            };
        }
    }

    Err(Diagnostic::error(
        codes::IMPORT_UNKNOWN_ALIAS,
        format!(
            "invalid `@net` path `{full_req}`; expected `@net/server/...`, `@net/client/...`, `@net/groups/<group>/{{server,client}}/...`, or `@net/places/<place>/{{server,client}}/...`"
        ),
    )
    .with_file(source_file.to_path_buf())
    .with_span(span))
}

fn check_module_exists(
    base_dir: &Path,
    subpath: &str,
    full_req: &str,
    source_file: &Path,
    span: SourceSpan,
    diagnostics: &mut Vec<Diagnostic>,
) -> bool {
    check_resolution_exists(
        fs_util::resolve_luau_module(base_dir, subpath),
        base_dir,
        full_req,
        source_file,
        span,
        diagnostics,
    )
}

fn check_package_exists(
    base_dir: &Path,
    subpath: &str,
    full_req: &str,
    source_file: &Path,
    span: SourceSpan,
    diagnostics: &mut Vec<Diagnostic>,
) -> bool {
    check_resolution_exists(
        fs_util::resolve_package_module(base_dir, subpath),
        base_dir,
        full_req,
        source_file,
        span,
        diagnostics,
    )
}

fn check_resolution_exists(
    resolution: PathResolution,
    base_dir: &Path,
    full_req: &str,
    source_file: &Path,
    span: SourceSpan,
    diagnostics: &mut Vec<Diagnostic>,
) -> bool {
    match resolution {
        PathResolution::Exact(_) => true,
        PathResolution::CaseMismatch {
            requested, actual, ..
        } => {
            diagnostics.push(
                Diagnostic::error(
                    codes::IMPORT_CASE_MISMATCH,
                    format!(
                        "case-sensitivity mismatch in `require(\"{full_req}\")`: requested `{requested}`, but on disk it is `{actual}`"
                    ),
                )
                .with_file(source_file.to_path_buf())
                .with_span(span)
                .with_help(format!(
                    "update the require path to match exact casing `{actual}`"
                )),
            );
            false
        }
        PathResolution::NotFound => {
            diagnostics.push(
                Diagnostic::error(
                    codes::IMPORT_NOT_FOUND,
                    format!(
                        "module `{full_req}` not found (expected under `{}`)",
                        fs_util::to_posix(base_dir)
                    ),
                )
                .with_file(source_file.to_path_buf())
                .with_span(span),
            );
            false
        }
    }
}

/// Extracts `(local_var_name, raw_require_string, string_start_byte, span)` for canonical
/// top-level `local X = require("...")` bindings (with no chained suffix or cast).
pub fn extract_top_level_requires(ast: &Ast) -> Vec<(String, String, usize, SourceSpan)> {
    let mut out = Vec::new();
    for stmt in ast.nodes().stmts() {
        if let full_moon::ast::Stmt::LocalAssignment(assign) = stmt {
            let names: Vec<_> = assign.names().iter().collect();
            let exprs: Vec<_> = assign.expressions().iter().collect();
            for (name_tok, expr) in names.into_iter().zip(exprs) {
                if let Expression::FunctionCall(call) = expr {
                    let is_require = match call.prefix() {
                        Prefix::Name(tok) => tok.token().to_string().trim() == "require",
                        _ => false,
                    };
                    if !is_require {
                        continue;
                    }
                    let mut suffixes = call.suffixes();
                    if let Some(Suffix::Call(full_moon::ast::Call::AnonymousCall(args))) =
                        suffixes.next()
                        && suffixes.next().is_none()
                        && let Some(str_tok) = extract_single_string_arg(args)
                        && let TokenType::StringLiteral { literal, .. } = str_tok.token_type()
                    {
                        out.push((
                            name_tok.token().to_string().trim().to_string(),
                            literal.to_string(),
                            str_tok.token().start_position().bytes(),
                            token_span(str_tok),
                        ));
                    }
                }
            }
        }
    }
    out
}

/// Filters pre-collected `require(...)` occurrences for `@rogrid` and bundled DataStore
/// submodules so non-canonical bindings are diagnosed without a second AST traversal.
pub fn filter_rogrid_and_datastore_requires(
    requires: &[RequireOccurrence],
) -> impl Iterator<Item = (&str, usize, SourceSpan)> {
    requires
        .iter()
        .filter(|occ| {
            matches!(
                occ.raw_literal.as_str(),
                "@rogrid" | "@rogrid/profilestore" | "@rogrid/lapis" | "@rogrid/lyra"
            )
        })
        .map(|occ| {
            (
                occ.raw_literal.as_str(),
                occ.start_byte,
                token_span(&occ.token),
            )
        })
}

/// Resolves a module require alias string to its `(Scope, Realm, module_path)` key for `TypeIndex`.
pub fn resolve_alias_to_key(raw: &str) -> Option<(Scope, Realm, String)> {
    if let Some(rest) = raw.strip_prefix("@shared/") {
        Some((Scope::Global, Realm::Shared, rest.to_string()))
    } else if let Some(rest) = raw.strip_prefix("@server/") {
        Some((Scope::Global, Realm::Server, rest.to_string()))
    } else if let Some(rest) = raw.strip_prefix("@first/") {
        Some((Scope::Global, Realm::First, rest.to_string()))
    } else if let Some(rest) = raw.strip_prefix("@client/") {
        Some((Scope::Global, Realm::Client, rest.to_string()))
    } else if let Some(rest) = raw.strip_prefix("@groups/") {
        let parts: Vec<&str> = rest.splitn(3, '/').collect();
        if parts.len() == 3 && !parts[0].is_empty() && !parts[2].is_empty() {
            let realm = parse_realm_segment(parts[1])?;
            return Some((
                Scope::Group(parts[0].to_string()),
                realm,
                parts[2].to_string(),
            ));
        }
        None
    } else if let Some(rest) = raw.strip_prefix("@places/") {
        let parts: Vec<&str> = rest.splitn(3, '/').collect();
        if parts.len() == 3 && !parts[0].is_empty() && !parts[2].is_empty() {
            let realm = parse_realm_segment(parts[1])?;
            return Some((
                Scope::Place(parts[0].to_string()),
                realm,
                parts[2].to_string(),
            ));
        }
        None
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_relative_paths() {
        assert_eq!(
            compute_client_relative_path("Client/main", false, "Client/ui/Notifications"),
            "./ui/Notifications"
        );
        assert_eq!(
            compute_client_relative_path("Client/ui/Notifications", false, "Client/main"),
            "../main"
        );
        assert_eq!(
            compute_client_relative_path("Client/ui/Notifications", false, "Client/ui/Toast"),
            "./Toast"
        );
        assert_eq!(
            compute_client_relative_path("Client/ui", true, "Client/ui/Notifications"),
            "@self/Notifications"
        );
        assert_eq!(
            compute_client_relative_path("Client/ui", true, "Client/main"),
            "./main"
        );
        assert_eq!(
            compute_client_relative_path("Client/a/b/c", false, "Client/a/b"),
            "../b"
        );
        assert_eq!(
            compute_client_relative_path("Client/a/b/d/c", false, "Client/a/b"),
            "../../b"
        );
        // Cross-scope client imports inside `StarterPlayerScripts/RoGrid/`
        assert_eq!(
            compute_client_relative_path("Places/trench/Client/BossUI", false, "Client/Hud"),
            "../../../Client/Hud"
        );
        assert_eq!(
            compute_client_relative_path(
                "Places/trench/Client/ui",
                true,
                "Groups/seas/Client/FishHud"
            ),
            "../../../Groups/seas/Client/FishHud"
        );
        assert_eq!(
            compute_client_relative_path(
                "Places/trench/Client/ui",
                true,
                "Places/trench/Client/ui/Button"
            ),
            "@self/Button"
        );
    }
}
