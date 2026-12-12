use std::path::Path;

use full_moon::ast::{Ast, Expression, FunctionArgs, FunctionCall, Prefix, Suffix};
use full_moon::tokenizer::{TokenReference, TokenType};
use full_moon::visitors::Visitor;

use crate::assets::{self, SubmoduleRealm};
use crate::config::RoGridConfig;
use crate::diagnostics::{Diagnostic, codes};
use crate::fs_util::{self, PathResolution};
use crate::ir::Realm;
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

        // Only inspect the first call suffix (`require("...")` or `require "..."`).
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
/// inside `Client/`, avoiding the `StarterPlayerScripts` vs `PlayerScripts` double-module bug.
fn compute_client_relative_path(
    from_module: &str,
    from_is_init: bool,
    target_module: &str,
) -> String {
    // Determine the Instance directory of `script.Parent` for `from_module`:
    // - Regular file `main.luau` -> parent is `Client` (dir = [])
    // - Regular file `ui/Notifications.luau` -> parent is `Client/ui` (dir = ["ui"])
    // - Init file `ui/init.luau` -> `script` IS `Client/ui`, so `script.Parent` is `Client` (dir = [])
    let from_parts: Vec<&str> = from_module.split('/').filter(|s| !s.is_empty()).collect();
    let base_dir: &[&str] = from_parts
        .split_last()
        .map_or(&[][..], |(_, parent)| parent);

    let target_parts: Vec<&str> = target_module.split('/').filter(|s| !s.is_empty()).collect();

    // Special case: if `from_is_init` and target is a child inside `from_module` (e.g. `ui/init.luau` -> `ui/Helper`),
    // in Roblox `@self/Helper` resolves children of the init ModuleScript itself.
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

    // If `target_parts` is a prefix of `base_dir` (e.g. `a/b/c.luau` requiring ancestor init module
    // `a/b`), step one extra level above `target_parts` so the path ends with the module's name
    // (`../b` or `../../b`) instead of bare `.` or `..` which Luau require-by-string rejects.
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

#[derive(Debug, Clone)]
pub struct NetImportRef {
    pub target_realm: Realm,
    pub target_module: String,
    pub raw_req: String,
    pub span: crate::diagnostics::SourceSpan,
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

    let pm = crate::adapters::create_package_manager(config.package_manager);
    let server_root = project_root.join(&config.paths.server);
    let client_root = project_root.join(&config.paths.client);
    let shared_root = project_root.join(&config.paths.shared);
    let first_root = project_root.join(config.resolved_first_rel());
    let packages_root = pm
        .packages_dir(project_root, config)
        .unwrap_or_else(|| project_root.join(config.resolved_packages_rel()));
    let server_packages_root = pm
        .server_packages_dir(project_root, config)
        .unwrap_or_else(|| project_root.join(config.resolved_server_packages_rel()));

    for occ in found {
        let req = occ.raw_literal.as_str();
        let span = token_span(&occ.token);

        if let Some(rest) = req.strip_prefix('@') {
            let (alias, subpath) = match rest.split_once('/') {
                Some((a, p)) => (a, Some(p)),
                None => (rest, None),
            };

            // Already a native Roblox require path (`@game/...` or `@self/...`).
            // Leave untouched except in `Realm::First`, where `@game/<non-ReplicatedFirst>`
            // targets services that are not guaranteed replicated before `game:IsLoaded()`.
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
                                "keep early-startup modules inside `{}/` and use `@first/...` or `@rogrid/boot`",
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
                                    "use `require(\"@rogrid/boot\")` inside `{}/` to coordinate client startup",
                                    config.paths.first
                                )),
                            );
                        } else {
                            edits.push(ByteEdit {
                                start: occ.start_byte,
                                end: occ.end_byte,
                                replacement: format!(
                                    "{q}@game/ReplicatedStorage/RoGrid{q}",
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
                                            "@game/ServerScriptService/RoGridModules/{}",
                                            def.name
                                        )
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
                                        "`@rogrid/{}` can only be imported from `src/{}/`",
                                        def.name,
                                        def.realm.as_str()
                                    ),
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

                "shared" => {
                    let Some(sub) = subpath.filter(|s| !s.is_empty()) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                "missing module path after `@shared/`".to_string(),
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
                                    "ReplicatedFirst module cannot import `{req}` (ReplicatedStorage may not have replicated before `game:IsLoaded()`)"
                                ),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span)
                            .with_help(format!(
                                "move modules needed during early startup into `{}/` and import them via `@first/...` from both `{}/` and `{}/`",
                                config.paths.first, config.paths.first, config.paths.client
                            )),
                        );
                        continue;
                    }
                    if check_module_exists(
                        &shared_root,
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
                                "{q}@game/ReplicatedStorage/Shared/{sub}{q}",
                                q = occ.quote_char
                            ),
                        });
                    }
                }

                "first" => {
                    let Some(sub) = subpath.filter(|s| !s.is_empty()) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                "missing module path after `@first/`".to_string(),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    };
                    match realm {
                        Realm::First | Realm::Client => {
                            if !has_first_modules {
                                diagnostics.push(
                                    Diagnostic::error(
                                        codes::IMPORT_NOT_FOUND,
                                        format!(
                                            "cannot import `{req}` because `{}` has no Luau modules",
                                            config.paths.first
                                        ),
                                    )
                                    .with_file(source_file.to_path_buf())
                                    .with_span(span)
                                    .with_help(format!(
                                        "create `{}/{sub}.luau` or configure `[paths] first = \"...\"` in `rogrid.toml`",
                                        config.paths.first
                                    )),
                                );
                                continue;
                            }
                            let normalized_sub = sub.trim_end_matches('/');
                            if normalized_sub == "main" || normalized_sub == "main/init" {
                                diagnostics.push(
                                    Diagnostic::error(
                                        codes::IMPORT_CROSS_REALM,
                                        format!(
                                            "cannot import entry module `{req}`; requiring `@first/main` can deadlock startup"
                                        ),
                                    )
                                    .with_file(source_file.to_path_buf())
                                    .with_span(span)
                                    .with_help(format!(
                                        "move shared early-startup helpers into another module under `{}/` (for example `@first/Theme`)",
                                        config.paths.first
                                    )),
                                );
                                continue;
                            }
                            if check_module_exists(
                                &first_root,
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
                                        "{q}@game/ReplicatedFirst/First/{sub}{q}",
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
                                        realm.as_str()
                                    ),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(
                                    "`@first/*` modules can only be imported from `src/first/` and `src/client/`",
                                ),
                            );
                        }
                    }
                }

                "server" => {
                    let Some(sub) = subpath.filter(|s| !s.is_empty()) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                "missing module path after `@server/`".to_string(),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    };
                    match realm {
                        Realm::Server => {
                            if check_module_exists(
                                &server_root,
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
                                        "{q}@game/ServerScriptService/Server/{sub}{q}",
                                        q = occ.quote_char
                                    ),
                                });
                            }
                        }
                        Realm::Client => {
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_CROSS_REALM,
                                    format!("client module cannot import server module `{req}`"),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(format!("use \"@net/server/{sub}\" instead")),
                            );
                        }
                        Realm::Shared | Realm::First => {
                            let realm_label = if realm == Realm::First {
                                "ReplicatedFirst"
                            } else {
                                realm.as_str()
                            };
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_CROSS_REALM,
                                    format!(
                                        "{realm_label} module cannot import server-only module `{req}`"
                                    ),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(format!(
                                    "move shared types/utilities into `{}/` and import via `@shared/...`",
                                    config.paths.shared
                                )),
                            );
                        }
                    }
                }

                "client" => {
                    let Some(sub) = subpath.filter(|s| !s.is_empty()) else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                "missing module path after `@client/`".to_string(),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    };
                    match realm {
                        Realm::Client => {
                            if check_module_exists(
                                &client_root,
                                sub,
                                req,
                                source_file,
                                span,
                                &mut diagnostics,
                            ) {
                                let rel = compute_client_relative_path(module_path, is_init, sub);
                                edits.push(ByteEdit {
                                    start: occ.start_byte,
                                    end: occ.end_byte,
                                    replacement: format!("{q}{rel}{q}", q = occ.quote_char),
                                });
                            }
                        }
                        Realm::Server => {
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_CROSS_REALM,
                                    format!("server module cannot import client module `{req}`"),
                                )
                                .with_file(source_file.to_path_buf())
                                .with_span(span)
                                .with_help(format!("use \"@net/client/{sub}\" instead")),
                            );
                        }
                        Realm::Shared => {
                            diagnostics.push(
                                Diagnostic::error(
                                    codes::IMPORT_CROSS_REALM,
                                    format!(
                                        "shared module cannot import client-only module `{req}`"
                                    ),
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
                    }
                }

                "net" => {
                    let Some(sub) = subpath else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                "expected `@net/server/<Module>` or `@net/client/<Module>`"
                                    .to_string(),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
                        continue;
                    };

                    if let Some(target) = sub.strip_prefix("server/") {
                        match realm {
                            Realm::Client => {
                                if check_module_exists(
                                    &server_root,
                                    target,
                                    req,
                                    source_file,
                                    span,
                                    &mut diagnostics,
                                ) {
                                    net_imports.push(NetImportRef {
                                        target_realm: Realm::Server,
                                        target_module: target.to_string(),
                                        raw_req: req.to_string(),
                                        span,
                                    });
                                    edits.push(ByteEdit {
                                        start: occ.start_byte,
                                        end: occ.end_byte,
                                        replacement: format!(
                                            "{q}@game/ReplicatedStorage/Net/Server/{target}{q}",
                                            q = occ.quote_char
                                        ),
                                    });
                                }
                            }
                            Realm::Server => {
                                diagnostics.push(
                                    Diagnostic::error(
                                        codes::IMPORT_CROSS_REALM,
                                        format!(
                                            "server module should not import client network view `{req}`"
                                        ),
                                    )
                                    .with_file(source_file.to_path_buf())
                                    .with_span(span)
                                    .with_help(format!("use \"@server/{target}\" directly")),
                                );
                            }
                            Realm::Shared | Realm::First => {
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
                        }
                    } else if let Some(target) = sub.strip_prefix("client/") {
                        match realm {
                            Realm::Server => {
                                if check_module_exists(
                                    &client_root,
                                    target,
                                    req,
                                    source_file,
                                    span,
                                    &mut diagnostics,
                                ) {
                                    net_imports.push(NetImportRef {
                                        target_realm: Realm::Client,
                                        target_module: target.to_string(),
                                        raw_req: req.to_string(),
                                        span,
                                    });
                                    edits.push(ByteEdit {
                                        start: occ.start_byte,
                                        end: occ.end_byte,
                                        replacement: format!(
                                            "{q}@game/ReplicatedStorage/Net/Client/{target}{q}",
                                            q = occ.quote_char
                                        ),
                                    });
                                }
                            }
                            Realm::Client => {
                                diagnostics.push(
                                    Diagnostic::error(
                                        codes::IMPORT_CROSS_REALM,
                                        format!(
                                            "client module should not import server network view `{req}`"
                                        ),
                                    )
                                    .with_file(source_file.to_path_buf())
                                    .with_span(span)
                                    .with_help(format!("use \"@client/{target}\" directly")),
                                );
                            }
                            Realm::Shared | Realm::First => {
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
                        }
                    } else {
                        diagnostics.push(
                            Diagnostic::error(
                                codes::IMPORT_UNKNOWN_ALIAS,
                                format!(
                                    "invalid `@net` path `{req}`; expected `@net/server/...` or `@net/client/...`"
                                ),
                            )
                            .with_file(source_file.to_path_buf())
                            .with_span(span),
                        );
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
                                "keep `{}/` self-contained using `@first/*` and `@rogrid/boot`",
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
                            "supported aliases: `@rogrid`, `@rogrid/*`, `@shared/*`, `@server/*`, `@client/*`, `@first/*`, `@net/server/*`, `@net/client/*`, `@packages/*`, `@serverpackages/*`",
                        ),
                    );
                }
            }
        } else if req.starts_with("./") || req.starts_with("../") {
            // Verify relative requires stay within the realm and match exact casing on disk.
            // Inside an `init.luau` module (`foo/init.luau`), Roblox's `script` IS `foo`, so `./`
            // resolves siblings in `foo`'s parent directory while `@self/` resolves children in `foo/`.
            let realm_root = match realm {
                Realm::Server => &server_root,
                Realm::Client => &client_root,
                Realm::Shared => &shared_root,
                Realm::First => &first_root,
            };
            let own_dir = source_file.parent().unwrap_or(realm_root);
            let base_dir = if is_init {
                own_dir.parent().unwrap_or(own_dir)
            } else {
                own_dir
            };
            let target_rel = fs_util::normalize_lexical(&base_dir.join(req));
            let realm_norm = fs_util::normalize_lexical(realm_root);

            if let Ok(inside_realm) = target_rel.strip_prefix(&realm_norm) {
                let posix = fs_util::to_posix(inside_realm);
                if realm == Realm::First && (posix == "main" || posix == "main/init") {
                    diagnostics.push(
                        Diagnostic::error(
                            codes::IMPORT_CROSS_REALM,
                            format!(
                                "cannot import entry module `{req}`; requiring `{}/main.luau` can deadlock startup",
                                config.paths.first
                            ),
                        )
                        .with_file(source_file.to_path_buf())
                        .with_span(span)
                        .with_help(format!(
                            "move shared early-startup helpers into another module under `{}/`",
                            config.paths.first
                        )),
                    );
                    continue;
                }
                let before_len = diagnostics.len();
                let found = check_module_exists(
                    realm_root,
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
                            fs_util::resolve_luau_module(realm_root, &fs_util::to_posix(child_rel)),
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
                            "relative require `{req}` escapes `{}` boundary",
                            realm.as_str()
                        ),
                    )
                    .with_file(source_file.to_path_buf())
                    .with_span(span)
                    .with_help("use `@shared/*` or `@net/*` for cross-realm imports"),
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

fn check_module_exists(
    base_dir: &Path,
    subpath: &str,
    full_req: &str,
    source_file: &Path,
    span: crate::diagnostics::SourceSpan,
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
    span: crate::diagnostics::SourceSpan,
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
    span: crate::diagnostics::SourceSpan,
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
pub fn extract_top_level_requires(
    ast: &Ast,
) -> Vec<(String, String, usize, crate::diagnostics::SourceSpan)> {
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
) -> impl Iterator<Item = (&str, usize, crate::diagnostics::SourceSpan)> {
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

pub fn resolve_alias_to_key(raw: &str) -> Option<(Realm, String)> {
    if let Some(rest) = raw.strip_prefix("@shared/") {
        Some((Realm::Shared, rest.to_string()))
    } else if let Some(rest) = raw.strip_prefix("@server/") {
        Some((Realm::Server, rest.to_string()))
    } else if let Some(rest) = raw.strip_prefix("@first/") {
        Some((Realm::First, rest.to_string()))
    } else {
        raw.strip_prefix("@client/")
            .map(|rest| (Realm::Client, rest.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_relative_paths() {
        assert_eq!(
            compute_client_relative_path("main", false, "ui/Notifications"),
            "./ui/Notifications"
        );
        assert_eq!(
            compute_client_relative_path("ui/Notifications", false, "main"),
            "../main"
        );
        assert_eq!(
            compute_client_relative_path("ui/Notifications", false, "ui/Toast"),
            "./Toast"
        );
        assert_eq!(
            compute_client_relative_path("ui", true, "ui/Notifications"),
            "@self/Notifications"
        );
        assert_eq!(compute_client_relative_path("ui", true, "main"), "./main");
        assert_eq!(compute_client_relative_path("a/b/c", false, "a/b"), "../b");
        assert_eq!(
            compute_client_relative_path("a/b/d/c", false, "a/b"),
            "../../b"
        );
    }
}
