use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use full_moon::ast::luau::{
    GenericParameterInfo, IndexedTypeInfo, TypeDeclaration, TypeFieldKey, TypeInfo,
};
use full_moon::ast::punctuated::Punctuated;
use full_moon::ast::{Expression, Field, Index, Prefix, Suffix, UnOp, Var};
use full_moon::node::Node;
use full_moon::tokenizer::{Symbol, TokenReference, TokenType};

use crate::diagnostics::{Diagnostic, SourceSpan, codes};
use crate::ir::{CompactNumberKind, PropertyAccess, Realm, RecordField, Scope, TypeIR};
use crate::roblox_api;

const MAX_RESOLVED_TYPE_NODES: usize = 10_000;

fn type_ir_node_count(ty: &TypeIR) -> usize {
    match ty {
        TypeIR::Optional(inner) | TypeIR::Array(inner) => 1 + type_ir_node_count(inner),
        TypeIR::Map { key, value } => 1 + type_ir_node_count(key) + type_ir_node_count(value),
        TypeIR::Record(fields) => {
            1 + fields
                .iter()
                .map(|f| type_ir_node_count(&f.ty))
                .sum::<usize>()
        }
        TypeIR::Union(variants) => 1 + variants.iter().map(type_ir_node_count).sum::<usize>(),
        _ => 1,
    }
}

#[derive(Debug, Clone)]
pub struct GenericParamDecl {
    pub name: String,
    pub default: Option<TypeInfo>,
    pub span: SourceSpan,
}

#[derive(Debug, Clone)]
pub struct StoredTypeDecl {
    pub is_exported: bool,
    pub generic_params: Vec<GenericParamDecl>,
    pub has_generic_pack: bool,
    pub type_info: TypeInfo,
}

#[derive(Debug, Clone)]
pub struct ModuleTypeTable {
    pub file: PathBuf,
    pub rogrid_alias: Option<String>,
    pub types: BTreeMap<String, StoredTypeDecl>,
    /// Local variable name -> (target_scope, target_realm, target_module_path, original_alias_str)
    pub imports: BTreeMap<String, (Scope, Realm, String, String)>,
}

/// Project-wide index of Luau `type` / `export type` declarations.
#[derive(Debug, Default)]
pub struct TypeIndex {
    pub modules: BTreeMap<(Scope, Realm, String), ModuleTypeTable>,
}

pub struct TypeResolveResult {
    pub ty: TypeIR,
    /// Shared module imports referenced directly in type spellings (local_name -> `@shared/...`).
    pub used_shared_imports: BTreeMap<String, String>,
    /// True if resolution expanded a non-shared local type alias (so stubs should emit the expanded `TypeIR`).
    pub used_local_alias: bool,
}

pub fn token_span(tok: &TokenReference) -> SourceSpan {
    let start = tok.token().start_position();
    let end = tok.token().end_position();
    let len = if end.line() == start.line() {
        end.character().saturating_sub(start.character()).max(1)
    } else {
        1
    };
    SourceSpan::new(start.line(), start.character(), len)
}

pub fn node_span(node: &impl Node) -> Option<SourceSpan> {
    let (start, end) = node.range()?;
    let len = if end.line() == start.line() {
        end.character().saturating_sub(start.character()).max(1)
    } else {
        1
    };
    Some(SourceSpan::new(start.line(), start.character(), len))
}

pub fn extract_ident(tok: &TokenReference) -> String {
    tok.token().to_string().trim().to_string()
}

pub fn unquote_string_token(tok: &TokenReference) -> Option<String> {
    match tok.token_type() {
        TokenType::StringLiteral { literal, .. } => Some(literal.to_string()),
        _ => None,
    }
}

pub fn register_type_decl(table: &mut ModuleTypeTable, decl: &TypeDeclaration, is_exported: bool) {
    let name = extract_ident(decl.type_name());
    let mut generic_params = Vec::new();
    let mut has_generic_pack = false;
    if let Some(generics) = decl.generics() {
        for param in generics.generics().iter() {
            match param.parameter() {
                GenericParameterInfo::Name(tok) => {
                    generic_params.push(GenericParamDecl {
                        name: extract_ident(tok),
                        default: param.default_type().cloned(),
                        span: token_span(tok),
                    });
                }
                _ => {
                    has_generic_pack = true;
                }
            }
        }
    }
    table.types.insert(
        name,
        StoredTypeDecl {
            is_exported,
            generic_params,
            has_generic_pack,
            type_info: decl.type_definition().clone(),
        },
    );
}

pub fn resolve_type_info(
    index: &TypeIndex,
    current_key: &(Scope, Realm, String),
    type_info: &TypeInfo,
    source_file: &PathBuf,
) -> Result<TypeResolveResult, Diagnostic> {
    let mut visiting = HashSet::new();
    let mut used_shared_imports = BTreeMap::new();
    let mut used_local_alias = false;
    let mut budget = MAX_RESOLVED_TYPE_NODES;
    let empty_env = BTreeMap::new();
    let ty = resolve_inner(
        index,
        current_key,
        type_info,
        source_file,
        &empty_env,
        &mut visiting,
        &mut used_shared_imports,
        &mut used_local_alias,
        true,
        &mut budget,
    )?;
    Ok(TypeResolveResult {
        ty,
        used_shared_imports,
        used_local_alias,
    })
}

