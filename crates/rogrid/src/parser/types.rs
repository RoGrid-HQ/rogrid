use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use full_moon::ast::luau::{IndexedTypeInfo, TypeDeclaration, TypeFieldKey, TypeInfo};
use full_moon::node::Node;
use full_moon::tokenizer::{TokenReference, TokenType};

use crate::diagnostics::{Diagnostic, SourceSpan, codes};
use crate::ir::{CompactNumberKind, PropertyAccess, Realm, RecordField, TypeIR};
use crate::roblox_api;

#[derive(Debug, Clone)]
pub struct StoredTypeDecl {
    pub is_exported: bool,
    pub has_generics: bool,
    pub type_info: TypeInfo,
}

#[derive(Debug, Clone)]
pub struct ModuleTypeTable {
    pub file: PathBuf,
    pub rogrid_alias: Option<String>,
    pub types: BTreeMap<String, StoredTypeDecl>,
    /// Local variable name -> (target_realm, target_module_path, original_alias_str)
    pub imports: BTreeMap<String, (Realm, String, String)>,
}

/// Project-wide index of Luau `type` / `export type` declarations.
#[derive(Debug, Default)]
pub struct TypeIndex {
    pub modules: BTreeMap<(Realm, String), ModuleTypeTable>,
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
    let has_generics = decl.generics().is_some();
    table.types.insert(
        name,
        StoredTypeDecl {
            is_exported,
            has_generics,
            type_info: decl.type_definition().clone(),
        },
    );
}

pub fn resolve_type_info(
    index: &TypeIndex,
    current_key: &(Realm, String),
    type_info: &TypeInfo,
    source_file: &PathBuf,
) -> Result<TypeResolveResult, Diagnostic> {
    let mut visiting = HashSet::new();
    let mut used_shared_imports = BTreeMap::new();
    let mut used_local_alias = false;
    let ty = resolve_inner(
        index,
        current_key,
        type_info,
        source_file,
        &mut visiting,
        &mut used_shared_imports,
        &mut used_local_alias,
        true,
    )?;
    Ok(TypeResolveResult {
        ty,
        used_shared_imports,
        used_local_alias,
    })
}

#[allow(clippy::too_many_arguments)]
fn resolve_inner(
    index: &TypeIndex,
    current_key: &(Realm, String),
    type_info: &TypeInfo,
    source_file: &PathBuf,
    visiting: &mut HashSet<String>,
    used_shared_imports: &mut BTreeMap<String, String>,
    used_local_alias: &mut bool,
    record_imports: bool,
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

    match type_info {
        TypeInfo::Basic(tok) => {
            let name = extract_ident(tok);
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
                        if decl.has_generics {
                            return Err(make_err(
                                codes::TYPE_UNSUPPORTED,
                                format!(
                                    "generic type `{name}` is not supported in RoGrid network endpoints"
                                ),
                                Some("use a concrete non-generic type alias instead"),
                            ));
                        }
                        let visit_key =
                            format!("{}:{}::{}", current_key.0.as_str(), current_key.1, name);
                        if !visiting.insert(visit_key.clone()) {
                            return Err(make_err(
                                codes::TYPE_UNSUPPORTED,
                                format!(
                                    "recursive type alias `{name}` is not supported in RoGrid endpoints"
                                ),
                                None,
                            ));
                        }
                        if record_imports {
                            *used_local_alias = true;
                        }
                        let res = resolve_inner(
                            index,
                            current_key,
                            &decl.type_info,
                            &mod_table.file,
                            visiting,
                            used_shared_imports,
                            used_local_alias,
                            false,
                        );
                        visiting.remove(&visit_key);
                        return res;
                    }

                    // 2. Roblox DataType (Vector3, CFrame, Color3, Content, UDim2, etc.)
                    if is_unreplicable_datatype(&name) {
                        return Err(make_err(
                            codes::TYPE_UNSUPPORTED,
                            format!(
                                "Roblox datatype `{name}` cannot be replicated across Roblox remotes"
                            ),
                            Some("replace it with a serializable Luau or Roblox datatype"),
                        ));
                    }
                    if roblox_api::is_datatype(&name) {
                        // Roblox's `typeof(CFrame.new())` returns `"CFrame"`, never `"CoordinateFrame"`.
                        let canonical = if name == "CoordinateFrame" {
                            "CFrame".to_string()
                        } else {
                            name
                        };
                        return Ok(TypeIR::RobloxDataType(canonical));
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
                visiting,
                used_shared_imports,
                used_local_alias,
                record_imports,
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
                visiting,
                used_shared_imports,
                used_local_alias,
                record_imports,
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
                            visiting,
                            used_shared_imports,
                            used_local_alias,
                            record_imports,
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
                            visiting,
                            used_shared_imports,
                            used_local_alias,
                            record_imports,
                        )?;
                        let val_ty = resolve_inner(
                            index,
                            current_key,
                            field.value(),
                            source_file,
                            visiting,
                            used_shared_imports,
                            used_local_alias,
                            record_imports,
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
                    visiting,
                    used_shared_imports,
                    used_local_alias,
                    record_imports,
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
                    visiting,
                    used_shared_imports,
                    used_local_alias,
                    record_imports,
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
            let item_name = match type_info.as_ref() {
                IndexedTypeInfo::Basic(tok) => extract_ident(tok),
                IndexedTypeInfo::Generic { base, .. } => {
                    return Err(make_err(
                        codes::TYPE_UNSUPPORTED,
                        format!(
                            "generic type `{mod_name}.{}` is not supported in RoGrid network endpoints",
                            extract_ident(base)
                        ),
                        Some("define a concrete non-generic type alias instead"),
                    ));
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

            let (target_realm, target_path, raw_alias) =
                mod_table.imports.get(&mod_name).ok_or_else(|| {
                    make_err(
                        codes::TYPE_UNRESOLVED,
                        format!(
                            "module `{mod_name}` is not imported via `local {mod_name} = require(...)`"
                        ),
                        Some("import the type module from `@shared/*`"),
                    )
                })?;

            let target_key = (*target_realm, target_path.clone());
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
            if decl.has_generics {
                return Err(make_err(
                    codes::TYPE_UNSUPPORTED,
                    format!(
                        "generic type `{mod_name}.{item_name}` is not supported in RoGrid endpoints"
                    ),
                    None,
                ));
            }

            if record_imports {
                if *target_realm == Realm::Shared {
                    used_shared_imports.insert(mod_name.clone(), raw_alias.clone());
                } else {
                    *used_local_alias = true;
                }
            }

            let visit_key = format!("{}:{}::{}", target_key.0.as_str(), target_key.1, item_name);
            if !visiting.insert(visit_key.clone()) {
                return Err(make_err(
                    codes::TYPE_UNSUPPORTED,
                    format!("recursive type alias `{mod_name}.{item_name}` is not supported"),
                    None,
                ));
            }
            let res = resolve_inner(
                index,
                &target_key,
                &decl.type_info,
                &target_table.file,
                visiting,
                used_shared_imports,
                used_local_alias,
                false,
            );
            visiting.remove(&visit_key);
            res
        }

        TypeInfo::Generic { base, .. } => Err(make_err(
            codes::TYPE_UNSUPPORTED,
            format!(
                "generic type `{}<...>` is not supported in RoGrid network endpoints",
                extract_ident(base)
            ),
            Some("use concrete types in network endpoint signatures"),
        )),

        TypeInfo::Callback { .. } => Err(make_err(
            codes::TYPE_UNSUPPORTED,
            "function/callback types cannot be serialized across Roblox remotes".to_string(),
            None,
        )),

        TypeInfo::Intersection(_) => Err(make_err(
            codes::TYPE_UNSUPPORTED,
            "intersection types (`&`) are not supported in RoGrid network endpoints".to_string(),
            Some("combine fields into a single record table type instead"),
        )),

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