fn try_resolve_roblox_datatype(
    name: &str,
    make_err: &impl Fn(&'static str, String, Option<&str>) -> Diagnostic,
) -> Option<Result<TypeIR, Diagnostic>> {
    if is_unreplicable_datatype(name) {
        return Some(Err(make_err(
            codes::TYPE_UNSUPPORTED,
            format!("Roblox datatype `{name}` cannot be replicated across Roblox remotes"),
            Some("replace it with a serializable Luau or Roblox datatype"),
        )));
    }
    if roblox_api::is_datatype(name) {
        // Roblox's `typeof(CFrame.new())` returns `"CFrame"`, never `"CoordinateFrame"`.
        let canonical = if name == "CoordinateFrame" {
            "CFrame".to_string()
        } else {
            name.to_string()
        };
        return Some(Ok(TypeIR::RobloxDataType(canonical)));
    }
    None
}

fn merge_property_access(a: PropertyAccess, b: PropertyAccess) -> PropertyAccess {
    if a == b { a } else { PropertyAccess::ReadWrite }
}

fn canonicalize_union_order(ty: TypeIR) -> TypeIR {
    match ty {
        TypeIR::Optional(inner) => TypeIR::Optional(Box::new(canonicalize_union_order(*inner))),
        TypeIR::Array(elem) => TypeIR::Array(Box::new(canonicalize_union_order(*elem))),
        TypeIR::Map { key, value } => TypeIR::Map {
            key: Box::new(canonicalize_union_order(*key)),
            value: Box::new(canonicalize_union_order(*value)),
        },
        TypeIR::Record(fields) => TypeIR::Record(
            fields
                .into_iter()
                .map(|f| RecordField {
                    name: f.name,
                    ty: canonicalize_union_order(f.ty),
                    access: f.access,
                })
                .collect(),
        ),
        TypeIR::Union(variants) => {
            let mut keyed: Vec<(String, TypeIR)> = variants
                .into_iter()
                .map(|v| {
                    let v = canonicalize_union_order(v);
                    let key = serde_json::to_string(&v).unwrap_or_default();
                    (key, v)
                })
                .collect();
            keyed.sort_by(|a, b| a.0.cmp(&b.0));
            TypeIR::Union(keyed.into_iter().map(|(_, v)| v).collect())
        }
        other => other,
    }
}

fn types_equivalent(a: &TypeIR, b: &TypeIR) -> bool {
    canonicalize_union_order(crate::emitter::codecs::normalize_type(a))
        == canonicalize_union_order(crate::emitter::codecs::normalize_type(b))
}

fn format_diagnostic_type(ty: &TypeIR) -> String {
    match ty {
        TypeIR::CompactNumber(kind) => format!("RoGrid.{}", kind.as_str()),
        TypeIR::Optional(inner) => match inner.as_ref() {
            TypeIR::Union(_) => format!("({})?", format_diagnostic_type(inner)),
            _ => format!("{}?", format_diagnostic_type(inner)),
        },
        TypeIR::Array(elem) => format!("{{ {} }}", format_diagnostic_type(elem)),
        TypeIR::Map { key, value } => format!(
            "{{ [{}]: {} }}",
            format_diagnostic_type(key),
            format_diagnostic_type(value)
        ),
        TypeIR::Record(fields) => {
            if fields.is_empty() {
                return "{}".to_string();
            }
            let parts: Vec<String> = fields
                .iter()
                .map(|f| {
                    let prefix = match f.access {
                        PropertyAccess::ReadWrite => "",
                        PropertyAccess::Read => "read ",
                        PropertyAccess::Write => "write ",
                    };
                    format!("{prefix}{}: {}", f.name, format_diagnostic_type(&f.ty))
                })
                .collect();
            format!("{{ {} }}", parts.join(", "))
        }
        TypeIR::Union(variants) => variants
            .iter()
            .map(format_diagnostic_type)
            .collect::<Vec<_>>()
            .join(" | "),
        other => other.to_luau_type(),
    }
}

fn merge_record_fields(
    target: &mut Vec<RecordField>,
    incoming: Vec<RecordField>,
    prefix: &str,
) -> Result<(), String> {
    for field in incoming {
        if let Some(existing) = target.iter_mut().find(|f| f.name == field.name) {
            existing.access = merge_property_access(existing.access, field.access);
            match (&mut existing.ty, field.ty) {
                (TypeIR::Record(existing_nested), TypeIR::Record(incoming_nested)) => {
                    let nested_prefix = if prefix.is_empty() {
                        existing.name.clone()
                    } else {
                        format!("{prefix}.{}", existing.name)
                    };
                    merge_record_fields(existing_nested, incoming_nested, &nested_prefix)?;
                }
                (existing_ty, incoming_ty) => {
                    if types_equivalent(existing_ty, &incoming_ty) {
                        continue;
                    }
                    let path = if prefix.is_empty() {
                        existing.name.clone()
                    } else {
                        format!("{prefix}.{}", existing.name)
                    };
                    return Err(format!(
                        "conflicting field `{path}` in intersection type (`{}` vs `{}`)",
                        format_diagnostic_type(existing_ty),
                        format_diagnostic_type(&incoming_ty)
                    ));
                }
            }
        } else {
            target.push(field);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn resolve_decl_instantiation(
    index: &TypeIndex,
    caller_key: &(Scope, Realm, String),
    caller_file: &PathBuf,
    caller_env: &BTreeMap<String, TypeIR>,
    target_key: &(Scope, Realm, String),
    target_file: &PathBuf,
    decl: &StoredTypeDecl,
    type_name: &str,
    display_name: &str,
    type_args: Option<&Punctuated<TypeInfo>>,
    span: Option<SourceSpan>,
    visiting: &mut HashSet<String>,
    used_shared_imports: &mut BTreeMap<String, String>,
    used_local_alias: &mut bool,
    record_imports: bool,
    budget: &mut usize,
) -> Result<TypeIR, Diagnostic> {
    let make_err = |code: &'static str, msg: String, help: Option<&str>| {
        let mut d = Diagnostic::error(code, msg).with_file(caller_file.clone());
        if let Some(s) = span {
            d = d.with_span(s);
        }
        if let Some(h) = help {
            d = d.with_help(h);
        }
        d
    };
    let attach_instantiation_note = |diag: Diagnostic| -> Diagnostic {
        let caller_path = caller_file.display().to_string().replace('\\', "/");
        let loc = match span {
            Some(s) => format!("{caller_path}:{}", s.line),
            None => caller_path,
        };
        let inst_note = format!("while instantiating `{display_name}` at {loc}");
        match diag.note.as_deref() {
            Some(existing) => {
                let combined = format!("{existing}; {inst_note}");
                diag.with_note(combined)
            }
            None => diag.with_note(inst_note),
        }
    };

    if decl.has_generic_pack {
        return Err(make_err(
            codes::TYPE_UNSUPPORTED,
            format!(
                "generic pack parameters (`T...`) on type `{display_name}` are not supported in RoGrid network endpoints"
            ),
            Some("use fixed generic type parameters like `Result<T>` instead"),
        ));
    }

    let provided: Vec<&TypeInfo> = type_args.map(|g| g.iter().collect()).unwrap_or_default();

    if decl.generic_params.is_empty() {
        if type_args.is_some() {
            return Err(make_err(
                codes::TYPE_UNSUPPORTED,
                format!("type `{display_name}` does not take generic type arguments"),
                Some("remove the `<...>` type arguments"),
            ));
        }
    } else {
        let mut seen_params = HashSet::with_capacity(decl.generic_params.len());
        for p in &decl.generic_params {
            if !seen_params.insert(p.name.as_str()) {
                let diag = Diagnostic::error(
                    codes::TYPE_UNSUPPORTED,
                    format!(
                        "generic type `{display_name}` declares duplicate type parameter `{}`",
                        p.name
                    ),
                )
                .with_file(target_file.clone())
                .with_span(p.span);
                return Err(attach_instantiation_note(diag));
            }
        }
        if provided.len() > decl.generic_params.len() {
            return Err(make_err(
                codes::TYPE_UNSUPPORTED,
                format!(
                    "generic type `{display_name}` expects at most {} type argument(s), found {}",
                    decl.generic_params.len(),
                    provided.len()
                ),
                None,
            ));
        }
    }

    // Resolve caller-supplied type arguments in the caller's scope BEFORE inserting
    // `visit_key` into `visiting`, so nested non-recursive instantiations like
    // `Box<Box<number>>` resolve cleanly while true recursion is still rejected.
    let mut resolved_args = Vec::with_capacity(provided.len());
    for arg in provided {
        resolved_args.push(resolve_inner(
            index,
            caller_key,
            arg,
            caller_file,
            caller_env,
            visiting,
            used_shared_imports,
            used_local_alias,
            record_imports,
            budget,
        )?);
    }

    let visit_key = format!(
        "{}:{}:{}::{}",
        target_key.0.canonical_module_key(&target_key.2),
        target_key.1.as_str(),
        target_key.2,
        type_name
    );
    if !visiting.insert(visit_key.clone()) {
        return Err(make_err(
            codes::TYPE_UNSUPPORTED,
            format!("recursive type alias `{display_name}` is not supported in RoGrid endpoints"),
            None,
        ));
    }

    let mut callee_env = BTreeMap::new();
    for (idx, param) in decl.generic_params.iter().enumerate() {
        if let Some(arg_ty) = resolved_args.get(idx) {
            callee_env.insert(param.name.clone(), arg_ty.clone());
        } else if let Some(default_ty) = &param.default {
            match resolve_inner(
                index,
                target_key,
                default_ty,
                target_file,
                &callee_env,
                visiting,
                used_shared_imports,
                used_local_alias,
                false,
                budget,
            ) {
                Ok(ty) => {
                    callee_env.insert(param.name.clone(), ty);
                }
                Err(err) => {
                    visiting.remove(&visit_key);
                    return Err(attach_instantiation_note(err));
                }
            }
        } else {
            visiting.remove(&visit_key);
            let required = decl
                .generic_params
                .iter()
                .filter(|p| p.default.is_none())
                .count();
            return Err(make_err(
                codes::TYPE_UNSUPPORTED,
                format!(
                    "generic type `{display_name}` requires at least {required} type argument(s), found {}",
                    resolved_args.len()
                ),
                Some("supply the required type arguments, e.g. `Result<MyType>`"),
            ));
        }
    }

    let res = resolve_inner(
        index,
        target_key,
        &decl.type_info,
        target_file,
        &callee_env,
        visiting,
        used_shared_imports,
        used_local_alias,
        false,
        budget,
    );
    visiting.remove(&visit_key);
    if !decl.generic_params.is_empty() {
        res.map_err(attach_instantiation_note)
    } else {
        res
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_inner(
    index: &TypeIndex,
    current_key: &(Scope, Realm, String),
    type_info: &TypeInfo,
    source_file: &PathBuf,
    type_env: &BTreeMap<String, TypeIR>,
    visiting: &mut HashSet<String>,
    used_shared_imports: &mut BTreeMap<String, String>,
    used_local_alias: &mut bool,
    record_imports: bool,
    budget: &mut usize,
) -> Result<TypeIR, Diagnostic> {
    let span = node_span(type_info);
    let make_err = |code: &'static str, msg: String, help: Option<&str>| {
        let mut d = Diagnostic::error(code, msg).with_file(source_file.clone());
        if let Some(s) = span {
            d = d.with_span(s);
        }
        if let Some(h) = help {
            d = d.with_help(h);
        }
        d
    };

    if *budget == 0 {
        return Err(make_err(
            codes::TYPE_UNSUPPORTED,
            format!(
                "type expansion exceeded maximum complexity limit ({MAX_RESOLVED_TYPE_NODES} nodes)"
            ),
            Some("simplify deeply nested generic or intersection type aliases"),
        ));
    }
    *budget -= 1;

    match type_info {
        TypeInfo::Basic(tok) => {
            let name = extract_ident(tok);
            // 0. Bound generic type parameter in current type alias scope (shadows builtins)
            if let Some(bound) = type_env.get(&name) {
                let extra_cost = type_ir_node_count(bound).saturating_sub(1);
                if *budget < extra_cost {
                    return Err(make_err(
                        codes::TYPE_UNSUPPORTED,
                        format!(
                            "type expansion exceeded maximum complexity limit ({MAX_RESOLVED_TYPE_NODES} nodes)"
                        ),
                        Some("simplify deeply nested generic or intersection type aliases"),
                    ));
                }
                *budget -= extra_cost;
                return Ok(bound.clone());
            }
            match name.as_str() {
                "boolean" => Ok(TypeIR::Boolean),
                "number" => Ok(TypeIR::Number),
                "string" => Ok(TypeIR::String),
                "buffer" => Ok(TypeIR::Buffer),
                "nil" => Ok(TypeIR::Nil),
                "any" | "unknown" | "never" | "thread" | "userdata" => Err(make_err(
                    codes::TYPE_UNSUPPORTED,
                    format!("type `{name}` is not allowed in RoGrid network endpoint signatures"),
                    Some("replace it with a concrete, runtime-validatable Luau or Roblox type"),
                )),
                _ => {
                    // 1. Local type alias in current module
                    if let Some(mod_table) = index.modules.get(current_key)
                        && let Some(decl) = mod_table.types.get(&name)
                    {
                        if record_imports {
                            *used_local_alias = true;
                        }
                        return resolve_decl_instantiation(
                            index,
                            current_key,
                            source_file,
                            type_env,
                            current_key,
                            &mod_table.file,
                            decl,
                            &name,
                            &name,
                            None,
                            span,
                            visiting,
                            used_shared_imports,
                            used_local_alias,
                            record_imports,
                            budget,
                        );
                    }

                    // 2. Roblox DataType (Vector3, CFrame, Color3, Content, UDim2, etc.)
                    if let Some(res) = try_resolve_roblox_datatype(&name, &make_err) {
                        return res;
                    }

                    // 3. Roblox Instance class (Player, BasePart, Model, Instance, etc.)
                    if roblox_api::is_class(&name) {
                        return Ok(TypeIR::RobloxInstance(name));
                    }

                    Err(make_err(
                        codes::TYPE_UNRESOLVED,
                        format!("unknown or unresolved type `{name}`"),
                        Some(
                            "define a local `type`, import an exported type from `@shared/*`, or use a valid Roblox class/datatype",
                        ),
                    ))
                }
            }
        }

        TypeInfo::String(tok) => {
            let s = unquote_string_token(tok).unwrap_or_else(|| extract_ident(tok));
            Ok(TypeIR::LiteralString(s))
        }

        TypeInfo::Boolean(tok) => {
            let b = extract_ident(tok) == "true";
            Ok(TypeIR::LiteralBool(b))
        }

        TypeInfo::Optional { base, .. } => {
            let inner = resolve_inner(
                index,
                current_key,
                base,
                source_file,
                type_env,
                visiting,
                used_shared_imports,
                used_local_alias,
                record_imports,
                budget,
            )?;
            Ok(match inner {
                TypeIR::Optional(_) => inner,
                other => TypeIR::Optional(Box::new(other)),
            })
        }

        TypeInfo::Array { type_info, .. } => {
            let elem = resolve_inner(
                index,
                current_key,
                type_info,
                source_file,
                type_env,
                visiting,
                used_shared_imports,
                used_local_alias,
                record_imports,
                budget,
            )?;
            Ok(TypeIR::Array(Box::new(elem)))
        }

        TypeInfo::Table { fields, .. } => {
            if fields.is_empty() {
                return Ok(TypeIR::Record(Vec::new()));
            }

            let mut record_fields: Vec<RecordField> = Vec::new();
            let mut map_sig: Option<(TypeIR, TypeIR)> = None;

            for field in fields.iter() {
                let access = match field.access().map(extract_ident).as_deref() {
                    Some("read") => PropertyAccess::Read,
                    Some("write") => PropertyAccess::Write,
                    _ => PropertyAccess::ReadWrite,
                };

                match field.key() {
                    TypeFieldKey::Name(name_tok) => {
                        if map_sig.is_some() {
                            return Err(make_err(
                                codes::TYPE_UNSUPPORTED,
                                "cannot mix named fields and `[key]: value` indexers in a single validated table type".to_string(),
                                Some("split into either a record table or a map table"),
                            ));
                        }
                        let field_name = extract_ident(name_tok);
                        let field_ty = resolve_inner(
                            index,
                            current_key,
                            field.value(),
                            source_file,
                            type_env,
                            visiting,
                            used_shared_imports,
                            used_local_alias,
                            record_imports,
                            budget,
                        )?;
                        record_fields.push(RecordField {
                            name: field_name,
                            ty: field_ty,
                            access,
                        });
                    }
                    TypeFieldKey::IndexSignature { inner, .. } => {
                        if !record_fields.is_empty() || map_sig.is_some() {
                            return Err(make_err(
                                codes::TYPE_UNSUPPORTED,
                                "only a single `[key]: value` index signature is supported per map type".to_string(),
                                None,
                            ));
                        }
                        let key_ty = resolve_inner(
                            index,
                            current_key,
                            inner,
                            source_file,
                            type_env,
                            visiting,
                            used_shared_imports,
                            used_local_alias,
                            record_imports,
                            budget,
                        )?;
                        let val_ty = resolve_inner(
                            index,
                            current_key,
                            field.value(),
                            source_file,
                            type_env,
                            visiting,
                            used_shared_imports,
                            used_local_alias,
                            record_imports,
                            budget,
                        )?;
                        map_sig = Some((key_ty, val_ty));
                    }
                    _ => {
                        return Err(make_err(
                            codes::TYPE_UNSUPPORTED,
                            "unsupported table type field syntax".to_string(),
                            None,
                        ));
                    }
                }
            }

            if let Some((key, value)) = map_sig {
                Ok(TypeIR::Map {
                    key: Box::new(key),
                    value: Box::new(value),
                })
            } else {
                Ok(TypeIR::Record(record_fields))
            }
        }

        TypeInfo::Union(union_node) => {
            let mut has_nil = false;
            let mut variants = Vec::new();
            for item in union_node.types().iter() {
                let resolved = resolve_inner(
                    index,
                    current_key,
                    item,
                    source_file,
                    type_env,
                    visiting,
                    used_shared_imports,
                    used_local_alias,
                    record_imports,
                    budget,
                )?;
                match resolved {
                    TypeIR::Nil => has_nil = true,
                    TypeIR::Optional(inner) => {
                        has_nil = true;
                        variants.push(*inner);
                    }
                    other => variants.push(other),
                }
            }

            if variants.is_empty() {
                return Ok(TypeIR::Nil);
            }

            let base = if variants.len() == 1 {
                variants.pop().unwrap()
            } else {
                TypeIR::Union(variants)
            };

            if has_nil {
                Ok(TypeIR::Optional(Box::new(base)))
            } else {
                Ok(base)
            }
        }

        TypeInfo::Tuple { types, .. } => {
            if types.is_empty() {
                Ok(TypeIR::Nil)
            } else if types.len() == 1 {
                let only = types.iter().next().unwrap();
                resolve_inner(
                    index,
                    current_key,
                    only,
                    source_file,
                    type_env,
                    visiting,
                    used_shared_imports,
                    used_local_alias,
                    record_imports,
                    budget,
                )
            } else {
                Err(make_err(
                    codes::TYPE_UNSUPPORTED,
                    "multi-value tuple types are not supported in RoGrid endpoints".to_string(),
                    Some("return a typed record table `{ a: ..., b: ... }` instead"),
                ))
            }
        }

        TypeInfo::Module {
            module, type_info, ..
        } => {
            let mod_name = extract_ident(module);
            let (item_name, type_args) = match type_info.as_ref() {
                IndexedTypeInfo::Basic(tok) => (extract_ident(tok), None),
                IndexedTypeInfo::Generic { base, generics, .. } => {
                    (extract_ident(base), Some(generics))
                }
                _ => {
                    return Err(make_err(
                        codes::TYPE_UNSUPPORTED,
                        format!("unsupported module-qualified type on `{mod_name}`"),
                        None,
                    ));
                }
            };

            // Special case: Roblox `Enum.<EnumName>`
            if mod_name == "Enum" {
                if type_args.is_some() {
                    return Err(make_err(
                        codes::TYPE_UNSUPPORTED,
                        format!(
                            "Roblox enum `Enum.{item_name}` does not take generic type arguments"
                        ),
                        None,
                    ));
                }
                if roblox_api::is_enum(&item_name) {
                    return Ok(TypeIR::RobloxEnum(item_name));
                }
                return Err(make_err(
                    codes::TYPE_UNRESOLVED,
                    format!("unknown Roblox Enum `Enum.{item_name}`"),
                    Some("verify the enum name against the official Roblox API"),
                ));
            }

            // Look up imported module alias in current file
            let mod_table = index.modules.get(current_key).ok_or_else(|| {
                make_err(
                    codes::TYPE_UNRESOLVED,
                    format!("cannot resolve module `{mod_name}` for type `{mod_name}.{item_name}`"),
                    None,
                )
            })?;

            // Built-in RoGrid compact numeric type aliases (`RoGrid.u8`..`f32`)
            if mod_table.rogrid_alias.as_deref() == Some(mod_name.as_str()) {
                if type_args.is_some() {
                    return Err(make_err(
                        codes::TYPE_UNSUPPORTED,
                        format!(
                            "RoGrid wire type `{mod_name}.{item_name}` does not take generic type arguments"
                        ),
                        None,
                    ));
                }
                if let Some(kind) = CompactNumberKind::from_name(&item_name) {
                    if record_imports {
                        used_shared_imports.insert(mod_name, "@rogrid".to_string());
                    }
                    return Ok(TypeIR::CompactNumber(kind));
                }
                return Err(make_err(
                    codes::TYPE_UNRESOLVED,
                    format!("unknown RoGrid wire type `{mod_name}.{item_name}`"),
                    Some("supported compact numeric types are u8, u16, u32, i8, i16, i32, and f32"),
                ));
            }

            let (target_scope, target_realm, target_path, raw_alias) =
                mod_table.imports.get(&mod_name).ok_or_else(|| {
                    make_err(
                        codes::TYPE_UNRESOLVED,
                        format!(
                            "module `{mod_name}` is not imported via `local {mod_name} = require(...)`"
                        ),
                        Some("import the type module from `@shared/*`"),
                    )
                })?;

            let target_key = (target_scope.clone(), *target_realm, target_path.clone());
            let target_table = index.modules.get(&target_key).ok_or_else(|| {
                make_err(
                    codes::TYPE_UNRESOLVED,
                    format!("imported type module `{raw_alias}` could not be resolved"),
                    None,
                )
            })?;

            let decl = target_table.types.get(&item_name).ok_or_else(|| {
                make_err(
                    codes::TYPE_UNRESOLVED,
                    format!("type `{item_name}` is not defined in `{raw_alias}`"),
                    Some("make sure the type is declared with `export type`"),
                )
            })?;

            if !decl.is_exported {
                return Err(make_err(
                    codes::TYPE_UNRESOLVED,
                    format!("type `{item_name}` in `{raw_alias}` is not exported"),
                    Some("change `type` to `export type`"),
                ));
            }

            if record_imports {
                if *target_realm == Realm::Shared {
                    used_shared_imports.insert(mod_name.clone(), raw_alias.clone());
                } else {
                    *used_local_alias = true;
                }
            }

            let display_name = format!("{mod_name}.{item_name}");
            resolve_decl_instantiation(
                index,
                current_key,
                source_file,
                type_env,
                &target_key,
                &target_table.file,
                decl,
                &item_name,
                &display_name,
                type_args,
                span,
                visiting,
                used_shared_imports,
                used_local_alias,
                record_imports,
                budget,
            )
        }

        TypeInfo::Generic { base, generics, .. } => {
            let name = extract_ident(base);
            if type_env.contains_key(&name) {
                return Err(make_err(
                    codes::TYPE_UNSUPPORTED,
                    format!("type parameter `{name}` does not take generic type arguments"),
                    None,
                ));
            }
            if let Some(mod_table) = index.modules.get(current_key)
                && let Some(decl) = mod_table.types.get(&name)
            {
                if record_imports {
                    *used_local_alias = true;
                }
                return resolve_decl_instantiation(
                    index,
                    current_key,
                    source_file,
                    type_env,
                    current_key,
                    &mod_table.file,
                    decl,
                    &name,
                    &name,
                    Some(generics),
                    span,
                    visiting,
                    used_shared_imports,
                    used_local_alias,
                    record_imports,
                    budget,
                );
            }
            if matches!(
                name.as_str(),
                "boolean" | "number" | "string" | "buffer" | "nil"
            ) || roblox_api::is_datatype(&name)
                || roblox_api::is_class(&name)
            {
                return Err(make_err(
                    codes::TYPE_UNSUPPORTED,
                    format!("type `{name}` does not take generic type arguments"),
                    Some("remove the `<...>` type arguments"),
                ));
            }
            Err(make_err(
                codes::TYPE_UNRESOLVED,
                format!("unknown or unresolved generic type `{name}`"),
                Some("define a local generic `type`, or import an `export type` from `@shared/*`"),
            ))
        }

        TypeInfo::Callback { .. } => Err(make_err(
            codes::TYPE_UNSUPPORTED,
            "function/callback types cannot be serialized across Roblox remotes".to_string(),
            None,
        )),

        TypeInfo::Intersection(inter) => {
            if inter.types().len() == 1 {
                let only = inter.types().iter().next().unwrap();
                return resolve_inner(
                    index,
                    current_key,
                    only,
                    source_file,
                    type_env,
                    visiting,
                    used_shared_imports,
                    used_local_alias,
                    record_imports,
                    budget,
                );
            }
            let mut merged_fields: Vec<RecordField> = Vec::new();
            for item in inter.types().iter() {
                let resolved = resolve_inner(
                    index,
                    current_key,
                    item,
                    source_file,
                    type_env,
                    visiting,
                    used_shared_imports,
                    used_local_alias,
                    record_imports,
                    budget,
                )?;
                match resolved {
                    TypeIR::Record(fields) => {
                        if let Err(conflict_msg) =
                            merge_record_fields(&mut merged_fields, fields, "")
                        {
                            return Err(make_err(
                                codes::TYPE_UNSUPPORTED,
                                conflict_msg,
                                Some(
                                    "make sure intersected record types agree on shared field types",
                                ),
                            ));
                        }
                    }
                    other => {
                        return Err(make_err(
                            codes::TYPE_UNSUPPORTED,
                            format!(
                                "intersection type (`&`) only supports record tables (found `{}`)",
                                other.to_luau_type()
                            ),
                            Some(
                                "intersect record table types, e.g. `BaseItem & { damage: number }`",
                            ),
                        ));
                    }
                }
            }
            Ok(TypeIR::Record(merged_fields))
        }

        TypeInfo::Typeof { .. } => Err(make_err(
            codes::TYPE_UNSUPPORTED,
            "`typeof(...)` types are not supported in RoGrid network endpoints".to_string(),
            Some("use an explicit type annotation instead"),
        )),

        TypeInfo::Variadic { .. }
        | TypeInfo::VariadicPack { .. }
        | TypeInfo::GenericPack { .. } => Err(make_err(
            codes::TYPE_UNSUPPORTED,
            "variadic and generic pack types are not supported in RoGrid network endpoints"
                .to_string(),
            None,
        )),

        _ => Err(make_err(
            codes::TYPE_UNSUPPORTED,
            format!("unsupported Luau type `{}` in RoGrid endpoint", type_info),
            None,
        )),
    }
}

/// Infers a widened `TypeIR` from a static Luau literal expression (with optional `:: Type` casts).
/// Used for zero-type state declarations (`RoGrid.publicMap`, `RoGrid.privateMap`, and unannotated
/// `RoGrid.state` / `RoGrid.playerState` factories).
pub fn infer_literal_type(
    index: &TypeIndex,
    current_key: &(Scope, Realm, String),
    expr: &Expression,
    source_file: &PathBuf,
) -> Result<TypeResolveResult, Diagnostic> {
    let mut used_shared_imports = BTreeMap::new();
    let mut used_local_alias = false;
    let ty = infer_literal_inner(
        index,
        current_key,
        expr,
        source_file,
        &mut used_shared_imports,
        &mut used_local_alias,
    )?;
    Ok(TypeResolveResult {
        ty,
        used_shared_imports,
        used_local_alias,
    })
}

fn infer_literal_inner(
    index: &TypeIndex,
    current_key: &(Scope, Realm, String),
    expr: &Expression,
    source_file: &PathBuf,
    used_shared_imports: &mut BTreeMap<String, String>,
    used_local_alias: &mut bool,
) -> Result<TypeIR, Diagnostic> {
    let span = node_span(expr);
    let make_err = |code: &'static str, msg: String, help: Option<&str>| {
        let mut d = Diagnostic::error(code, msg).with_file(source_file.clone());
        if let Some(s) = span {
            d = d.with_span(s);
        }
        if let Some(h) = help {
            d = d.with_help(h);
        }
        d
    };

    match expr {
        Expression::Parentheses { expression, .. } => infer_literal_inner(
            index,
            current_key,
            expression,
            source_file,
            used_shared_imports,
            used_local_alias,
        ),

        Expression::TypeAssertion { type_assertion, .. } => {
            let res = resolve_type_info(index, current_key, type_assertion.cast_to(), source_file)?;
            for (k, v) in res.used_shared_imports {
                used_shared_imports.insert(k, v);
            }
            if res.used_local_alias {
                *used_local_alias = true;
            }
            Ok(res.ty)
        }

        Expression::Number(_) => Ok(TypeIR::Number),

        Expression::UnaryOperator {
            unop: UnOp::Minus(_),
            expression,
        } => {
            let mut inner = expression.as_ref();
            while let Expression::Parentheses { expression: p, .. } = inner {
                inner = p.as_ref();
            }
            if matches!(inner, Expression::Number(_)) {
                Ok(TypeIR::Number)
            } else {
                Err(make_err(
                    codes::TYPE_UNSUPPORTED,
                    "cannot infer type from non-literal unary expression".to_string(),
                    Some("use a numeric literal or add an explicit `:: number` cast"),
                ))
            }
        }

        Expression::String(_) => Ok(TypeIR::String),

        Expression::Symbol(tok) => match tok.token_type() {
            TokenType::Symbol {
                symbol: Symbol::True | Symbol::False,
            } => Ok(TypeIR::Boolean),
            TokenType::Symbol {
                symbol: Symbol::Nil,
            } => Err(make_err(
                codes::TYPE_UNSUPPORTED,
                "cannot infer type from `nil`".to_string(),
                Some(
                    "add an explicit optional type cast, e.g. `nil :: string?` or `nil :: Player?`",
                ),
            )),
            _ => Err(make_err(
                codes::TYPE_UNSUPPORTED,
                "cannot infer type from this symbol".to_string(),
                Some("use a concrete literal value or add a `:: Type` cast"),
            )),
        },

        Expression::TableConstructor(tbl) => {
            let fields: Vec<&Field> = tbl.fields().iter().collect();
            if fields.is_empty() {
                return Err(make_err(
                    codes::TYPE_UNSUPPORTED,
                    "cannot infer type from empty table `{}`".to_string(),
                    Some(
                        "add an explicit type cast, e.g. `{} :: { string }` or `{} :: { [string]: number }`",
                    ),
                ));
            }

            let all_named = fields.iter().all(|f| matches!(f, Field::NameKey { .. }));
            let all_array = fields.iter().all(|f| matches!(f, Field::NoKey(_)));

            if all_named {
                let mut record_fields = Vec::with_capacity(fields.len());
                let mut seen = HashSet::new();
                for field in fields {
                    if let Field::NameKey { key, value, .. } = field {
                        let field_name = extract_ident(key);
                        if !seen.insert(field_name.clone()) {
                            return Err(Diagnostic::error(
                                codes::TYPE_UNSUPPORTED,
                                format!("duplicate field `{field_name}` in table literal"),
                            )
                            .with_file(source_file.clone())
                            .with_span(token_span(key)));
                        }
                        let field_ty = infer_literal_inner(
                            index,
                            current_key,
                            value,
                            source_file,
                            used_shared_imports,
                            used_local_alias,
                        )?;
                        record_fields.push(RecordField {
                            name: field_name,
                            ty: field_ty,
                            access: PropertyAccess::ReadWrite,
                        });
                    }
                }
                return Ok(TypeIR::Record(record_fields));
            }

            if all_array {
                let mut elem_ty: Option<TypeIR> = None;
                for field in fields {
                    if let Field::NoKey(elem) = field {
                        let ty = infer_literal_inner(
                            index,
                            current_key,
                            elem,
                            source_file,
                            used_shared_imports,
                            used_local_alias,
                        )?;
                        match &elem_ty {
                            None => elem_ty = Some(ty),
                            Some(first) if *first == ty => {}
                            Some(_) => {
                                return Err(make_err(
                                    codes::TYPE_UNSUPPORTED,
                                    "cannot infer array element type from mixed element literals"
                                        .to_string(),
                                    Some(
                                        "add an explicit array cast, e.g. `{ ... } :: { number | string }`",
                                    ),
                                ));
                            }
                        }
                    }
                }
                return Ok(TypeIR::Array(Box::new(elem_ty.unwrap())));
            }

            Err(make_err(
                codes::TYPE_UNSUPPORTED,
                "cannot infer type from mixed or computed-key table literal".to_string(),
                Some(
                    "use named fields `{ kills = 0, alive = true }` or add an explicit `:: Type` cast",
                ),
            ))
        }

        Expression::FunctionCall(call) => {
            let suffixes: Vec<&Suffix> = call.suffixes().collect();
            if let Prefix::Name(prefix_tok) = call.prefix()
                && suffixes.len() == 2
                && let Suffix::Index(Index::Dot {
                    name: method_tok, ..
                }) = suffixes[0]
                && matches!(suffixes[1], Suffix::Call(_))
            {
                let cls = extract_ident(prefix_tok);
                let method = extract_ident(method_tok);
                if cls == "buffer" && matches!(method.as_str(), "create" | "fromstring") {
                    return Ok(TypeIR::Buffer);
                }
                if let Some(res) = try_resolve_roblox_datatype(&cls, &make_err) {
                    return res;
                }
            }
            Err(make_err(
                codes::TYPE_UNSUPPORTED,
                "cannot infer type from function call expression".to_string(),
                Some(
                    "use a literal value or add an explicit `:: Type` cast (for example `expr :: string`)",
                ),
            ))
        }

        Expression::Var(Var::Expression(var_expr)) => {
            if let Prefix::Name(prefix_tok) = var_expr.prefix() {
                let base = extract_ident(prefix_tok);
                let mut dots: Vec<String> = Vec::new();
                let mut all_dots = true;
                for s in var_expr.suffixes() {
                    if let Suffix::Index(Index::Dot { name, .. }) = s {
                        dots.push(extract_ident(name));
                    } else {
                        all_dots = false;
                        break;
                    }
                }
                if all_dots {
                    if base == "Enum" && dots.len() == 2 {
                        let enum_name = &dots[0];
                        if roblox_api::is_enum(enum_name) {
                            return Ok(TypeIR::RobloxEnum(enum_name.clone()));
                        }
                        return Err(make_err(
                            codes::TYPE_UNRESOLVED,
                            format!("unknown Roblox Enum `Enum.{enum_name}`"),
                            Some("verify the enum name against the official Roblox API"),
                        ));
                    }
                    if dots.len() == 1
                        && is_known_datatype_constant(&base, &dots[0])
                        && let Some(res) = try_resolve_roblox_datatype(&base, &make_err)
                    {
                        return res;
                    }
                }
            }
            Err(make_err(
                codes::TYPE_UNSUPPORTED,
                "cannot infer type from variable or property expression".to_string(),
                Some(
                    "use a literal value or add an explicit `:: Type` cast (for example `value :: string`)",
                ),
            ))
        }

        _ => Err(make_err(
            codes::TYPE_UNSUPPORTED,
            "cannot infer type from this expression".to_string(),
            Some(
                "use a literal value (number, string, boolean, table, Enum, or Roblox datatype constructor) or add a `:: Type` cast",
            ),
        )),
    }
}

fn is_known_datatype_constant(base: &str, member: &str) -> bool {
    matches!(
        (base, member),
        ("Vector3", "zero" | "one" | "xAxis" | "yAxis" | "zAxis")
            | ("Vector2", "zero" | "one" | "xAxis" | "yAxis")
            | ("Vector3int16" | "Vector2int16", "zero" | "one")
            | ("CFrame" | "CoordinateFrame", "identity")
            | ("UDim2", "zero")
            | ("Content", "none")
    )
}

/// Returns `true` for Roblox `DataType`s that cannot cross `RemoteEvent` / `RemoteFunction`
/// boundaries and must therefore be rejected at compile time.
pub fn is_unreplicable_datatype(name: &str) -> bool {
    matches!(
        name,
        "RBXScriptSignal"
            | "RBXScriptConnection"
            | "Function"
            | "SharedTable"
            | "Secret"
            | "OverlapParams"
            | "RaycastParams"
            | "RaycastResult"
            | "PathWaypoint"
            | "Random"
            | "TweenInfo"
            | "CatalogSearchParams"
            | "DockWidgetPluginGuiInfo"
            | "PluginDrag"
            | "SecurityCapabilities"
            | "RotationCurveKey"
            | "FloatCurveKey"
    )
}
