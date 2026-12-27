use quote::{format_ident, quote};
use reed_compiler::{Schema, ast::Type as GraphqlType, schema::ExtendedType, validation::Valid};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    ops::Range,
    path::{Path, PathBuf},
};
use syn::{
    GenericArgument, Item, PathArguments, Type, ext::IdentExt, spanned::Spanned, visit::Visit,
    visit_mut::VisitMut,
};

use crate::{BuildError, codegen};

#[allow(dead_code)]
pub(crate) fn synchronize(schema: &Valid<Schema>, path: &Path) -> Result<(), BuildError> {
    synchronize_with_config(schema, path, &crate::directives::DirectiveConfig::default())
}

pub(crate) fn synchronize_with_config(
    schema: &Valid<Schema>,
    path: &Path,
    config: &crate::directives::DirectiveConfig,
) -> Result<(), BuildError> {
    synchronize_with_relay(schema, path, config, &crate::relay::RelayConfig::default())
}

pub(crate) fn synchronize_with_relay(
    schema: &Valid<Schema>,
    path: &Path,
    config: &crate::directives::DirectiveConfig,
    relay: &crate::relay::RelayConfig,
) -> Result<(), BuildError> {
    let source_error = |source| BuildError::ResolverSource {
        path: path.to_owned(),
        source,
    };
    let runtime_directives = crate::directives::collect_runtime_directives(schema, config)
        .map_err(BuildError::Codegen)?;
    // Every resolver source read or written must stay beneath the entry's directory.
    let root = path.parent().unwrap_or(Path::new(""));
    let existing = read_existing(root, path)?;
    let scalar_plan = scalar_sync_plan(schema, existing.as_deref());
    let query = schema
        .schema_definition
        .query
        .as_ref()
        .and_then(|name| schema.get_object(name.as_str()))
        .ok_or_else(|| {
            source_error(syn::Error::new(
                proc_macro2::Span::call_site(),
                "A query root object is required",
            ))
        })?;
    let roots = std::iter::once(query)
        .chain(
            schema
                .schema_definition
                .mutation
                .as_ref()
                .and_then(|name| schema.get_object(name.as_str())),
        )
        .chain(
            schema
                .schema_definition
                .subscription
                .as_ref()
                .and_then(|name| schema.get_object(name.as_str())),
        )
        .collect::<Vec<_>>();
    let subscription_name = schema
        .schema_definition
        .subscription
        .as_ref()
        .map(|name| name.as_str());
    let root_types = roots
        .iter()
        .map(|root| root.name.as_str())
        .collect::<Vec<_>>();
    let root_objects = roots
        .iter()
        .map(|root| rust_ident(root.name.as_str()))
        .collect::<Vec<_>>();
    let root_resolvers = roots
        .iter()
        .map(|root| format_ident!("{}Resolver", codegen::rust_name(root.name.as_str())))
        .collect::<Vec<_>>();
    let relay_plan = crate::relay::RelayPlan::resolve(schema, relay, &root_types)
        .map_err(BuildError::Codegen)?;
    let object_names = codegen::non_root_object_names(schema, &root_types);
    let mut object_plans = Vec::new();
    let mut stored_field_coordinates = BTreeMap::new();
    let mut field_resolvers = Vec::new();
    for root in &roots {
        field_resolvers.extend(
            root.fields
                .iter()
                .map(|(name, field)| {
                    field_resolver(
                        schema,
                        root.name.as_str(),
                        name.as_str(),
                        field
                            .arguments
                            .iter()
                            .map(|argument| codegen::rust_name(argument.name.as_str()))
                            .collect(),
                        &field.ty,
                        &root_types,
                        &relay_plan,
                        subscription_name == Some(root.name.as_str()),
                    )
                })
                .collect::<Result<Vec<_>, BuildError>>()?,
        );
    }
    for object_name in &object_names {
        if relay_plan.is_builtin_object(object_name) {
            continue;
        }
        let object_type = schema
            .get_object(object_name)
            .expect("non-root Object type must exist");
        let object_ident = rust_ident(object_name);
        let mapped_object = object_ident.unraw().to_string();
        let mut stored_fields = Vec::new();
        let mut resolver_fields = BTreeMap::new();
        for (name, field) in &object_type.fields {
            let graphql_field = name.as_str();
            let mapped_field = codegen::rust_name(graphql_field);
            if codegen::is_stored_field(schema, object_name, field, &root_types) {
                let ty_tokens = codegen::resolver_return_type(
                    schema,
                    object_name,
                    graphql_field,
                    &field.ty,
                    &quote! { crate::generated::types },
                )
                .map_err(BuildError::Codegen)?;
                let ty = syn::parse2(ty_tokens).expect("generated stored field type must parse");
                stored_field_coordinates.insert(
                    (mapped_object.clone(), mapped_field.clone()),
                    (object_name.clone(), mapped_field.clone()),
                );
                stored_fields.push(StoredFieldSpec {
                    graphql_name: graphql_field.to_owned(),
                    mapped_name: mapped_field,
                    ident: rust_ident(graphql_field),
                    ty,
                });
            } else {
                resolver_fields.insert(mapped_field, graphql_field.to_owned());
                field_resolvers.push(field_resolver(
                    schema,
                    object_name,
                    graphql_field,
                    field
                        .arguments
                        .iter()
                        .map(|argument| codegen::rust_name(argument.name.as_str()))
                        .collect(),
                    &field.ty,
                    &root_types,
                    &relay_plan,
                    false,
                )?);
            }
        }
        object_plans.push(ObjectStructPlan {
            graphql_name: object_name.clone(),
            mapped_name: mapped_object,
            ident: object_ident,
            stored_fields,
            resolver_fields,
        });
    }

    let mut writes = Vec::new();
    let mut watched_paths = BTreeSet::from([path.to_owned()]);
    let ScalarSourcePlan {
        directory: scalar_directory,
        file: scalar_source,
    } = scalar_source_plan(root, path, &scalar_plan, &mut watched_paths)?;
    let updated = match existing
        .as_deref()
        .filter(|source| !source.trim().is_empty())
    {
        None => {
            let mut scope = RenderScope::default();
            scope.names.extend(
                object_plans
                    .iter()
                    .map(|plan| &plan.ident)
                    .chain(&root_objects)
                    .chain(scalar_plan.scalars.iter().map(|(_, scalar)| scalar))
                    .map(|name| name.unraw().to_string()),
            );
            let sync = scope.standard("Sync");
            let generics: syn::Generics = syn::parse_str(&format!("<C: {sync}>")).unwrap();
            let context: Type = syn::parse_quote!(C);
            let root_declarations = root_objects
                .iter()
                .map(|object| format!("#[allow(non_camel_case_types)]\npub struct {object};"))
                .collect::<Vec<_>>()
                .join("\n\n");
            let object_declarations = object_plans
                .iter()
                .map(|plan| render_object_struct(plan, &scope))
                .collect::<Vec<_>>()
                .join("\n\n");
            let root_implementations = root_objects
                .iter()
                .zip(&root_resolvers)
                .map(|(object, resolver)| {
                    format!(
                        "#[allow(non_snake_case)]\nimpl<C: {sync}> crate::generated::resolvers::{resolver}<C> for self::{object} {{}}"
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            let field_implementations = field_resolvers
                .iter()
                .map(|resolver| render_field_resolver(resolver, &generics, &context, &scope))
                .collect::<Vec<_>>()
                .join("\n\n");
            format!(
                "{root_declarations}\n\n\
                 {object_declarations}\n\n\
                 {root_implementations}\n",
            ) + if field_implementations.is_empty() {
                ""
            } else {
                "\n"
            } + &field_implementations
                + if field_implementations.is_empty() {
                    ""
                } else {
                    "\n"
                }
        }
        Some(source) => {
            let mut stale_errors = Vec::new();
            let mut existing_resolvers = BTreeSet::new();
            let external = reconcile_external_modules(
                root,
                path,
                source,
                &field_resolvers,
                &stored_field_coordinates,
                &mut stale_errors,
                &mut existing_resolvers,
            )?;
            watched_paths.extend(external.paths);
            writes.extend(external.writes);
            let entry_ast = syn::parse_file(source).map_err(source_error)?;
            collect_existing_resolvers_in_items(&entry_ast.items, &mut existing_resolvers);
            let reexported_structs =
                resolve_reexported_structs(root, path, &entry_ast, &object_plans)?;
            let updated_entry = update_existing(
                path,
                source,
                &root_objects,
                &root_resolvers,
                &object_plans,
                &reexported_structs,
                &field_resolvers,
                &stored_field_coordinates,
                &existing_resolvers,
                &external.fields,
                &scalar_plan.names,
                &mut stale_errors,
            )
            .map_err(source_error)?;
            if !stale_errors.is_empty() {
                let message = stale_errors
                    .iter()
                    .map(|(_, msg)| msg.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let (err_path, span) = stale_errors[0].0.clone();
                return Err(BuildError::ResolverSource {
                    path: err_path,
                    source: syn::Error::new(span, message),
                });
            }
            reconcile_external_reexported_structs(
                root,
                path,
                &object_plans,
                &reexported_structs,
                &existing_resolvers,
                &mut writes,
                &mut watched_paths,
            )?;
            updated_entry
        }
    };
    let (removed_scalars, scalar_file_removed) =
        reconcile_scalar_source(scalar_source, &scalar_plan, &mut writes)?;
    let updated = reconcile_scalar_entry_items(
        &updated,
        &scalar_plan.module,
        scalar_plan.previous_module.as_deref(),
        &scalar_plan.scalars,
        &removed_scalars,
        scalar_file_removed,
    );
    let (directives_directory, directives_present) = reconcile_directives_source(
        root,
        path,
        &runtime_directives,
        &mut writes,
        &mut watched_paths,
    )?;
    let updated = reconcile_directives_entry_mod(&updated, directives_present);
    syn::parse_file(&updated).map_err(source_error)?;

    if existing.as_deref() != Some(updated.as_str()) {
        writes.push(PlannedWrite {
            path: path.to_owned(),
            original: existing,
            updated: Some(updated),
            permissions: None,
        });
    }
    // Reject unrepresentable watch paths before any resolver source is written.
    crate::check_directive_paths(watched_paths.iter().map(PathBuf::as_path))?;
    commit_synchronization(root, writes, scalar_directory.or(directives_directory))?;
    crate::rerun_if_changed(watched_paths.iter().map(PathBuf::as_path))
}

struct ScalarSyncPlan {
    scalars: Vec<(String, syn::Ident)>,
    names: BTreeSet<String>,
    previous_module: Option<String>,
    module: String,
    stale: BTreeSet<String>,
}

fn scalar_sync_plan(schema: &Valid<Schema>, existing: Option<&str>) -> ScalarSyncPlan {
    let mut scalars = schema
        .types
        .values()
        .filter_map(|definition| match definition {
            ExtendedType::Scalar(scalar) if !scalar.is_built_in() => Some((
                scalar.name.as_str().to_owned(),
                rust_ident(scalar.name.as_str()),
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    scalars.sort_by(|left, right| left.0.cmp(&right.0));
    let names = scalars
        .iter()
        .map(|(_, scalar)| scalar.to_string())
        .collect::<BTreeSet<_>>();
    let previous_module = existing.and_then(scalar_module_from_entry);
    let module = previous_module
        .as_ref()
        .filter(|module| !names.contains(*module))
        .cloned()
        .unwrap_or_else(|| scalar_module_name(&names));
    let entry_module = previous_module.as_deref().unwrap_or(&module);
    let stale = existing
        .map(|source| scalar_entry_names(source, entry_module))
        .unwrap_or_default()
        .difference(&names)
        .cloned()
        .collect();
    ScalarSyncPlan {
        scalars,
        names,
        previous_module,
        module,
        stale,
    }
}

#[derive(Default)]
struct ScalarSourcePlan {
    directory: Option<PathBuf>,
    file: Option<ScalarSourceFile>,
}

struct ScalarSourceFile {
    source_path: PathBuf,
    target_path: PathBuf,
    existing: Option<String>,
    permissions: Option<fs::Permissions>,
}

fn scalar_source_plan(
    root: &Path,
    path: &Path,
    scalars: &ScalarSyncPlan,
    watched_paths: &mut BTreeSet<PathBuf>,
) -> Result<ScalarSourcePlan, BuildError> {
    if scalars.scalars.is_empty() && (scalars.stale.is_empty() || scalars.previous_module.is_none())
    {
        return Ok(ScalarSourcePlan::default());
    }
    let directory = if path.ends_with("mod.rs") {
        path.parent().unwrap_or(Path::new("")).to_owned()
    } else {
        path.with_extension("")
    };
    let source_module = scalars
        .previous_module
        .as_deref()
        .unwrap_or(&scalars.module);
    let source_path = directory.join(format!("{source_module}.rs"));
    let target_path = directory.join(format!("{}.rs", scalars.module));
    let directory_exists = source_exists(&directory)?;
    let existing = directory_exists
        .then(|| read_existing(root, &source_path))
        .transpose()?
        .flatten();
    // A renamed module is a new file, so carry the original access mode to it.
    let permissions = existing
        .is_some()
        .then(|| fs::symlink_metadata(&source_path).map(|metadata| metadata.permissions()))
        .transpose()
        .map_err(|source| BuildError::Io {
            path: source_path.clone(),
            source,
        })?;
    if source_path != target_path && read_existing(root, &target_path)?.is_some() {
        return Err(BuildError::ResolverSource {
            path: target_path,
            source: syn::Error::new(
                proc_macro2::Span::call_site(),
                "Custom scalar module destination already exists",
            ),
        });
    }
    watched_paths.insert(source_path.clone());
    watched_paths.insert(target_path.clone());
    Ok(ScalarSourcePlan {
        directory: (!directory_exists).then_some(directory),
        file: Some(ScalarSourceFile {
            source_path,
            target_path,
            existing,
            permissions,
        }),
    })
}

fn reconcile_scalar_source(
    source: Option<ScalarSourceFile>,
    scalars: &ScalarSyncPlan,
    writes: &mut Vec<PlannedWrite>,
) -> Result<(BTreeSet<String>, bool), BuildError> {
    let Some(ScalarSourceFile {
        source_path,
        target_path,
        existing,
        permissions,
    }) = source
    else {
        return Ok((BTreeSet::new(), false));
    };
    let external = writes
        .iter()
        .find(|write| write.path == source_path)
        .and_then(|write| write.updated.as_deref());
    let base = external.or(existing.as_deref());
    let (updated, removed) = reconcile_scalar_scaffolds(base, &scalars.scalars, &scalars.stale)
        .map_err(|source| BuildError::ResolverSource {
            path: target_path.clone(),
            source,
        })?;
    let file_removed = scalars.scalars.is_empty() && updated.trim().is_empty();
    let scalar_existed = existing.is_some();
    let updated = if file_removed {
        None
    } else {
        syn::parse_file(&updated).map_err(|source| BuildError::ResolverSource {
            path: target_path.clone(),
            source,
        })?;
        Some(updated)
    };
    if source_path != target_path {
        if let Some(write) = writes.iter_mut().find(|write| write.path == source_path) {
            write.updated = None;
        } else if scalar_existed {
            writes.push(PlannedWrite {
                path: source_path,
                original: existing,
                updated: None,
                permissions: None,
            });
        }
        writes.push(PlannedWrite {
            path: target_path,
            original: None,
            updated,
            permissions,
        });
    } else if let Some(write) = writes.iter_mut().find(|write| write.path == target_path) {
        write.updated = updated;
    } else if existing != updated {
        writes.push(PlannedWrite {
            path: target_path,
            original: existing,
            updated,
            permissions: None,
        });
    }
    Ok((removed, file_removed && scalar_existed))
}

fn commit_synchronization(
    root: &Path,
    writes: Vec<PlannedWrite>,
    scalar_directory: Option<PathBuf>,
) -> Result<(), BuildError> {
    if let Some(directory) = &scalar_directory {
        fs::create_dir(directory).map_err(|source| BuildError::Io {
            path: directory.clone(),
            source,
        })?;
    }
    let commit = (|| {
        for write in &writes {
            if read_existing(root, &write.path)? != write.original {
                return Err(BuildError::ResolverSource {
                    path: write.path.clone(),
                    source: syn::Error::new(
                        proc_macro2::Span::call_site(),
                        "Resolver source changed during synchronization",
                    ),
                });
            }
        }
        commit_writes(root, writes)
    })();
    if let Err(error) = commit {
        if let Some(directory) = scalar_directory
            && let Err(cleanup) = fs::remove_dir(&directory)
            && cleanup.kind() != std::io::ErrorKind::NotFound
        {
            return Err(BuildError::Io {
                path: directory,
                source: std::io::Error::other(format!(
                    "{error}; could not remove scalar module directory: {cleanup}"
                )),
            });
        }
        return Err(error);
    }
    Ok(())
}

fn scalar_module_name(scalars: &BTreeSet<String>) -> String {
    let mut name = "scalars".to_owned();
    while scalars.contains(&name) {
        name.insert(0, '_');
    }
    name
}

fn has_module(source: &str, module_name: &str) -> bool {
    syn::parse_file(source).is_ok_and(|file| {
        file.items
            .iter()
            .any(|item| matches!(item, Item::Mod(module) if module.ident.unraw() == module_name))
    })
}

fn scalar_module_from_entry(source: &str) -> Option<String> {
    let file = syn::parse_file(source).ok()?;
    let modules = file
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Mod(module)
                if module.ident.unraw().to_string().trim_start_matches('_') == "scalars" =>
            {
                Some(module.ident.unraw().to_string())
            }
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    file.items
        .iter()
        .filter_map(|item| match item {
            Item::Use(item) if matches!(item.vis, syn::Visibility::Public(_)) => Some(&item.tree),
            _ => None,
        })
        .flat_map(use_paths)
        .find_map(|path| match path.as_slice() {
            [root, module, _] if root == "self" && modules.contains(module) => Some(module.clone()),
            _ => None,
        })
}

fn scalar_entry_names(source: &str, module_name: &str) -> BTreeSet<String> {
    let Ok(file) = syn::parse_file(source) else {
        return BTreeSet::new();
    };
    file.items
        .iter()
        .filter_map(|item| match item {
            Item::Use(item) if matches!(item.vis, syn::Visibility::Public(_)) => Some(&item.tree),
            _ => None,
        })
        .flat_map(use_paths)
        .filter_map(|path| match path.as_slice() {
            [root, module, name] if root == "self" && module == module_name => Some(name.clone()),
            _ => None,
        })
        .collect()
}

fn reconcile_scalar_entry_items(
    source: &str,
    module_name: &str,
    previous_module_name: Option<&str>,
    scalars: &[(String, syn::Ident)],
    removed_scalars: &BTreeSet<String>,
    scalar_file_removed: bool,
) -> String {
    let mut updated = source.to_owned();
    if let Ok(file) = syn::parse_file(source) {
        let source_offset = if source.starts_with('\u{feff}') { 3 } else { 0 }
            + file.shebang.as_ref().map_or(0, String::len);
        let previous_module = previous_module_name.filter(|previous| *previous != module_name);
        let mut edits = Vec::new();
        for item in &file.items {
            match item {
                Item::Mod(module)
                    if (scalar_file_removed && module.ident.unraw() == module_name)
                        || previous_module.is_some_and(|name| module.ident.unraw() == name) =>
                {
                    edits.push((item.span().byte_range(), String::new()));
                }
                Item::Use(item_use) if matches!(item_use.vis, syn::Visibility::Public(_)) => {
                    let (tree, changed) = filter_scalar_use_tree(
                        &item_use.tree,
                        &mut Vec::new(),
                        module_name,
                        previous_module,
                        removed_scalars,
                        scalar_file_removed,
                    );
                    if changed {
                        let replacement = tree.map_or_else(String::new, |tree| {
                            let mut item_use = item_use.clone();
                            item_use.tree = tree;
                            quote!(#item_use).to_string()
                        });
                        edits.push((item.span().byte_range(), replacement));
                    }
                }
                _ => {}
            }
        }
        for (range, replacement) in edits.into_iter().rev() {
            updated.replace_range(
                range.start + source_offset..range.end + source_offset,
                &replacement,
            );
        }
    }

    let mut additions = Vec::new();
    if !scalars.is_empty() && !has_module(&updated, module_name) {
        additions.push(format!("mod {module_name};"));
    }
    let existing = scalar_entry_names(&updated, module_name);
    for (_, scalar) in scalars {
        let declaration = format!("pub use self::{module_name}::{scalar};");
        if !existing.contains(&scalar.to_string()) {
            additions.push(declaration);
        }
    }
    if additions.is_empty() {
        updated
    } else {
        let insertion = module_item_insertion_offset(&updated);
        let separator = if insertion > 0 && !updated[..insertion].ends_with('\n') {
            "\n"
        } else {
            ""
        };
        updated.insert_str(
            insertion,
            &format!("{separator}{}\n\n", additions.join("\n")),
        );
        updated
    }
}

fn filter_scalar_use_tree(
    tree: &syn::UseTree,
    prefix: &mut Vec<String>,
    module_name: &str,
    previous_module: Option<&str>,
    removed_scalars: &BTreeSet<String>,
    remove_current_module: bool,
) -> (Option<syn::UseTree>, bool) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.to_string());
            let (tree, changed) = filter_scalar_use_tree(
                &path.tree,
                prefix,
                module_name,
                previous_module,
                removed_scalars,
                remove_current_module,
            );
            prefix.pop();
            let tree = tree.map(|tree| {
                let mut path = path.clone();
                path.tree = Box::new(tree);
                syn::UseTree::Path(path)
            });
            (tree, changed)
        }
        syn::UseTree::Name(name) => {
            let remove = match prefix.as_slice() {
                [root, module] if root == "self" => {
                    previous_module == Some(module.as_str())
                        || (module == module_name
                            && (remove_current_module
                                || removed_scalars.contains(&name.ident.to_string())))
                }
                _ => false,
            };
            ((!remove).then(|| tree.clone()), remove)
        }
        syn::UseTree::Group(group) => {
            let mut changed = false;
            let items = group
                .items
                .iter()
                .filter_map(|tree| {
                    let (tree, item_changed) = filter_scalar_use_tree(
                        tree,
                        prefix,
                        module_name,
                        previous_module,
                        removed_scalars,
                        remove_current_module,
                    );
                    changed |= item_changed;
                    tree
                })
                .collect::<syn::punctuated::Punctuated<_, syn::Token![,]>>();
            let tree = (!items.is_empty()).then(|| {
                let mut group = group.clone();
                group.items = items;
                syn::UseTree::Group(group)
            });
            (tree, changed)
        }
        syn::UseTree::Rename(rename) => {
            let remove = match prefix.as_slice() {
                [root, module] if root == "self" => {
                    previous_module == Some(module.as_str())
                        || (module == module_name
                            && (remove_current_module
                                || removed_scalars.contains(&rename.ident.to_string())))
                }
                _ => false,
            };
            ((!remove).then(|| tree.clone()), remove)
        }
        syn::UseTree::Glob(_) => {
            let remove = matches!(prefix.as_slice(), [root, module]
                if root == "self"
                    && (previous_module == Some(module.as_str())
                        || (module == module_name && remove_current_module)));
            ((!remove).then(|| tree.clone()), remove)
        }
    }
}

fn use_paths(tree: &syn::UseTree) -> Vec<Vec<String>> {
    fn collect(tree: &syn::UseTree, prefix: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        match tree {
            syn::UseTree::Path(path) => {
                prefix.push(path.ident.to_string());
                collect(&path.tree, prefix, paths);
                prefix.pop();
            }
            syn::UseTree::Name(name) => {
                let mut path = prefix.clone();
                path.push(name.ident.to_string());
                paths.push(path);
            }
            syn::UseTree::Group(group) => {
                for item in &group.items {
                    collect(item, prefix, paths);
                }
            }
            syn::UseTree::Rename(_) | syn::UseTree::Glob(_) => {}
        }
    }

    let mut paths = Vec::new();
    collect(tree, &mut Vec::new(), &mut paths);
    paths
}

fn module_item_insertion_offset(source: &str) -> usize {
    let Ok(file) = syn::parse_file(source) else {
        return 0;
    };
    let source_offset = if source.starts_with('\u{feff}') { 3 } else { 0 }
        + file.shebang.as_ref().map_or(0, String::len);
    file.attrs
        .iter()
        .filter(|attribute| matches!(attribute.style, syn::AttrStyle::Inner(_)))
        .map(|attribute| attribute.span().byte_range().end + source_offset)
        .max()
        .map(|end| {
            source[end..]
                .find('\n')
                .map_or(end, |offset| end + offset + 1)
        })
        .unwrap_or(source_offset)
}

fn reconcile_scalar_scaffolds(
    source: Option<&str>,
    scalars: &[(String, syn::Ident)],
    stale_scalars: &BTreeSet<String>,
) -> syn::Result<(String, BTreeSet<String>)> {
    let Some(source) = source.filter(|source| !source.trim().is_empty()) else {
        return Ok((render_scalar_scaffolds(scalars), BTreeSet::new()));
    };
    let ast = syn::parse_file(source)?;
    let existing = ast
        .items
        .iter()
        .filter_map(item_type_name)
        .collect::<BTreeSet<_>>();
    let mut updated = source.to_owned();
    let mut removals = Vec::new();
    let mut removed_scalars = BTreeSet::new();
    for item in &ast.items {
        let Some(ident) =
            item_type_ident(item).filter(|ident| stale_scalars.contains(&ident.to_string()))
        else {
            continue;
        };
        let generated = render_scalar_scaffolds(&[(String::new(), ident.clone())]);
        let start = item.span().byte_range().start;
        let range = start..start + generated.len();
        if source.get(range.clone()) == Some(generated.as_str()) {
            removals.push(range);
            removed_scalars.insert(ident.to_string());
        }
    }
    for range in removals.into_iter().rev() {
        updated.replace_range(range, "");
    }

    let missing = scalars
        .iter()
        .filter(|(_, scalar)| !existing.contains(&scalar.unraw().to_string()))
        .cloned()
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        let addition = render_scalar_scaffolds(&missing);
        updated = if updated.trim().is_empty() {
            addition
        } else {
            format!(
                "{updated}{}{addition}",
                if updated.ends_with('\n') {
                    "\n"
                } else {
                    "\n\n"
                }
            )
        };
    }
    Ok((updated, removed_scalars))
}

fn render_scalar_scaffolds(scalars: &[(String, syn::Ident)]) -> String {
    scalars
        .iter()
        .map(|(_, scalar)| {
            format!(
                "pub struct {scalar}(::std::string::String);\n\n\
                 impl ::necrassrs::Scalar for {scalar} {{\n\
                     fn parse_literal(\n\
                         value: &::necrassrs::ScalarLiteral,\n\
                     ) -> ::core::result::Result<Self, ::necrassrs::ScalarError> {{\n\
                         match value {{\n\
                             ::necrassrs::ScalarLiteral::String(value) => ::core::result::Result::Ok(Self(value.to_owned())),\n\
                             _ => ::core::result::Result::Err(::necrassrs::ScalarError::new(\"expected a string literal\")),\n\
                         }}\n\
                     }}\n\n\
                     fn parse_value(\n\
                         value: &::necrassrs::JsonValue,\n\
                     ) -> ::core::result::Result<Self, ::necrassrs::ScalarError> {{\n\
                         value.as_str()\n\
                             .map(|value| Self(value.to_owned()))\n\
                             .ok_or_else(|| ::necrassrs::ScalarError::new(\"expected a string value\"))\n\
                     }}\n\n\
                     fn serialize(&self) -> ::core::result::Result<::necrassrs::JsonValue, ::necrassrs::ScalarError> {{\n\
                         ::core::result::Result::Ok(self.0.as_str().into())\n\
                     }}\n\
                 }}"
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
        + "\n"
}

struct ExternalReconciliation {
    fields: BTreeMap<(String, String), PathBuf>,
    paths: BTreeSet<PathBuf>,
    writes: Vec<PlannedWrite>,
}

struct PlannedWrite {
    path: PathBuf,
    original: Option<String>,
    updated: Option<String>,
    /// Access mode for the written file when it differs from the destination's
    /// current mode, such as a module moved from another path.
    permissions: Option<fs::Permissions>,
}

fn commit_writes(root: &Path, writes: Vec<PlannedWrite>) -> Result<(), BuildError> {
    commit_writes_with(root, writes, replace_file, |path| fs::remove_file(path))
}

/// Replaces `path` with `source`, applying `permissions` or, when absent, the
/// destination's current permissions.
fn replace_file(
    path: &Path,
    source: &str,
    permissions: Option<&fs::Permissions>,
) -> std::io::Result<()> {
    let permissions = match permissions {
        Some(permissions) => Some(permissions.clone()),
        None => match fs::metadata(path) {
            Ok(metadata) => Some(metadata.permissions()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        },
    };
    replace_file_with(
        path,
        source,
        permissions.as_ref(),
        |_, staged, source| std::io::Write::write_all(staged, source.as_bytes()),
        |staged, target| fs::rename(staged, target),
    )
}

fn replace_file_with(
    path: &Path,
    source: &str,
    permissions: Option<&fs::Permissions>,
    write_staged: impl FnOnce(&Path, &mut fs::File, &str) -> std::io::Result<()>,
    replace: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    static NEXT_STAGING_FILE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut attempt = 0;
    let (staged_path, mut staged) = loop {
        let sequence = NEXT_STAGING_FILE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let staged_path = parent.join(format!(".necrassrs-{}-{sequence}.tmp", std::process::id()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        // Never create the staging file more permissive than its final mode;
        // a descriptor opened before the mode changes keeps its access.
        #[cfg(unix)]
        if let Some(permissions) = permissions {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            options.mode(permissions.mode() & 0o777);
        }
        match options.open(&staged_path) {
            Ok(staged) => break (staged_path, staged),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 127 => {
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    };

    let result = permissions
        .map_or(Ok(()), |permissions| {
            staged.set_permissions(permissions.clone())
        })
        .and_then(|()| write_staged(&staged_path, &mut staged, source));
    drop(staged);
    let result = result.and_then(|()| replace(&staged_path, path));
    if let Err(error) = result {
        return match fs::remove_file(&staged_path) {
            Ok(()) => Err(error),
            Err(cleanup) if cleanup.kind() == std::io::ErrorKind::NotFound => Err(error),
            Err(cleanup) => Err(std::io::Error::new(
                error.kind(),
                format!(
                    "{error}; could not remove staging file {}: {cleanup}",
                    staged_path.display()
                ),
            )),
        };
    }
    Ok(())
}

fn commit_writes_with(
    root: &Path,
    writes: Vec<PlannedWrite>,
    mut write_file: impl FnMut(&Path, &str, Option<&fs::Permissions>) -> std::io::Result<()>,
    mut remove_file: impl FnMut(&Path) -> std::io::Result<()>,
) -> Result<(), BuildError> {
    // Original modes, recorded before each write so rollback can recreate
    // deleted files without widening their access.
    let mut original_permissions = Vec::with_capacity(writes.len());
    for (index, write) in writes.iter().enumerate() {
        let failure = match read_existing(root, &write.path) {
            Ok(current) if current != write.original => Some(std::io::Error::other(
                "Resolver source changed during synchronization",
            )),
            Ok(current) => match current
                .map(|_| fs::metadata(&write.path).map(|metadata| metadata.permissions()))
                .transpose()
            {
                Ok(permissions) => {
                    original_permissions.push(permissions);
                    match &write.updated {
                        Some(updated) => {
                            write_file(&write.path, updated, write.permissions.as_ref()).err()
                        }
                        None => remove_file(&write.path).err(),
                    }
                }
                Err(error) => Some(error),
            },
            Err(error) => Some(std::io::Error::other(error.to_string())),
        };
        let Some(source) = failure else {
            continue;
        };
        return rollback_writes(
            root,
            &writes[..index],
            &original_permissions[..index],
            &write.path,
            source,
            &mut write_file,
            &mut remove_file,
        );
    }
    Ok(())
}

fn rollback_writes(
    root: &Path,
    writes: &[PlannedWrite],
    original_permissions: &[Option<fs::Permissions>],
    failed_path: &Path,
    commit_error: std::io::Error,
    write_file: &mut impl FnMut(&Path, &str, Option<&fs::Permissions>) -> std::io::Result<()>,
    remove_file: &mut impl FnMut(&Path) -> std::io::Result<()>,
) -> Result<(), BuildError> {
    let mut rollback_failure = None;
    for (write, permissions) in writes.iter().zip(original_permissions).rev() {
        let result = match read_existing(root, &write.path) {
            Ok(current) if current == write.updated => match &write.original {
                Some(original) => write_file(&write.path, original, permissions.as_ref()),
                None => match remove_file(&write.path) {
                    Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    result => result,
                },
            },
            Ok(_) => Err(std::io::Error::other(
                "Resolver source changed during rollback",
            )),
            Err(error) => Err(std::io::Error::other(error.to_string())),
        };
        if let Err(source) = result
            && rollback_failure.is_none()
        {
            rollback_failure = Some((write.path.clone(), source));
        }
    }
    if let Some((rollback_path, rollback_error)) = rollback_failure {
        return Err(BuildError::Io {
            path: rollback_path.clone(),
            source: std::io::Error::other(format!(
                "Commit failed for {}: {commit_error}; rollback failed for {}: {rollback_error}",
                failed_path.display(),
                rollback_path.display()
            )),
        });
    }
    Err(BuildError::Io {
        path: failed_path.to_owned(),
        source: commit_error,
    })
}

fn reconcile_external_modules(
    root: &Path,
    entry_path: &Path,
    entry_source: &str,
    field_resolvers: &[FieldResolver],
    stored_fields: &BTreeMap<(String, String), (String, String)>,
    stale_errors: &mut Vec<((PathBuf, proc_macro2::Span), String)>,
    existing_resolvers: &mut BTreeSet<(String, String)>,
) -> Result<ExternalReconciliation, BuildError> {
    let entry = syn::parse_file(entry_source).map_err(|source| BuildError::ResolverSource {
        path: entry_path.to_owned(),
        source,
    })?;
    let desired = field_resolvers
        .iter()
        .map(|resolver| (resolver.coordinate(), resolver))
        .collect::<BTreeMap<_, _>>();
    let mut fields = BTreeMap::new();
    let mut paths = BTreeSet::new();
    let mut writes = Vec::new();

    reconcile_external_children(
        root,
        entry_path,
        &entry,
        &desired,
        stored_fields,
        stale_errors,
        existing_resolvers,
        &mut fields,
        &mut paths,
        &mut writes,
    )?;

    Ok(ExternalReconciliation {
        fields,
        paths,
        writes,
    })
}

#[allow(clippy::too_many_arguments)]
fn reconcile_external_children(
    root: &Path,
    parent_path: &Path,
    parent: &syn::File,
    desired: &BTreeMap<(String, String), &FieldResolver>,
    stored_fields: &BTreeMap<(String, String), (String, String)>,
    stale_errors: &mut Vec<((PathBuf, proc_macro2::Span), String)>,
    existing_resolvers: &mut BTreeSet<(String, String)>,
    fields: &mut BTreeMap<(String, String), PathBuf>,
    paths: &mut BTreeSet<PathBuf>,
    writes: &mut Vec<PlannedWrite>,
) -> Result<(), BuildError> {
    let module_directory = if parent_path.ends_with("mod.rs") {
        parent_path.parent().unwrap_or(Path::new("")).to_owned()
    } else {
        parent_path.with_extension("")
    };
    reconcile_external_children_in(
        root,
        parent_path,
        &parent.items,
        &module_directory,
        desired,
        stored_fields,
        stale_errors,
        existing_resolvers,
        fields,
        paths,
        writes,
    )
}

#[allow(clippy::too_many_arguments)]
fn reconcile_external_children_in(
    root: &Path,
    source_path: &Path,
    items: &[Item],
    module_directory: &Path,
    desired: &BTreeMap<(String, String), &FieldResolver>,
    stored_fields: &BTreeMap<(String, String), (String, String)>,
    stale_errors: &mut Vec<((PathBuf, proc_macro2::Span), String)>,
    existing_resolvers: &mut BTreeSet<(String, String)>,
    fields: &mut BTreeMap<(String, String), PathBuf>,
    paths: &mut BTreeSet<PathBuf>,
    writes: &mut Vec<PlannedWrite>,
) -> Result<(), BuildError> {
    if let Some(item) = items.iter().find_map(|item| match item {
        Item::Macro(item) if item.ident.is_none() => Some(item),
        _ => None,
    }) {
        let path = &item.mac.path;
        return Err(BuildError::ResolverSource {
            path: source_path.to_owned(),
            source: syn::Error::new_spanned(
                item,
                format!(
                    "Resolver module discovery does not support {}!",
                    quote!(#path)
                ),
            ),
        });
    }
    for module in items.iter().filter_map(|item| match item {
        Item::Mod(module) => Some(module),
        _ => None,
    }) {
        if is_cfg_test_module(module) {
            continue;
        }
        let unsupported_attribute = module.attrs.iter().find_map(|attribute| {
            if attribute.path().is_ident("path") {
                Some("path")
            } else if attribute.path().is_ident("cfg") {
                Some("cfg")
            } else if attribute.path().is_ident("cfg_attr") {
                Some("cfg_attr")
            } else {
                None
            }
        });
        if let Some(attribute) = unsupported_attribute {
            return Err(BuildError::ResolverSource {
                path: source_path.to_owned(),
                source: syn::Error::new_spanned(
                    module,
                    format!("Resolver modules with #[{attribute}] are not supported"),
                ),
            });
        }
        let module_name = module.ident.unraw().to_string();
        if let Some((_, inline_items)) = &module.content {
            reconcile_external_children_in(
                root,
                source_path,
                inline_items,
                &module_directory.join(module_name),
                desired,
                stored_fields,
                stale_errors,
                existing_resolvers,
                fields,
                paths,
                writes,
            )?;
            continue;
        }
        let file_path = module_directory.join(format!("{module_name}.rs"));
        let mod_path = module_directory.join(&module_name).join("mod.rs");
        let path = match (source_exists(&file_path)?, source_exists(&mod_path)?) {
            (true, false) => file_path,
            (false, true) => mod_path,
            (true, true) => {
                return Err(BuildError::ResolverSource {
                    path: source_path.to_owned(),
                    source: syn::Error::new_spanned(
                        module,
                        format!(
                            "Resolver module is ambiguous; both {} and {} exist",
                            file_path.display(),
                            mod_path.display()
                        ),
                    ),
                });
            }
            (false, false) => {
                return Err(BuildError::ResolverSource {
                    path: source_path.to_owned(),
                    source: syn::Error::new_spanned(
                        module,
                        format!(
                            "Resolver module source does not exist; expected {} or {}",
                            file_path.display(),
                            mod_path.display()
                        ),
                    ),
                });
            }
        };
        let source = read_existing(root, &path)?.ok_or_else(|| BuildError::Io {
            path: path.clone(),
            source: std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Resolver module source does not exist",
            ),
        })?;
        let ast = syn::parse_file(&source).map_err(|source| BuildError::ResolverSource {
            path: path.clone(),
            source,
        })?;
        let source_offset = if source.starts_with('\u{feff}') { 3 } else { 0 }
            + ast.shebang.as_ref().map_or(0, String::len);
        let mut edits = Vec::new();
        let mut anchor = None;
        for implementation in ast.items.iter().filter_map(|item| match item {
            Item::Impl(item) => Some(item),
            _ => None,
        }) {
            let Some(coordinate) = field_resolver_coordinate(implementation) else {
                continue;
            };
            existing_resolvers.insert(coordinate.clone());
            let Some(resolver) = desired.get(&coordinate) else {
                anchor.get_or_insert(implementation);
                reconcile_stale_field_resolver(
                    implementation,
                    &coordinate,
                    None,
                    stored_fields,
                    &path,
                    stale_errors,
                    &source,
                    source_offset,
                    &mut edits,
                )
                .map_err(|source| BuildError::ResolverSource {
                    path: path.clone(),
                    source,
                })?;
                continue;
            };
            if resolver.subscription != field_resolver_is_subscription(implementation) {
                anchor.get_or_insert(implementation);
                reconcile_stale_field_resolver(
                    implementation,
                    &coordinate,
                    Some(resolver.subscription),
                    stored_fields,
                    &path,
                    stale_errors,
                    &source,
                    source_offset,
                    &mut edits,
                )
                .map_err(|source| BuildError::ResolverSource {
                    path: path.clone(),
                    source,
                })?;
                continue;
            }
            if let Some(first_path) = fields.get(&coordinate) {
                return Err(BuildError::ResolverSource {
                    path: path.clone(),
                    source: syn::Error::new_spanned(
                        implementation,
                        format!(
                            "Duplicate field resolver implementations are ambiguous; found in {} and {}",
                            first_path.display(),
                            path.display()
                        ),
                    ),
                });
            }
            fields.insert(coordinate, path.clone());
            anchor.get_or_insert(implementation);
            reconcile_field_resolver(
                implementation,
                resolver,
                &RenderScope::from_items(&ast.items),
                &mut edits,
                false,
            )
            .map_err(|source| BuildError::ResolverSource {
                path: path.clone(),
                source,
            })?;
        }
        let inline_anchor = reconcile_inline_modules(
            &ast.items,
            desired,
            stored_fields,
            stale_errors,
            existing_resolvers,
            fields,
            &path,
            &source,
            source_offset,
            &mut edits,
        )
        .map_err(|source| BuildError::ResolverSource {
            path: path.clone(),
            source,
        })?;
        anchor = anchor.or(inline_anchor);
        let updated = match anchor {
            Some(anchor) => {
                apply_edits(&source, source_offset, anchor.span(), edits).map_err(|source| {
                    BuildError::ResolverSource {
                        path: path.clone(),
                        source,
                    }
                })?
            }
            None => source.clone(),
        };
        syn::parse_file(&updated).map_err(|source| BuildError::ResolverSource {
            path: path.clone(),
            source,
        })?;
        reconcile_external_children(
            root,
            &path,
            &ast,
            desired,
            stored_fields,
            stale_errors,
            existing_resolvers,
            fields,
            paths,
            writes,
        )?;
        paths.insert(path.clone());
        if updated != source {
            writes.push(PlannedWrite {
                path,
                original: Some(source),
                updated: Some(updated),
                permissions: None,
            });
        }
    }
    Ok(())
}

fn source_exists(path: &Path) -> Result<bool, BuildError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(BuildError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

fn is_cfg_test_module(module: &syn::ItemMod) -> bool {
    module.attrs.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute
                .parse_args::<syn::Ident>()
                .is_ok_and(|condition| condition == "test")
    })
}

/// Reads a resolver source below `root` without following symbolic links.
///
/// `root` and every directory between it and `path` must be real directories,
/// so a symbolic link in any ancestor cannot redirect synchronization outside
/// the project.
fn read_existing(root: &Path, path: &Path) -> Result<Option<String>, BuildError> {
    let read = || -> std::io::Result<Option<String>> {
        check_source_directories(root, path)?;
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
            Ok(metadata) if !metadata.file_type().is_file() => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Resolver destination must be a regular file, not a symbolic link",
            )),
            Ok(_) => fs::read_to_string(path).map(Some),
        }
    };
    read().map_err(|source| BuildError::Io {
        path: path.to_owned(),
        source,
    })
}

fn check_source_directories(root: &Path, path: &Path) -> std::io::Result<()> {
    let relative = path
        .parent()
        .and_then(|parent| parent.strip_prefix(root).ok())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Resolver source must be inside the resolver source directory",
            )
        })?;
    let mut directory = root.to_owned();
    let mut components = relative.components();
    loop {
        if !fs::symlink_metadata(&directory)?.file_type().is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "Resolver parent must be a directory, not a symbolic link: {}",
                    directory.display()
                ),
            ));
        }
        match components.next() {
            None => return Ok(()),
            Some(std::path::Component::Normal(name)) => directory.push(name),
            Some(_) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "Resolver source path must not contain special components",
                ));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn update_existing(
    path: &Path,
    source: &str,
    root_objects: &[syn::Ident],
    root_resolvers: &[syn::Ident],
    object_plans: &[ObjectStructPlan],
    reexported_structs: &BTreeMap<String, StructTarget>,
    field_resolvers: &[FieldResolver],
    stored_fields: &BTreeMap<(String, String), (String, String)>,
    existing_resolvers: &BTreeSet<(String, String)>,
    external_fields: &BTreeMap<(String, String), PathBuf>,
    reserved_names: &BTreeSet<String>,
    stale_errors: &mut Vec<((PathBuf, proc_macro2::Span), String)>,
) -> syn::Result<String> {
    let ast = syn::parse_file(source)?;
    // parse_file removes these prefixes before assigning token byte ranges.
    let source_offset = if source.starts_with('\u{feff}') { 3 } else { 0 }
        + ast.shebang.as_ref().map_or(0, String::len);
    let implementation = query_resolver_implementation(&ast, &root_objects[0], &root_resolvers[0])?;
    let mut root_implementations = vec![Some(implementation)];
    for resolver in &root_resolvers[1..] {
        root_implementations.push(optional_root_resolver_implementation(
            &ast,
            resolver,
            "Multiple root resolver implementations are ambiguous",
        )?);
    }
    let query_generics = &implementation.generics;
    let query_context = resolver_context(implementation)?;
    let query_context_generics = context_generics(query_generics, query_context);
    let mut scope = RenderScope::from_items(&ast.items);
    scope.names.extend(
        object_plans
            .iter()
            .map(|plan| &plan.ident)
            .chain(root_objects)
            .map(|name| name.unraw().to_string()),
    );
    scope.names.extend(reserved_names.iter().cloned());
    let mut edits = Vec::new();
    let desired_root_resolvers = root_resolvers
        .iter()
        .map(|resolver| resolver.unraw().to_string())
        .collect::<BTreeSet<_>>();
    for stale in ast.items.iter().filter_map(|item| match item {
        Item::Impl(implementation)
            if root_resolver_trait(implementation).is_some_and(|resolver| {
                !desired_root_resolvers.contains(&resolver.unraw().to_string())
            }) =>
        {
            Some(implementation)
        }
        _ => None,
    }) {
        if !generated_root_resolver_marker(stale, source, source_offset) {
            return Err(syn::Error::new_spanned(
                stale,
                "Cannot remove an application-written root resolver marker automatically",
            ));
        }
        edits.push(Edit {
            range: stale.span().byte_range(),
            replacement: String::new(),
        });
    }
    for (index, implementation) in root_implementations.iter().enumerate() {
        let Some(implementation) = implementation else {
            continue;
        };
        resolver_context(implementation)?;
        if !implementation.items.is_empty() {
            let message = if index == 0 {
                "Expected an empty query root resolver marker; grouped resolver methods are not supported"
            } else {
                "Expected an empty root resolver marker; grouped resolver methods are not supported"
            };
            return Err(syn::Error::new_spanned(&implementation.items[0], message));
        }
        scope
            .with_generics(&implementation.generics)
            .repair_bounds(&implementation.generics, &mut edits);
    }
    let mut field_resolvers = field_resolvers.to_vec();
    for ((object, _), implementation) in root_objects
        .iter()
        .zip(root_resolvers)
        .zip(&root_implementations)
    {
        let Some(implementation) = implementation else {
            continue;
        };
        for field_resolver in &mut field_resolvers {
            if field_resolver.object.unraw() == object.unraw() {
                field_resolver.receiver = implementation.self_ty.as_ref().clone();
            }
        }
    }
    let desired_fields = field_resolvers
        .iter()
        .map(|resolver| (resolver.coordinate(), resolver))
        .collect::<BTreeMap<_, _>>();
    let mut relocated_fields = external_fields.clone();
    let _ = reconcile_inline_modules(
        &ast.items,
        &desired_fields,
        stored_fields,
        stale_errors,
        &mut BTreeSet::new(),
        &mut relocated_fields,
        path,
        source,
        source_offset,
        &mut edits,
    )?;
    let local_field_resolvers = field_resolvers
        .iter()
        .filter(|resolver| !relocated_fields.contains_key(&resolver.coordinate()))
        .cloned()
        .collect::<Vec<_>>();
    for implementation in ast.items.iter().filter_map(|item| match item {
        Item::Impl(item) => Some(item),
        _ => None,
    }) {
        if let Some(first_path) = field_resolver_coordinate(implementation)
            .and_then(|coordinate| relocated_fields.get(&coordinate))
        {
            return Err(syn::Error::new_spanned(
                implementation,
                format!(
                    "Duplicate field resolver implementations are ambiguous; found in {} and {}",
                    first_path.display(),
                    path.display()
                ),
            ));
        }
    }
    let desired_fields = reconcile_field_resolvers(
        &ast,
        &local_field_resolvers,
        stored_fields,
        path,
        stale_errors,
        &scope,
        source,
        source_offset,
        &mut edits,
    )?;

    let local_type_names = ast
        .items
        .iter()
        .filter_map(item_type_name)
        .collect::<BTreeSet<_>>();
    let stored_aliases = collect_stored_aliases(&ast.items);
    let object_plan_by_name = object_plans
        .iter()
        .map(|plan| (plan.mapped_name.as_str(), plan))
        .collect::<BTreeMap<_, _>>();
    let mut reconciled_objects = BTreeSet::new();
    for item in &ast.items {
        match item {
            Item::Struct(item_struct) => {
                let name = item_struct.ident.unraw().to_string();
                if let Some(plan) = object_plan_by_name.get(name.as_str()) {
                    reconcile_object_struct(
                        item_struct,
                        plan,
                        &scope,
                        &local_type_names,
                        &stored_aliases,
                        existing_resolvers,
                        true,
                        source,
                        source_offset,
                        &mut edits,
                    )?;
                    reconciled_objects.insert(name);
                }
            }
            other => {
                if let Some(name) = item_type_name(other)
                    && let Some(plan) = object_plan_by_name.get(name.as_str())
                {
                    return Err(syn::Error::new_spanned(
                        other,
                        format!(
                            "Parent type {} must be declared as a struct",
                            plan.graphql_name
                        ),
                    ));
                }
            }
        }
    }
    for (name, target) in reexported_structs {
        if target.file_path == path && !target.inline_path.is_empty() {
            let plan = object_plan_by_name[name.as_str()];
            reconcile_inline_struct(
                &ast.items,
                &target.inline_path,
                plan,
                existing_resolvers,
                source,
                source_offset,
                &mut edits,
            )?;
            reconciled_objects.insert(name.clone());
        } else if target.file_path != path {
            reconciled_objects.insert(name.clone());
        }
    }

    let defined_types = ast
        .items
        .iter()
        .filter_map(item_type_name)
        .collect::<std::collections::BTreeSet<_>>();
    let root_declarations = root_objects
        .iter()
        .zip(&root_implementations)
        .filter(|(_, implementation)| implementation.is_none())
        .map(|(object, _)| object)
        .filter(|object| !defined_types.contains(&object.unraw().to_string()))
        .map(|object| format!("#[allow(non_camel_case_types)]\npub struct {object};"));
    let object_declarations = object_plans
        .iter()
        .filter(|plan| !reconciled_objects.contains(&plan.mapped_name))
        .map(|plan| render_object_struct(plan, &scope));
    let mut additions = root_declarations
        .chain(object_declarations)
        .collect::<Vec<_>>();
    for ((object, resolver), root_implementation) in root_objects
        .iter()
        .zip(root_resolvers)
        .zip(&root_implementations)
    {
        if root_implementation.is_some() {
            continue;
        }
        let (impl_generics, _, where_clause) = query_context_generics.split_for_impl();
        let root_implementation = quote! {
            #[allow(non_snake_case)]
            impl #impl_generics crate::generated::resolvers::#resolver<#query_context>
                for self::#object #where_clause
            {}
        };
        additions.push(root_implementation.to_string());
    }
    for resolver in desired_fields.into_values() {
        let root_index = root_objects
            .iter()
            .position(|object| object.unraw() == resolver.object.unraw());
        let (generics, context) = match root_index {
            Some(index) => match root_implementations[index] {
                Some(root_implementation) => (
                    &root_implementation.generics,
                    resolver_context(root_implementation)?,
                ),
                None => (&query_context_generics, query_context),
            },
            None => (&implementation.generics, resolver_context(implementation)?),
        };
        additions.push(render_field_resolver(resolver, generics, context, &scope));
    }
    let additions = additions.join("\n\n");
    if !additions.is_empty() {
        edits.push(Edit {
            range: source.len() - source_offset..source.len() - source_offset,
            replacement: format!("\n{additions}\n"),
        });
    }

    apply_edits(source, source_offset, implementation.span(), edits)
}

#[allow(clippy::too_many_arguments)]
fn reconcile_inline_modules<'a>(
    items: &'a [Item],
    desired_fields: &BTreeMap<(String, String), &FieldResolver>,
    stored_fields: &BTreeMap<(String, String), (String, String)>,
    stale_errors: &mut Vec<((PathBuf, proc_macro2::Span), String)>,
    existing_resolvers: &mut BTreeSet<(String, String)>,
    relocated_fields: &mut BTreeMap<(String, String), PathBuf>,
    source_path: &Path,
    source: &str,
    source_offset: usize,
    edits: &mut Vec<Edit>,
) -> syn::Result<Option<&'a syn::ItemImpl>> {
    let mut anchor = None;
    for inline_items in items.iter().filter_map(|item| match item {
        Item::Mod(module) if !is_cfg_test_module(module) => {
            module.content.as_ref().map(|(_, items)| items)
        }
        _ => None,
    }) {
        for implementation in inline_items.iter().filter_map(|item| match item {
            Item::Impl(item) => Some(item),
            _ => None,
        }) {
            let Some(coordinate) = field_resolver_coordinate(implementation) else {
                continue;
            };
            existing_resolvers.insert(coordinate.clone());
            let Some(resolver) = desired_fields.get(&coordinate) else {
                anchor.get_or_insert(implementation);
                reconcile_stale_field_resolver(
                    implementation,
                    &coordinate,
                    None,
                    stored_fields,
                    source_path,
                    stale_errors,
                    source,
                    source_offset,
                    edits,
                )?;
                continue;
            };
            if resolver.subscription != field_resolver_is_subscription(implementation) {
                anchor.get_or_insert(implementation);
                reconcile_stale_field_resolver(
                    implementation,
                    &coordinate,
                    Some(resolver.subscription),
                    stored_fields,
                    source_path,
                    stale_errors,
                    source,
                    source_offset,
                    edits,
                )?;
                continue;
            }
            if let Some(first_path) = relocated_fields.get(&coordinate) {
                return Err(syn::Error::new_spanned(
                    implementation,
                    format!(
                        "Duplicate field resolver implementations are ambiguous; found in {} and {}",
                        first_path.display(),
                        source_path.display()
                    ),
                ));
            }
            relocated_fields.insert(coordinate, source_path.to_owned());
            anchor.get_or_insert(implementation);
            reconcile_field_resolver(
                implementation,
                resolver,
                &RenderScope::from_items(inline_items),
                edits,
                false,
            )?;
        }
        if let Some(nested_anchor) = reconcile_inline_modules(
            inline_items,
            desired_fields,
            stored_fields,
            stale_errors,
            existing_resolvers,
            relocated_fields,
            source_path,
            source,
            source_offset,
            edits,
        )? {
            anchor.get_or_insert(nested_anchor);
        }
    }
    Ok(anchor)
}

fn query_resolver_implementation<'a>(
    ast: &'a syn::File,
    object: &syn::Ident,
    resolver: &syn::Ident,
) -> syn::Result<&'a syn::ItemImpl> {
    optional_root_resolver_implementation(
        ast,
        resolver,
        "Multiple query resolver implementations are ambiguous",
    )?
    .ok_or_else(|| syn::Error::new(
        object.span(),
        "Expected one explicit crate::generated::resolvers implementation for the query root; aliases are not resolved",
    ))
}

fn optional_root_resolver_implementation<'a>(
    ast: &'a syn::File,
    resolver: &syn::Ident,
    duplicate_message: &str,
) -> syn::Result<Option<&'a syn::ItemImpl>> {
    let mut implementations = ast
        .items
        .iter()
        .filter_map(|item| matching_query_resolver(item, resolver));
    let Some(implementation) = implementations.next() else {
        return Ok(None);
    };
    if implementations.next().is_some() {
        return Err(syn::Error::new_spanned(implementation, duplicate_message));
    }
    Ok(Some(implementation))
}

fn root_resolver_trait(implementation: &syn::ItemImpl) -> Option<&syn::Ident> {
    let (_, path, _) = implementation.trait_.as_ref()?;
    let segments = path.segments.iter().collect::<Vec<_>>();
    let [crate_name, generated, resolvers, resolver] = segments.as_slice() else {
        return None;
    };
    ([
        crate_name.ident.unraw().to_string(),
        generated.ident.unraw().to_string(),
        resolvers.ident.unraw().to_string(),
    ] == ["crate", "generated", "resolvers"]
        && resolver.ident.unraw().to_string().ends_with("Resolver"))
    .then_some(&resolver.ident)
}

fn generated_root_resolver_marker(
    implementation: &syn::ItemImpl,
    source: &str,
    source_offset: usize,
) -> bool {
    let Some(resolver) = root_resolver_trait(implementation) else {
        return false;
    };
    let name = resolver.unraw().to_string();
    let Some(object) = name.strip_suffix("Resolver") else {
        return false;
    };
    let object = syn::parse_str::<syn::Ident>(object)
        .ok()
        .filter(|_| object != "gen")
        .unwrap_or_else(|| format_ident!("r#{}", object));
    let unqualified: syn::ItemImpl = syn::parse_quote! {
        #[allow(non_snake_case)]
        impl<C: Sync> crate::generated::resolvers::#resolver<C> for self::#object {}
    };
    let qualified: syn::ItemImpl = syn::parse_quote! {
        #[allow(non_snake_case)]
        impl<C: ::core::marker::Sync> crate::generated::resolvers::#resolver<C>
            for self::#object
        {}
    };
    let tokens = quote!(#implementation).to_string();
    let generated = [unqualified, qualified]
        .iter()
        .any(|expected| quote!(#expected).to_string() == tokens);
    let range = implementation.span().byte_range();
    let source_range = range.start + source_offset..range.end + source_offset;
    generated
        && source.get(source_range).is_some_and(|implementation| {
            !implementation.contains("//") && !implementation.contains("/*")
        })
}

fn matching_query_resolver<'a>(item: &'a Item, resolver: &syn::Ident) -> Option<&'a syn::ItemImpl> {
    let Item::Impl(item) = item else { return None };
    let (_, trait_path, _) = item.trait_.as_ref()?;
    let expected = [
        "crate".to_owned(),
        "generated".to_owned(),
        "resolvers".to_owned(),
        resolver.to_string(),
    ];
    trait_path
        .segments
        .iter()
        .map(|segment| segment.ident.unraw().to_string())
        .eq(expected)
        .then_some(item)
}

fn resolver_context(implementation: &syn::ItemImpl) -> syn::Result<&Type> {
    implementation
        .trait_
        .as_ref()
        .and_then(|(_, path, _)| path.segments.last())
        .and_then(|segment| match &segment.arguments {
            syn::PathArguments::AngleBracketed(arguments) if arguments.args.len() == 1 => {
                arguments.args.first()
            }
            _ => None,
        })
        .and_then(|argument| match argument {
            syn::GenericArgument::Type(ty) => Some(ty),
            _ => None,
        })
        .ok_or_else(|| {
            syn::Error::new_spanned(implementation, "Expected one resolver Context type")
        })
}

fn context_generics(generics: &syn::Generics, context: &Type) -> syn::Generics {
    let names = generics
        .params
        .iter()
        .map(|parameter| match parameter {
            syn::GenericParam::Lifetime(parameter) => parameter.lifetime.ident.to_string(),
            syn::GenericParam::Type(parameter) => parameter.ident.to_string(),
            syn::GenericParam::Const(parameter) => parameter.ident.to_string(),
        })
        .collect::<BTreeSet<_>>();
    let retained = generic_references(&names, |visitor| visitor.visit_type(context));
    let mut filtered = generics.clone();
    filtered.params = filtered
        .params
        .into_iter()
        .filter(|parameter| {
            let name = match parameter {
                syn::GenericParam::Lifetime(parameter) => parameter.lifetime.ident.to_string(),
                syn::GenericParam::Type(parameter) => parameter.ident.to_string(),
                syn::GenericParam::Const(parameter) => parameter.ident.to_string(),
            };
            retained.contains(&name)
        })
        .collect();
    for parameter in &mut filtered.params {
        match parameter {
            syn::GenericParam::Lifetime(parameter) => {
                parameter.bounds = parameter
                    .bounds
                    .clone()
                    .into_iter()
                    .filter(|bound| {
                        generic_references(&names, |visitor| {
                            visitor.visit_lifetime(bound);
                        })
                        .is_subset(&retained)
                    })
                    .collect()
            }
            syn::GenericParam::Type(parameter) => {
                parameter.bounds = parameter
                    .bounds
                    .clone()
                    .into_iter()
                    .filter(|bound| {
                        generic_references(&names, |visitor| {
                            visitor.visit_type_param_bound(bound);
                        })
                        .is_subset(&retained)
                    })
                    .collect()
            }
            syn::GenericParam::Const(_) => {}
        }
    }
    if let Some(where_clause) = &mut filtered.where_clause {
        where_clause.predicates = where_clause
            .predicates
            .clone()
            .into_iter()
            .filter(|predicate| {
                generic_references(&names, |visitor| {
                    visitor.visit_where_predicate(predicate);
                })
                .is_subset(&retained)
            })
            .collect();
        if where_clause.predicates.is_empty() {
            filtered.where_clause = None;
        }
    }
    filtered
}

fn generic_references(
    names: &BTreeSet<String>,
    visit: impl FnOnce(&mut GenericReferences<'_>),
) -> BTreeSet<String> {
    let mut references = GenericReferences {
        names,
        references: BTreeSet::new(),
    };
    visit(&mut references);
    references.references
}

struct GenericReferences<'a> {
    names: &'a BTreeSet<String>,
    references: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for GenericReferences<'_> {
    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if path.qself.is_none()
            && let Some(segment) = path.path.segments.first()
            && self.names.contains(&segment.ident.to_string())
        {
            self.references.insert(segment.ident.to_string());
        }
        syn::visit::visit_expr_path(self, path);
    }

    fn visit_lifetime(&mut self, lifetime: &'ast syn::Lifetime) {
        let name = lifetime.ident.to_string();
        if self.names.contains(&name) {
            self.references.insert(name);
        }
    }

    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        if path.qself.is_none()
            && let Some(segment) = path.path.segments.first()
            && self.names.contains(&segment.ident.to_string())
        {
            self.references.insert(segment.ident.to_string());
        }
        syn::visit::visit_type_path(self, path);
    }
}

#[allow(clippy::too_many_arguments)]
fn reconcile_field_resolvers<'a>(
    ast: &syn::File,
    field_resolvers: &'a [FieldResolver],
    stored_fields: &BTreeMap<(String, String), (String, String)>,
    source_path: &Path,
    stale_errors: &mut Vec<((PathBuf, proc_macro2::Span), String)>,
    scope: &RenderScope,
    source: &str,
    source_offset: usize,
    edits: &mut Vec<Edit>,
) -> syn::Result<BTreeMap<(String, String), &'a FieldResolver>> {
    let mut desired_fields = field_resolvers
        .iter()
        .map(|resolver| (resolver.coordinate(), resolver))
        .collect::<BTreeMap<_, _>>();
    let mut seen_fields = std::collections::BTreeSet::new();
    for item in ast.items.iter().filter_map(|item| match item {
        Item::Impl(item) => Some(item),
        _ => None,
    }) {
        let Some(coordinate) = field_resolver_coordinate(item) else {
            continue;
        };
        if !seen_fields.insert(coordinate.clone()) {
            return Err(syn::Error::new_spanned(
                item,
                "Duplicate field resolver implementations are ambiguous",
            ));
        }
        if let Some(resolver) = desired_fields.get(&coordinate)
            && resolver.subscription != field_resolver_is_subscription(item)
        {
            reconcile_stale_field_resolver(
                item,
                &coordinate,
                Some(resolver.subscription),
                stored_fields,
                source_path,
                stale_errors,
                source,
                source_offset,
                edits,
            )?;
            continue;
        }
        if let Some(resolver) = desired_fields.remove(&coordinate) {
            reconcile_field_resolver(item, resolver, scope, edits, true)?;
        } else {
            reconcile_stale_field_resolver(
                item,
                &coordinate,
                None,
                stored_fields,
                source_path,
                stale_errors,
                source,
                source_offset,
                edits,
            )?;
        }
    }
    Ok(desired_fields)
}

#[allow(clippy::too_many_arguments)]
fn reconcile_stale_field_resolver(
    implementation: &syn::ItemImpl,
    coordinate: &(String, String),
    required_subscription: Option<bool>,
    stored_fields: &BTreeMap<(String, String), (String, String)>,
    source_path: &Path,
    stale_errors: &mut Vec<((PathBuf, proc_macro2::Span), String)>,
    source: &str,
    source_offset: usize,
    edits: &mut Vec<Edit>,
) -> syn::Result<()> {
    let (_, resolve) = field_resolver_items(implementation)?;
    validate_resolve(resolve)?;
    let semantic_stub = matches!(
        resolve.block.stmts.as_slice(),
        [syn::Stmt::Expr(syn::Expr::Macro(expression), None)]
            if expression.attrs.is_empty()
                && expression.mac.path.leading_colon.is_some()
                && expression.mac.path.segments.iter().map(|segment| segment.ident.unraw().to_string()).eq(["core", "unimplemented"].map(str::to_owned))
                && expression.mac.tokens.is_empty()
    );
    let range = implementation.span().byte_range();
    let source_range = range.start + source_offset..range.end + source_offset;
    let has_comments = source.get(source_range).is_none_or(|implementation| {
        implementation.contains("//") || implementation.contains("/*")
    });
    let generated_stub = semantic_stub
        && implementation.attrs.is_empty()
        && resolve.attrs.is_empty()
        && !has_comments;
    if !generated_stub {
        let message = if let Some(subscription) = required_subscription {
            let current = if field_resolver_is_subscription(implementation) {
                "Subscriber"
            } else {
                "Resolver"
            };
            let desired = if subscription {
                "Subscriber"
            } else {
                "Resolver"
            };
            format!(
                "Cannot change application-written resolver {}.{} from {current} to {desired} automatically",
                coordinate.0, coordinate.1
            )
        } else if let Some((graphql_object, struct_field)) = stored_fields.get(coordinate) {
            format!(
                "Cannot remove application-written resolver {}.{} automatically; it is replaced by stored field {} on struct {}",
                graphql_object, struct_field, struct_field, graphql_object
            )
        } else {
            format!(
                "Cannot remove application-written resolver {}.{} automatically",
                coordinate.0, coordinate.1
            )
        };
        stale_errors.push(((source_path.to_owned(), resolve.span()), message));
        return Ok(());
    }
    edits.push(Edit {
        range: implementation.span().byte_range(),
        replacement: String::new(),
    });
    Ok(())
}

fn reconcile_field_resolver(
    implementation: &syn::ItemImpl,
    resolver: &FieldResolver,
    scope: &RenderScope,
    edits: &mut Vec<Edit>,
    update_receiver: bool,
) -> syn::Result<()> {
    let scope = scope.with_generics(&implementation.generics);
    scope.repair_bounds(&implementation.generics, edits);
    if let Some((_, path, _)) = &implementation.trait_ {
        scope.repair_path(path, edits);
    }
    if update_receiver {
        let current_receiver = &implementation.self_ty;
        let desired_receiver =
            receiver_with_existing_arguments(&resolver.receiver, current_receiver)?;
        if !equivalent_output_type(current_receiver, &desired_receiver) {
            edits.push(Edit {
                range: implementation.self_ty.span().byte_range(),
                replacement: quote!(#desired_receiver).to_string(),
            });
        }
    }
    let (output, resolve) = field_resolver_items(implementation)?;
    validate_resolve(resolve)?;
    reject_removed_argument_uses(resolve, resolver)?;
    if !equivalent_output_type(&output.ty, &resolver.output) {
        let replacement = &resolver.output;
        edits.push(Edit {
            range: output.ty.span().byte_range(),
            replacement: scope.render_type(replacement),
        });
    } else {
        scope.repair_type(&output.ty, edits);
    }
    if let syn::ReturnType::Type(_, output) = &resolve.sig.output {
        scope.repair_type(output, edits);
    }
    Ok(())
}

fn reject_removed_argument_uses(
    resolve: &syn::ImplItemFn,
    resolver: &FieldResolver,
) -> syn::Result<()> {
    let binding = resolve
        .sig
        .inputs
        .iter()
        .nth(2)
        .and_then(|argument| match argument {
            syn::FnArg::Typed(argument) => match argument.pat.as_ref() {
                syn::Pat::Ident(binding) => Some(&binding.ident),
                _ => None,
            },
            _ => None,
        });
    let Some(binding) = binding else {
        return Ok(());
    };
    let mut visitor = RemovedArgumentUse {
        binding,
        arguments: &resolver.arguments,
        removed: None,
    };
    visitor.visit_block(&resolve.block);
    let Some((argument, span)) = visitor.removed else {
        return Ok(());
    };
    let (object, field) = resolver.coordinate();
    Err(syn::Error::new(
        span,
        format!("Cannot preserve resolver {object}.{field}; argument {argument} is not in the SDL"),
    ))
}

struct RemovedArgumentUse<'a> {
    binding: &'a syn::Ident,
    arguments: &'a BTreeSet<String>,
    removed: Option<(String, proc_macro2::Span)>,
}

impl<'ast> Visit<'ast> for RemovedArgumentUse<'_> {
    fn visit_expr_field(&mut self, expression: &'ast syn::ExprField) {
        if self.removed.is_none()
            && matches!(expression.base.as_ref(), syn::Expr::Path(path) if path.qself.is_none() && path.path.is_ident(self.binding))
            && let syn::Member::Named(member) = &expression.member
            && !self.arguments.contains(&member.unraw().to_string())
        {
            self.removed = Some((member.unraw().to_string(), member.span()));
            return;
        }
        syn::visit::visit_expr_field(self, expression);
    }
}

fn receiver_with_existing_arguments(desired: &Type, current: &Type) -> syn::Result<Type> {
    let (Type::Path(desired_path), Type::Path(current_path)) = (desired, current) else {
        return Ok(desired.clone());
    };
    let mut desired_path = desired_path.clone();
    let desired_arguments = &desired_path
        .path
        .segments
        .last()
        .expect("Rust type paths have at least one segment")
        .arguments;
    let current_arguments = &current_path
        .path
        .segments
        .last()
        .expect("Rust type paths have at least one segment")
        .arguments;
    if !compatible_generic_arguments(desired_arguments, current_arguments) {
        return Err(syn::Error::new_spanned(
            current,
            "Cannot preserve field resolver generic bindings for the query root type",
        ));
    }
    desired_path.path.segments.last_mut().unwrap().arguments = current_arguments.clone();
    Ok(Type::Path(desired_path))
}

fn compatible_generic_arguments(left: &PathArguments, right: &PathArguments) -> bool {
    match (left, right) {
        (PathArguments::None, PathArguments::None) => true,
        (PathArguments::AngleBracketed(left), PathArguments::AngleBracketed(right)) => {
            left.args.len() == right.args.len()
                && left.args.iter().zip(&right.args).all(|(left, right)| {
                    matches!(
                        (left, right),
                        (GenericArgument::Lifetime(_), GenericArgument::Lifetime(_))
                            | (GenericArgument::Type(_), GenericArgument::Type(_))
                            | (GenericArgument::Const(_), GenericArgument::Const(_))
                    )
                })
        }
        _ => false,
    }
}

fn field_resolver_items(
    implementation: &syn::ItemImpl,
) -> syn::Result<(&syn::ImplItemType, &syn::ImplItemFn)> {
    let mut outputs = implementation.items.iter().filter_map(|item| match item {
        syn::ImplItem::Type(item) if item.ident == "Output" => Some(item),
        _ => None,
    });
    let output = outputs.next().ok_or_else(|| {
        syn::Error::new_spanned(
            implementation,
            "Expected one Output type in a field resolver implementation",
        )
    })?;
    if outputs.next().is_some() {
        return Err(syn::Error::new_spanned(
            implementation,
            "Expected one Output type in a field resolver implementation",
        ));
    }
    let mut resolves = implementation.items.iter().filter_map(|item| match item {
        syn::ImplItem::Fn(item) if item.sig.ident == "resolve" => Some(item),
        _ => None,
    });
    let resolve = resolves.next().ok_or_else(|| {
        syn::Error::new_spanned(
            implementation,
            "Expected one resolve method in a field resolver implementation",
        )
    })?;
    if resolves.next().is_some() {
        return Err(syn::Error::new_spanned(
            implementation,
            "Expected one resolve method in a field resolver implementation",
        ));
    }
    if implementation.items.iter().any(|item| {
        !matches!(item, syn::ImplItem::Type(item) if item.ident == "Output")
            && !matches!(item, syn::ImplItem::Fn(item) if item.sig.ident == "resolve")
    }) {
        return Err(syn::Error::new_spanned(
            implementation,
            "Unexpected item in a field resolver implementation",
        ));
    }
    Ok((output, resolve))
}

fn validate_resolve(resolve: &syn::ImplItemFn) -> syn::Result<()> {
    let mut inputs = resolve.sig.inputs.iter();
    let receiver = matches!(
        inputs.next(),
        Some(syn::FnArg::Receiver(receiver))
            if receiver.reference.is_some() && receiver.mutability.is_none()
    );
    let context = matches!(
        inputs.next(),
        Some(syn::FnArg::Typed(context))
            if matches!(context.ty.as_ref(), Type::Reference(reference) if reference.mutability.is_none())
    );
    let args = matches!(inputs.next(), Some(syn::FnArg::Typed(_)));
    if !receiver || !context || !args || inputs.next().is_some() {
        return Err(syn::Error::new_spanned(
            &resolve.sig,
            "Expected resolve with self, Context, and Args parameters",
        ));
    }
    if matches!(resolve.sig.output, syn::ReturnType::Default) {
        return Err(syn::Error::new_spanned(
            &resolve.sig,
            "Expected resolve to declare its result type",
        ));
    }
    Ok(())
}

fn equivalent_output_type(left: &Type, right: &Type) -> bool {
    match (left, right) {
        (Type::Group(left), _) => equivalent_output_type(&left.elem, right),
        (_, Type::Group(right)) => equivalent_output_type(left, &right.elem),
        (Type::Paren(left), _) => equivalent_output_type(&left.elem, right),
        (_, Type::Paren(right)) => equivalent_output_type(left, &right.elem),
        (Type::Path(left), Type::Path(right)) if left.qself.is_none() && right.qself.is_none() => {
            let exact_path = left.path.segments.len() == right.path.segments.len()
                && left
                    .path
                    .segments
                    .iter()
                    .zip(&right.path.segments)
                    .all(|(left, right)| {
                        left.ident.unraw() == right.ident.unraw()
                            && equivalent_path_arguments(&left.arguments, &right.arguments)
                    });
            exact_path
                || builtin_path(&left.path) == builtin_path(&right.path)
                    && builtin_path(&left.path).is_some()
                    && equivalent_path_arguments(
                        &left.path.segments.last().unwrap().arguments,
                        &right.path.segments.last().unwrap().arguments,
                    )
        }
        _ => quote!(#left).to_string() == quote!(#right).to_string(),
    }
}

fn builtin_path(path: &syn::Path) -> Option<&'static str> {
    let segments = path
        .segments
        .iter()
        .map(|segment| segment.ident.unraw().to_string())
        .collect::<Vec<_>>();
    match segments
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["String"] | ["std", "string", "String"] => Some("String"),
        ["bool"] | ["core", "primitive", "bool"] => Some("bool"),
        ["i32"] | ["core", "primitive", "i32"] => Some("i32"),
        ["f64"] | ["core", "primitive", "f64"] => Some("f64"),
        ["Option"] | ["core", "option", "Option"] => Some("Option"),
        ["Vec"] | ["std", "vec", "Vec"] => Some("Vec"),
        ["Result"] | ["core", "result", "Result"] => Some("Result"),
        ["Sync"] | ["core", "marker", "Sync"] => Some("Sync"),
        _ => None,
    }
}

fn equivalent_path_arguments(left: &PathArguments, right: &PathArguments) -> bool {
    match (left, right) {
        (PathArguments::None, PathArguments::None) => true,
        (PathArguments::AngleBracketed(left), PathArguments::AngleBracketed(right)) => {
            left.args.len() == right.args.len()
                && left
                    .args
                    .iter()
                    .zip(&right.args)
                    .all(|(left, right)| match (left, right) {
                        (GenericArgument::Type(left), GenericArgument::Type(right)) => {
                            equivalent_output_type(left, right)
                        }
                        _ => quote!(#left).to_string() == quote!(#right).to_string(),
                    })
        }
        _ => false,
    }
}

fn apply_edits(
    source: &str,
    source_offset: usize,
    anchor: proc_macro2::Span,
    mut edits: Vec<Edit>,
) -> syn::Result<String> {
    edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start));
    let mut updated = source.to_owned();
    let mut next_start = source.len();
    for mut edit in edits {
        edit.range.start += source_offset;
        edit.range.end += source_offset;
        if edit.range.end > next_start || source.get(edit.range.clone()).is_none() {
            return Err(syn::Error::new(
                anchor,
                "Invalid or overlapping source edits",
            ));
        }
        next_start = edit.range.start;
        updated.replace_range(edit.range, &edit.replacement);
    }
    Ok(updated)
}

#[derive(Clone)]
struct FieldResolver {
    object: syn::Ident,
    field: syn::Ident,
    arguments: BTreeSet<String>,
    receiver: Type,
    output: Type,
    subscription: bool,
}

impl FieldResolver {
    fn coordinate(&self) -> (String, String) {
        (
            self.object.unraw().to_string(),
            self.field.unraw().to_string(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn field_resolver(
    schema: &Schema,
    object_name: &str,
    field_name: &str,
    arguments: BTreeSet<String>,
    ty: &GraphqlType,
    root_names: &[&str],
    relay_plan: &crate::relay::RelayPlan,
    subscription: bool,
) -> Result<FieldResolver, BuildError> {
    let output = resolver_output_type(schema, object_name, field_name, ty, root_names, relay_plan)
        .map_err(BuildError::Codegen)?;
    let object = rust_ident(object_name);
    Ok(FieldResolver {
        receiver: syn::parse_quote!(self::#object),
        object,
        field: rust_ident(field_name),
        arguments,
        output: syn::parse2(output).expect("generated resolver output types must parse"),
        subscription,
    })
}

fn resolver_output_type(
    schema: &Schema,
    object_name: &str,
    field_name: &str,
    ty: &GraphqlType,
    root_names: &[&str],
    relay_plan: &crate::relay::RelayPlan,
) -> Result<proc_macro2::TokenStream, codegen::CodegenError> {
    if codegen::composite_output_name(schema, ty).is_none() {
        return codegen::resolver_return_type(
            schema,
            object_name,
            field_name,
            ty,
            &quote! { crate::generated::types },
        );
    }
    match composite_resolver_output_type(schema, ty, root_names, relay_plan) {
        Some(output) => Ok(output),
        None => codegen::resolver_return_type(
            schema,
            object_name,
            field_name,
            ty,
            &quote! { crate::generated::types },
        ),
    }
}

fn composite_resolver_output_type(
    schema: &Schema,
    ty: &GraphqlType,
    root_names: &[&str],
    relay_plan: &crate::relay::RelayPlan,
) -> Option<proc_macro2::TokenStream> {
    match ty {
        GraphqlType::NonNullNamed(name) => {
            named_composite_resolver_output_type(schema, name, root_names, relay_plan)
        }
        GraphqlType::Named(name) => {
            let output =
                named_composite_resolver_output_type(schema, name, root_names, relay_plan)?;
            Some(quote! { ::core::option::Option<#output> })
        }
        GraphqlType::NonNullList(item) => {
            let item = composite_resolver_output_type(schema, item, root_names, relay_plan)?;
            Some(quote! { ::std::vec::Vec<#item> })
        }
        GraphqlType::List(item) => {
            let item = composite_resolver_output_type(schema, item, root_names, relay_plan)?;
            Some(quote! { ::core::option::Option<::std::vec::Vec<#item>> })
        }
    }
}

fn named_composite_resolver_output_type(
    schema: &Schema,
    name: &reed_compiler::Name,
    root_names: &[&str],
    relay_plan: &crate::relay::RelayPlan,
) -> Option<proc_macro2::TokenStream> {
    match schema.types.get(name)? {
        ExtendedType::Object(_) if !root_names.contains(&name.as_str()) => {
            if relay_plan.is_page_info(name.as_str()) {
                return Some(quote! { ::necrassrs::relay::PageInfo });
            }
            if let Some(edge) = relay_plan.edge(name.as_str()) {
                let node_ty = resolver_output_type(
                    schema,
                    name.as_str(),
                    "node",
                    &edge.node_ty,
                    root_names,
                    relay_plan,
                )
                .ok()?;
                return Some(quote! { ::necrassrs::relay::Edge<#node_ty> });
            }
            if let Some(conn) = relay_plan.connection(name.as_str()) {
                let node_ty = resolver_output_type(
                    schema,
                    name.as_str(),
                    "node",
                    &conn.node_ty,
                    root_names,
                    relay_plan,
                )
                .ok()?;
                return Some(quote! { ::necrassrs::relay::Connection<#node_ty> });
            }
            let object = rust_ident(name.as_str());
            Some(quote! { self::#object })
        }
        ExtendedType::Interface(_) | ExtendedType::Union(_) => {
            let abstract_type = rust_ident(name.as_str());
            let valid = codegen::abstract_member_names(schema, name)?
                .into_iter()
                .all(|member| !root_names.contains(&member));
            valid.then(|| quote! { crate::generated::types::#abstract_type })
        }
        _ => None,
    }
}

fn rust_ident(name: &str) -> syn::Ident {
    let mapped = codegen::rust_name(name);
    // syn accepts `gen` independently of the consumer's Rust edition.
    syn::parse_str::<syn::Ident>(&mapped)
        .ok()
        .filter(|_| mapped != "gen")
        .unwrap_or_else(|| format_ident!("r#{}", mapped))
}

#[derive(Clone, Default)]
struct RenderScope {
    names: BTreeSet<String>,
    existing_bindings: BTreeSet<String>,
    glob: bool,
}

impl RenderScope {
    fn from_items(items: &[Item]) -> Self {
        let mut scope = Self::default();
        for item in items {
            if let Some(name) = item_type_name(item) {
                scope.names.insert(name);
            }
            match item {
                Item::Use(item) => scope.imports(&item.tree, None),
                Item::Mod(item) => {
                    scope.names.insert(item.ident.unraw().to_string());
                }
                Item::Trait(item) => {
                    scope.names.insert(item.ident.unraw().to_string());
                }
                Item::TraitAlias(item) => {
                    scope.names.insert(item.ident.unraw().to_string());
                }
                Item::ExternCrate(item) => {
                    scope.names.insert(
                        item.rename
                            .as_ref()
                            .map_or(&item.ident, |(_, name)| name)
                            .unraw()
                            .to_string(),
                    );
                }
                _ => {}
            }
        }
        scope.existing_bindings = scope.names.clone();
        scope
    }

    fn imports(&mut self, tree: &syn::UseTree, parent: Option<&syn::Ident>) {
        match tree {
            syn::UseTree::Name(name) => {
                let ident = if name.ident == "self" {
                    parent.unwrap_or(&name.ident)
                } else {
                    &name.ident
                };
                self.names.insert(ident.unraw().to_string());
            }
            syn::UseTree::Rename(name) => {
                self.names.insert(name.rename.unraw().to_string());
            }
            syn::UseTree::Path(path) => self.imports(&path.tree, Some(&path.ident)),
            syn::UseTree::Group(group) => group
                .items
                .iter()
                .for_each(|tree| self.imports(tree, parent)),
            syn::UseTree::Glob(_) => self.glob = true,
        }
    }

    fn with_generics(&self, generics: &syn::Generics) -> Self {
        let mut scope = self.clone();
        scope.names.extend(
            generics
                .type_params()
                .map(|param| param.ident.unraw().to_string()),
        );
        scope.existing_bindings.extend(
            generics
                .type_params()
                .map(|param| param.ident.unraw().to_string()),
        );
        scope
    }

    fn blocked(&self, name: &str) -> bool {
        self.glob || self.names.contains(name)
    }

    fn standard(&self, name: &str) -> String {
        if self.blocked(name) {
            standard_path(name).to_owned()
        } else {
            name.to_owned()
        }
    }

    fn repair_path(&self, path: &syn::Path, edits: &mut Vec<Edit>) {
        if path.leading_colon.is_some() {
            return;
        }
        let Some(first) = path.segments.first() else {
            return;
        };
        let name = first.ident.unraw().to_string();
        // Existing bindings may be application aliases; do not reinterpret them.
        if !self.blocked(&name) || self.existing_bindings.contains(&name) || self.glob {
            return;
        }
        if path.segments.len() == 1 && builtin_path(path).is_some() {
            edits.push(Edit {
                range: first.ident.span().byte_range(),
                replacement: standard_path(&name).to_owned(),
            });
        } else if name == "necrassrs" || builtin_path(path).is_some() {
            let start = first.ident.span().byte_range().start;
            edits.push(Edit {
                range: start..start,
                replacement: "::".to_owned(),
            });
        }
    }

    fn repair_type(&self, ty: &Type, edits: &mut Vec<Edit>) {
        match ty {
            Type::Path(ty) if ty.qself.is_none() => {
                self.repair_path(&ty.path, edits);
                for segment in &ty.path.segments {
                    if let PathArguments::AngleBracketed(arguments) = &segment.arguments {
                        for argument in &arguments.args {
                            if let GenericArgument::Type(ty) = argument {
                                self.repair_type(ty, edits);
                            }
                        }
                    }
                }
            }
            Type::Paren(ty) => self.repair_type(&ty.elem, edits),
            Type::Group(ty) => self.repair_type(&ty.elem, edits),
            _ => {}
        }
    }

    fn repair_bounds(&self, generics: &syn::Generics, edits: &mut Vec<Edit>) {
        for bound in generics
            .type_params()
            .flat_map(|param| &param.bounds)
            .chain(
                generics
                    .where_clause
                    .iter()
                    .flat_map(|clause| &clause.predicates)
                    .filter_map(|predicate| match predicate {
                        syn::WherePredicate::Type(predicate) => Some(&predicate.bounds),
                        _ => None,
                    })
                    .flatten(),
            )
        {
            if let syn::TypeParamBound::Trait(bound) = bound
                && builtin_path(&bound.path) == Some("Sync")
            {
                self.repair_path(&bound.path, edits);
            }
        }
    }

    fn render_type(&self, ty: &Type) -> String {
        let Type::Path(ty) = ty else {
            return quote!(#ty).to_string();
        };
        if ty.qself.is_some() {
            return quote!(#ty).to_string();
        }
        let path = &ty.path;
        let segments = path
            .segments
            .iter()
            .map(|segment| {
                let ident = &segment.ident;
                let plain = ident.unraw().to_string();
                let name = if plain != "gen" && syn::parse_str::<syn::Ident>(&plain).is_ok() {
                    plain
                } else {
                    ident.to_string()
                };
                match &segment.arguments {
                    PathArguments::None => name,
                    PathArguments::AngleBracketed(arguments) => {
                        let arguments = arguments
                            .args
                            .iter()
                            .map(|argument| match argument {
                                GenericArgument::Type(ty) => self.render_type(ty),
                                _ => quote!(#argument).to_string(),
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!("{name}<{arguments}>")
                    }
                    arguments => format!("{name}{}", quote!(#arguments)),
                }
            })
            .collect::<Vec<_>>();
        if path.leading_colon.is_some()
            && let Some(name) = builtin_path(path)
        {
            let last = segments.last().unwrap();
            return format!(
                "{}{}",
                self.standard(name),
                last.strip_prefix(name).unwrap()
            );
        }
        let prefix = if path.leading_colon.is_some()
            && (segments.first().is_none_or(|name| name != "necrassrs")
                || self.blocked("necrassrs"))
        {
            "::"
        } else {
            ""
        };
        format!("{prefix}{}", segments.join("::"))
    }
}

impl VisitMut for RenderScope {
    fn visit_trait_bound_mut(&mut self, bound: &mut syn::TraitBound) {
        if builtin_path(&bound.path) == Some("Sync")
            && self.blocked("Sync")
            && !self.existing_bindings.contains("Sync")
            && !self.glob
        {
            bound.path = syn::parse_quote!(::core::marker::Sync);
        }
        syn::visit_mut::visit_trait_bound_mut(self, bound);
    }
}

fn standard_path(name: &str) -> &'static str {
    match name {
        "String" => "::std::string::String",
        "Vec" => "::std::vec::Vec",
        "Option" => "::core::option::Option",
        "Result" => "::core::result::Result",
        "Sync" => "::core::marker::Sync",
        "bool" => "::core::primitive::bool",
        "i32" => "::core::primitive::i32",
        "f64" => "::core::primitive::f64",
        _ => unreachable!("only recognized standard types have canonical paths"),
    }
}

fn render_field_resolver(
    resolver: &FieldResolver,
    generics: &syn::Generics,
    context: &Type,
    scope: &RenderScope,
) -> String {
    let scope = scope.with_generics(generics);
    let framework = if scope.blocked("necrassrs") {
        "::necrassrs"
    } else {
        "necrassrs"
    };
    let result = scope.standard("Result");
    let object = &resolver.object;
    let field = &resolver.field;
    let receiver = &resolver.receiver;
    let output = &resolver.output;
    let mut generics = generics.clone();
    scope.clone().visit_generics_mut(&mut generics);
    let parameters = generics
        .params
        .iter()
        .map(|parameter| match parameter {
            syn::GenericParam::Type(param) if param.attrs.is_empty() && param.default.is_none() => {
                let name = &param.ident;
                if param.bounds.is_empty() {
                    return name.to_string();
                }
                let bounds = param
                    .bounds
                    .iter()
                    .map(|bound| match bound {
                        syn::TypeParamBound::Trait(bound) if bound.lifetimes.is_none() => {
                            let modifier = &bound.modifier;
                            let path = &bound.path;
                            format!(
                                "{}{}",
                                quote!(#modifier),
                                scope.render_type(&syn::parse_quote!(#path))
                            )
                        }
                        _ => quote!(#bound).to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(" + ");
                format!("{name}: {bounds}")
            }
            _ => quote!(#parameter).to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let impl_generics = if parameters.is_empty() {
        String::new()
    } else {
        format!("<{parameters}>")
    };
    let where_clause = &generics.where_clause;
    if resolver.subscription {
        let mut stream_lifetime = "__necrassrs_stream".to_owned();
        while generics
            .lifetimes()
            .any(|lifetime| lifetime.lifetime.ident == stream_lifetime)
        {
            stream_lifetime.push('_');
        }
        let stream_lifetime = format!("'{stream_lifetime}");
        return format!(
            "impl{} {framework}::Subscriber<crate::generated::fields::{object}::{field}, {}> for {} {}{{\n\
             \x20   type Output = {};\n\n\
             \x20   async fn resolve<{stream_lifetime}>(\n\
             \x20       &{stream_lifetime} self,\n\
             \x20       _context: &{stream_lifetime} {},\n\
             \x20       _args: crate::generated::types::{object}::{field}::Args,\n\
             \x20   ) -> {result}<{framework}::SourceStream<{stream_lifetime}, Self::Output>, {framework}::ResolverError> {{\n\
             \x20       ::core::unimplemented!()\n\
             \x20   }}\n\
             }}",
            impl_generics,
            scope.render_type(context),
            scope.render_type(receiver),
            quote!(#where_clause),
            scope.render_type(output),
            scope.render_type(context),
        );
    }
    format!(
        "impl{} {framework}::Resolver<crate::generated::fields::{object}::{field}, {}> for {} {}{{\n\
         \x20   type Output = {};\n\n\
         \x20   async fn resolve(\n\
         \x20       &self,\n\
         \x20       _context: &{},\n\
         \x20       _args: crate::generated::types::{object}::{field}::Args,\n\
         \x20   ) -> {result}<Self::Output, {framework}::ResolverError> {{\n\
         \x20       ::core::unimplemented!()\n\
         \x20   }}\n\
         }}",
        impl_generics,
        scope.render_type(context),
        scope.render_type(receiver),
        quote!(#where_clause),
        scope.render_type(output),
        scope.render_type(context),
    )
}

fn field_resolver_coordinate(implementation: &syn::ItemImpl) -> Option<(String, String)> {
    let (_, trait_path, _) = implementation.trait_.as_ref()?;
    let trait_path = trait_path
        .segments
        .iter()
        .map(|segment| segment.ident.unraw().to_string())
        .collect::<Vec<_>>();
    if !matches!(trait_path.as_slice(), [framework, trait_name]
        if framework == "necrassrs" && matches!(trait_name.as_str(), "Resolver" | "Subscriber"))
    {
        return None;
    }
    let (_, trait_path, _) = implementation.trait_.as_ref()?;
    let PathArguments::AngleBracketed(arguments) = &trait_path.segments.last()?.arguments else {
        return None;
    };
    let GenericArgument::Type(Type::Path(field_type)) = arguments.args.first()? else {
        return None;
    };
    let field_path = field_type
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.unraw().to_string())
        .collect::<Vec<_>>();
    let [crate_name, generated, fields, object, field] = field_path.as_slice() else {
        return None;
    };
    if [crate_name.as_str(), generated, fields] != ["crate", "generated", "fields"] {
        return None;
    }
    Some((object.clone(), field.clone()))
}

fn field_resolver_is_subscription(implementation: &syn::ItemImpl) -> bool {
    implementation
        .trait_
        .as_ref()
        .and_then(|(_, path, _)| path.segments.last())
        .is_some_and(|segment| segment.ident == "Subscriber")
}

fn item_type_name(item: &Item) -> Option<String> {
    // shortcut: imported and cross-file object types are discovered by the #38 module AST work.
    Some(item_type_ident(item)?.unraw().to_string())
}

fn item_type_ident(item: &Item) -> Option<&syn::Ident> {
    Some(match item {
        Item::Enum(item) => &item.ident,
        Item::Struct(item) => &item.ident,
        Item::Type(item) => &item.ident,
        Item::Union(item) => &item.ident,
        _ => return None,
    })
}

struct Edit {
    range: Range<usize>,
    replacement: String,
}

struct StoredFieldSpec {
    graphql_name: String,
    mapped_name: String,
    ident: syn::Ident,
    ty: Type,
}

struct ObjectStructPlan {
    graphql_name: String,
    mapped_name: String,
    ident: syn::Ident,
    stored_fields: Vec<StoredFieldSpec>,
    resolver_fields: BTreeMap<String, String>,
}

#[derive(Clone)]
struct StructTarget {
    file_path: PathBuf,
    inline_path: Vec<String>,
}

fn render_object_struct(plan: &ObjectStructPlan, scope: &RenderScope) -> String {
    if plan.stored_fields.is_empty() {
        format!("#[allow(non_camel_case_types)]\npub struct {};", plan.ident)
    } else {
        let fields = plan
            .stored_fields
            .iter()
            .map(|field| format!("    pub {}: {},", field.ident, scope.render_type(&field.ty)))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "#[allow(non_camel_case_types, non_snake_case)]\npub struct {} {{\n{fields}\n}}",
            plan.ident
        )
    }
}

fn collect_existing_resolvers_in_items(items: &[Item], existing: &mut BTreeSet<(String, String)>) {
    for item in items {
        match item {
            Item::Impl(implementation) => {
                if let Some(coordinate) = field_resolver_coordinate(implementation) {
                    existing.insert(coordinate);
                }
            }
            Item::Mod(module) if !is_cfg_test_module(module) => {
                if let Some((_, inline_items)) = &module.content {
                    collect_existing_resolvers_in_items(inline_items, existing);
                }
            }
            _ => {}
        }
    }
}

fn is_crate_visible(vis: &syn::Visibility, in_entry_module: bool) -> bool {
    match vis {
        syn::Visibility::Public(_) => true,
        syn::Visibility::Restricted(restricted) => {
            let segs: Vec<String> = restricted
                .path
                .segments
                .iter()
                .map(|s| s.ident.unraw().to_string())
                .collect();
            match segs
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice()
            {
                ["crate"] => true,
                ["super"] => in_entry_module,
                _ => false,
            }
        }
        syn::Visibility::Inherited => false,
    }
}

fn collect_stored_aliases_in_tree(
    tree: &syn::UseTree,
    prefix: &mut Vec<String>,
    aliases: &mut BTreeSet<String>,
) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.unraw().to_string());
            collect_stored_aliases_in_tree(&path.tree, prefix, aliases);
            prefix.pop();
        }
        syn::UseTree::Rename(rename) => {
            if prefix.len() == 1 && prefix[0] == "necrassrs" && rename.ident.unraw() == "Stored" {
                aliases.insert(rename.rename.unraw().to_string());
            }
        }
        syn::UseTree::Group(group) => {
            for item in &group.items {
                collect_stored_aliases_in_tree(item, prefix, aliases);
            }
        }
        syn::UseTree::Name(_) | syn::UseTree::Glob(_) => {}
    }
}

fn collect_stored_aliases(items: &[Item]) -> BTreeSet<String> {
    let mut aliases = BTreeSet::new();
    for item in items {
        if let Item::Use(item_use) = item {
            collect_stored_aliases_in_tree(&item_use.tree, &mut Vec::new(), &mut aliases);
        }
    }
    aliases
}

fn stored_wrapper_inner_type<'a>(
    ty: &'a Type,
    local_type_names: &BTreeSet<String>,
    stored_aliases: &BTreeSet<String>,
) -> Option<&'a Type> {
    let ty = match ty {
        Type::Group(group) => &*group.elem,
        Type::Paren(paren) => &*paren.elem,
        other => other,
    };
    let Type::Path(path) = ty else { return None };
    if path.qself.is_some() {
        return None;
    }
    let segs: Vec<String> = path
        .path
        .segments
        .iter()
        .map(|s| s.ident.unraw().to_string())
        .collect();
    let is_stored = match segs
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["Stored"] => path.path.leading_colon.is_none() && !local_type_names.contains("Stored"),
        ["necrassrs", "Stored"] => true,
        [single] => {
            path.path.leading_colon.is_none()
                && stored_aliases.contains(*single)
                && !local_type_names.contains(*single)
        }
        _ => false,
    };
    if !is_stored {
        return None;
    }
    let last = path.path.segments.last()?;
    let PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    if args.args.len() != 1 {
        return None;
    }
    match args.args.first()? {
        GenericArgument::Type(inner) => Some(inner),
        _ => None,
    }
}

fn field_removal_range(source: &str, source_offset: usize, field: &syn::Field) -> Range<usize> {
    let raw = field.span().byte_range();
    let mut start = raw.start;
    let mut end = raw.end;

    // Consume trailing spaces and optional comma + single newline.
    let tail = &source[source_offset + end..];
    let mut advance = 0usize;
    let bytes = tail.as_bytes();
    while advance < bytes.len() && (bytes[advance] == b' ' || bytes[advance] == b'\t') {
        advance += 1;
    }
    if advance < bytes.len() && bytes[advance] == b',' {
        advance += 1;
        while advance < bytes.len() && (bytes[advance] == b' ' || bytes[advance] == b'\t') {
            advance += 1;
        }
        if advance < bytes.len() && bytes[advance] == b'\r' {
            advance += 1;
        }
        if advance < bytes.len() && bytes[advance] == b'\n' {
            advance += 1;
        }
        end += advance;
    }

    // Consume leading indentation on the same line only.
    let head = &source[source_offset..source_offset + start];
    let line_start = head.rfind('\n').map_or(0, |pos| pos + 1);
    if head[line_start..].bytes().all(|b| b == b' ' || b == b'\t') {
        start = line_start;
    }

    start..end
}

fn is_legacy_clone_copy_derive(attr: &syn::Attribute) -> bool {
    quote!(#attr).to_string() == "# [derive (Clone , Copy)]"
}

fn attr_removal_range(source: &str, source_offset: usize, attr: &syn::Attribute) -> Range<usize> {
    let raw = attr.span().byte_range();
    let mut start = raw.start;
    let mut end = raw.end;
    let tail = &source[source_offset + end..];
    let mut advance = 0usize;
    let bytes = tail.as_bytes();
    while advance < bytes.len() && (bytes[advance] == b' ' || bytes[advance] == b'\t') {
        advance += 1;
    }
    if advance < bytes.len() && bytes[advance] == b'\r' {
        advance += 1;
    }
    if advance < bytes.len() && bytes[advance] == b'\n' {
        advance += 1;
    }
    end += advance;
    let head = &source[source_offset..source_offset + start];
    let line_start = head.rfind('\n').map_or(0, |pos| pos + 1);
    if head[line_start..].bytes().all(|b| b == b' ' || b == b'\t') {
        start = line_start;
    }
    start..end
}

#[allow(clippy::too_many_arguments)]
fn reconcile_object_struct(
    item: &syn::ItemStruct,
    plan: &ObjectStructPlan,
    scope: &RenderScope,
    local_type_names: &BTreeSet<String>,
    stored_aliases: &BTreeSet<String>,
    existing_resolvers: &BTreeSet<(String, String)>,
    in_entry_module: bool,
    source: &str,
    source_offset: usize,
    edits: &mut Vec<Edit>,
) -> syn::Result<()> {
    if !item.generics.params.is_empty() || item.generics.where_clause.is_some() {
        return Err(syn::Error::new_spanned(
            &item.generics,
            format!(
                "Parent struct {} cannot declare generic parameters",
                plan.graphql_name
            ),
        ));
    }
    if !is_crate_visible(&item.vis, in_entry_module) {
        return Err(syn::Error::new_spanned(
            item,
            format!(
                "Parent struct {} must be at least pub(crate) visible",
                plan.graphql_name
            ),
        ));
    }
    match &item.fields {
        syn::Fields::Unnamed(fields) => {
            if !plan.stored_fields.is_empty() {
                return Err(syn::Error::new_spanned(
                    fields,
                    format!(
                        "Parent struct {} has stored SDL fields and cannot be a tuple struct",
                        plan.graphql_name
                    ),
                ));
            }
            Ok(())
        }
        syn::Fields::Unit => {
            if plan.stored_fields.is_empty() {
                return Ok(());
            }
            for attr in &item.attrs {
                if is_legacy_clone_copy_derive(attr) {
                    edits.push(Edit {
                        range: attr_removal_range(source, source_offset, attr),
                        replacement: String::new(),
                    });
                }
            }
            let semi = item.semi_token.expect("unit struct must have semicolon");
            let fields = plan
                .stored_fields
                .iter()
                .map(|field| format!("    pub {}: {},", field.ident, scope.render_type(&field.ty)))
                .collect::<Vec<_>>()
                .join("\n");
            edits.push(Edit {
                range: semi.span.byte_range(),
                replacement: format!(" {{\n{fields}\n}}"),
            });
            Ok(())
        }
        syn::Fields::Named(named) => {
            let desired_stored = plan
                .stored_fields
                .iter()
                .map(|field| (field.mapped_name.as_str(), field))
                .collect::<BTreeMap<_, _>>();
            let mut seen_stored = BTreeSet::new();
            let mut removed_indices = BTreeSet::new();

            for (index, field) in named.named.iter().enumerate() {
                let ident = field.ident.as_ref().expect("named field must have ident");
                let field_name = ident.unraw().to_string();
                if let Some(sdl_resolver_field) = plan.resolver_fields.get(&field_name) {
                    let coord = (plan.mapped_name.clone(), field_name.clone());
                    if existing_resolvers.contains(&coord)
                        || !is_crate_visible(&field.vis, in_entry_module)
                    {
                        return Err(syn::Error::new_spanned(
                            field,
                            format!(
                                "Struct field {}.{} collides with resolver-backed SDL field {}.{}",
                                plan.graphql_name,
                                field_name,
                                plan.graphql_name,
                                sdl_resolver_field
                            ),
                        ));
                    }
                    removed_indices.insert(index);
                    edits.push(Edit {
                        range: field_removal_range(source, source_offset, field),
                        replacement: String::new(),
                    });
                    continue;
                }
                if let Some(desired) = desired_stored.get(field_name.as_str()) {
                    seen_stored.insert(field_name);
                    if !is_crate_visible(&field.vis, in_entry_module) {
                        return Err(syn::Error::new_spanned(
                            field,
                            format!(
                                "Stored field {}.{} must be at least pub(crate)",
                                plan.graphql_name, desired.graphql_name
                            ),
                        ));
                    }
                    if let Some(inner) =
                        stored_wrapper_inner_type(&field.ty, local_type_names, stored_aliases)
                    {
                        if !equivalent_output_type(inner, &desired.ty) {
                            edits.push(Edit {
                                range: inner.span().byte_range(),
                                replacement: scope.render_type(&desired.ty),
                            });
                        } else {
                            scope.repair_type(inner, edits);
                        }
                    } else if !equivalent_output_type(&field.ty, &desired.ty) {
                        edits.push(Edit {
                            range: field.ty.span().byte_range(),
                            replacement: scope.render_type(&desired.ty),
                        });
                    } else {
                        scope.repair_type(&field.ty, edits);
                    }
                }
            }

            let missing = plan
                .stored_fields
                .iter()
                .filter(|field| !seen_stored.contains(&field.mapped_name))
                .collect::<Vec<_>>();
            if !missing.is_empty() {
                let close_brace = named.brace_token.span.close().byte_range().start;
                let last_retained = named
                    .named
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(index, _)| !removed_indices.contains(index));
                if let Some((last_idx, last_field)) = last_retained
                    && last_idx + 1 == named.named.len()
                    && !named.named.trailing_punct()
                {
                    let last_end = last_field.span().byte_range().end;
                    edits.push(Edit {
                        range: last_end..last_end,
                        replacement: String::from(","),
                    });
                }
                let rendered = missing
                    .iter()
                    .map(|field| {
                        format!("    pub {}: {},", field.ident, scope.render_type(&field.ty))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let before_close = &source[source_offset..source_offset + close_brace];
                let prefix = if before_close.ends_with('\n') {
                    ""
                } else {
                    "\n"
                };
                edits.push(Edit {
                    range: close_brace..close_brace,
                    replacement: format!("{prefix}{rendered}\n"),
                });
            }
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn reconcile_inline_struct(
    items: &[Item],
    inline_path: &[String],
    plan: &ObjectStructPlan,
    existing_resolvers: &BTreeSet<(String, String)>,
    source: &str,
    source_offset: usize,
    edits: &mut Vec<Edit>,
) -> syn::Result<()> {
    let Some((first, rest)) = inline_path.split_first() else {
        let scope = RenderScope::from_items(items);
        let local_type_names = items
            .iter()
            .filter_map(item_type_name)
            .collect::<BTreeSet<_>>();
        let stored_aliases = collect_stored_aliases(items);
        let item_struct = items.iter().find_map(|item| match item {
            Item::Struct(s) if s.ident.unraw() == plan.mapped_name => Some(s),
            _ => None,
        });
        let Some(item_struct) = item_struct else {
            return Err(syn::Error::new(
                proc_macro2::Span::call_site(),
                format!(
                    "Re-exported parent struct {} was not found",
                    plan.graphql_name
                ),
            ));
        };
        return reconcile_object_struct(
            item_struct,
            plan,
            &scope,
            &local_type_names,
            &stored_aliases,
            existing_resolvers,
            false,
            source,
            source_offset,
            edits,
        );
    };
    let Some(module) = items.iter().find_map(|item| match item {
        Item::Mod(m) if !is_cfg_test_module(m) && m.ident.unraw() == first.as_str() => Some(m),
        _ => None,
    }) else {
        return Err(syn::Error::new(
            proc_macro2::Span::call_site(),
            format!(
                "Inline module '{first}' for parent struct {} was not found",
                plan.graphql_name
            ),
        ));
    };
    let Some((_, inner_items)) = &module.content else {
        return Err(syn::Error::new_spanned(
            module,
            format!(
                "Module '{first}' for parent struct {} is not inline",
                plan.graphql_name
            ),
        ));
    };
    reconcile_inline_struct(
        inner_items,
        rest,
        plan,
        existing_resolvers,
        source,
        source_offset,
        edits,
    )
}

enum ReexportEntry {
    Path(Vec<String>, proc_macro2::Span),
    Rename(String, proc_macro2::Span),
    Glob(proc_macro2::Span),
}

fn collect_reexports(tree: &syn::UseTree, prefix: &mut Vec<String>, out: &mut Vec<ReexportEntry>) {
    match tree {
        syn::UseTree::Path(path) => {
            prefix.push(path.ident.unraw().to_string());
            collect_reexports(&path.tree, prefix, out);
            prefix.pop();
        }
        syn::UseTree::Name(name) => {
            let mut full = prefix.clone();
            full.push(name.ident.unraw().to_string());
            out.push(ReexportEntry::Path(full, name.span()));
        }
        syn::UseTree::Rename(rename) => {
            out.push(ReexportEntry::Rename(
                rename.rename.unraw().to_string(),
                rename.span(),
            ));
        }
        syn::UseTree::Glob(glob) => {
            out.push(ReexportEntry::Glob(glob.span()));
        }
        syn::UseTree::Group(group) => {
            for item in &group.items {
                collect_reexports(item, prefix, out);
            }
        }
    }
}

fn resolve_reexported_structs(
    root: &Path,
    entry_path: &Path,
    entry_ast: &syn::File,
    object_plans: &[ObjectStructPlan],
) -> Result<BTreeMap<String, StructTarget>, BuildError> {
    let desired: BTreeMap<&str, &ObjectStructPlan> = object_plans
        .iter()
        .map(|plan| (plan.mapped_name.as_str(), plan))
        .collect();
    let direct_types: BTreeSet<String> =
        entry_ast.items.iter().filter_map(item_type_name).collect();
    let mut result = BTreeMap::new();
    let mut has_glob = None;

    for item in &entry_ast.items {
        let Item::Use(item_use) = item else { continue };
        if !is_crate_visible(&item_use.vis, true) {
            continue;
        }
        let mut entries = Vec::new();
        collect_reexports(&item_use.tree, &mut Vec::new(), &mut entries);
        for entry in entries {
            match entry {
                ReexportEntry::Glob(span) => {
                    has_glob.get_or_insert(span);
                }
                ReexportEntry::Rename(name, span) => {
                    if let Some(plan) = desired.get(name.as_str()) {
                        return Err(BuildError::ResolverSource {
                            path: entry_path.to_owned(),
                            source: syn::Error::new(
                                span,
                                format!(
                                    "Aliased re-export for parent struct {} is not supported",
                                    plan.graphql_name
                                ),
                            ),
                        });
                    }
                }
                ReexportEntry::Path(segments, span) => {
                    let Some(exported) = segments.last() else {
                        continue;
                    };
                    let Some(plan) = desired.get(exported.as_str()) else {
                        continue;
                    };
                    if item_use.leading_colon.is_some() {
                        return Err(BuildError::ResolverSource {
                            path: entry_path.to_owned(),
                            source: syn::Error::new(
                                span,
                                format!(
                                    "External re-export for parent struct {} is not supported",
                                    plan.graphql_name
                                ),
                            ),
                        });
                    }
                    if direct_types.contains(exported) || result.contains_key(exported) {
                        return Err(BuildError::ResolverSource {
                            path: entry_path.to_owned(),
                            source: syn::Error::new(
                                span,
                                format!(
                                    "Duplicate declaration for parent struct {}",
                                    plan.graphql_name
                                ),
                            ),
                        });
                    }
                    let mod_path = if segments.first().map(String::as_str) == Some("self") {
                        &segments[1..segments.len() - 1]
                    } else {
                        &segments[..segments.len() - 1]
                    };
                    if mod_path.is_empty() {
                        return Err(BuildError::ResolverSource {
                            path: entry_path.to_owned(),
                            source: syn::Error::new(
                                span,
                                format!(
                                    "Invalid re-export path for parent struct {}",
                                    plan.graphql_name
                                ),
                            ),
                        });
                    }
                    let mut visited = BTreeSet::new();
                    let target = follow_module_path_to_struct(
                        root,
                        entry_path,
                        &entry_ast.items,
                        &[],
                        mod_path,
                        exported,
                        plan,
                        span,
                        &mut visited,
                    )?;
                    result.insert(exported.clone(), target);
                }
            }
        }
    }
    if let Some(span) = has_glob {
        for plan in object_plans {
            if !direct_types.contains(&plan.mapped_name) && !result.contains_key(&plan.mapped_name)
            {
                return Err(BuildError::ResolverSource {
                    path: entry_path.to_owned(),
                    source: syn::Error::new(
                        span,
                        format!(
                            "Glob re-exports are not supported for parent struct {}",
                            plan.graphql_name
                        ),
                    ),
                });
            }
        }
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn follow_module_path_to_struct(
    root: &Path,
    current_file: &Path,
    current_items: &[Item],
    current_inline: &[String],
    remaining_mods: &[String],
    struct_name: &str,
    plan: &ObjectStructPlan,
    err_span: proc_macro2::Span,
    visited: &mut BTreeSet<(PathBuf, Vec<String>)>,
) -> Result<StructTarget, BuildError> {
    let Some((first_mod, rest_mods)) = remaining_mods.split_first() else {
        let key = (current_file.to_owned(), current_inline.to_vec());
        if !visited.insert(key) {
            return Err(BuildError::ResolverSource {
                path: current_file.to_owned(),
                source: syn::Error::new(
                    err_span,
                    format!("Cyclic re-export for parent struct {}", plan.graphql_name),
                ),
            });
        }
        for item in current_items {
            match item {
                Item::Struct(s) if s.ident.unraw() == struct_name => {
                    return Ok(StructTarget {
                        file_path: current_file.to_owned(),
                        inline_path: current_inline.to_vec(),
                    });
                }
                other if item_type_name(other).as_deref() == Some(struct_name) => {
                    return Err(BuildError::ResolverSource {
                        path: current_file.to_owned(),
                        source: syn::Error::new_spanned(
                            other,
                            format!(
                                "Parent type {} must be declared as a struct",
                                plan.graphql_name
                            ),
                        ),
                    });
                }
                _ => {}
            }
        }
        // Follow nested pub use re-export inside the target module.
        for item in current_items {
            let Item::Use(item_use) = item else { continue };
            let mut entries = Vec::new();
            collect_reexports(&item_use.tree, &mut Vec::new(), &mut entries);
            for entry in entries {
                match entry {
                    ReexportEntry::Rename(name, span) if name == struct_name => {
                        return Err(BuildError::ResolverSource {
                            path: current_file.to_owned(),
                            source: syn::Error::new(
                                span,
                                format!(
                                    "Aliased re-export for parent struct {} is not supported",
                                    plan.graphql_name
                                ),
                            ),
                        });
                    }
                    ReexportEntry::Path(segments, span)
                        if segments.last().map(String::as_str) == Some(struct_name) =>
                    {
                        if item_use.leading_colon.is_some() {
                            return Err(BuildError::ResolverSource {
                                path: current_file.to_owned(),
                                source: syn::Error::new(
                                    span,
                                    format!(
                                        "External re-export for parent struct {} is not supported",
                                        plan.graphql_name
                                    ),
                                ),
                            });
                        }
                        let mod_path = if segments.first().map(String::as_str) == Some("self") {
                            &segments[1..segments.len() - 1]
                        } else {
                            &segments[..segments.len() - 1]
                        };
                        return follow_module_path_to_struct(
                            root,
                            current_file,
                            current_items,
                            current_inline,
                            mod_path,
                            struct_name,
                            plan,
                            span,
                            visited,
                        );
                    }
                    _ => {}
                }
            }
        }
        return Err(BuildError::ResolverSource {
            path: current_file.to_owned(),
            source: syn::Error::new(
                err_span,
                format!(
                    "Re-exported parent struct {} was not found",
                    plan.graphql_name
                ),
            ),
        });
    };

    let Some(module) = current_items.iter().find_map(|item| match item {
        Item::Mod(m) if !is_cfg_test_module(m) && m.ident.unraw() == first_mod.as_str() => Some(m),
        _ => None,
    }) else {
        return Err(BuildError::ResolverSource {
            path: current_file.to_owned(),
            source: syn::Error::new(
                err_span,
                format!(
                    "Re-export for parent struct {} must target a reachable resolver module",
                    plan.graphql_name
                ),
            ),
        });
    };
    if let Some((_, inline_items)) = &module.content {
        let mut next_inline = current_inline.to_vec();
        next_inline.push(first_mod.clone());
        return follow_module_path_to_struct(
            root,
            current_file,
            inline_items,
            &next_inline,
            rest_mods,
            struct_name,
            plan,
            err_span,
            visited,
        );
    }
    let mut module_dir = if current_file.ends_with("mod.rs") {
        current_file.parent().unwrap_or(Path::new("")).to_owned()
    } else {
        current_file.with_extension("")
    };
    for seg in current_inline {
        module_dir = module_dir.join(seg);
    }
    let file_path = module_dir.join(format!("{first_mod}.rs"));
    let mod_path = module_dir.join(first_mod).join("mod.rs");
    let target_file = match (source_exists(&file_path)?, source_exists(&mod_path)?) {
        (true, false) => file_path,
        (false, true) => mod_path,
        _ => {
            return Err(BuildError::ResolverSource {
                path: current_file.to_owned(),
                source: syn::Error::new_spanned(
                    module,
                    format!(
                        "Could not locate module '{first_mod}' for parent struct {}",
                        plan.graphql_name
                    ),
                ),
            });
        }
    };
    let source = read_existing(root, &target_file)?.ok_or_else(|| BuildError::Io {
        path: target_file.clone(),
        source: std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "Resolver module source does not exist",
        ),
    })?;
    let ast = syn::parse_file(&source).map_err(|source| BuildError::ResolverSource {
        path: target_file.clone(),
        source,
    })?;
    follow_module_path_to_struct(
        root,
        &target_file,
        &ast.items,
        &[],
        rest_mods,
        struct_name,
        plan,
        err_span,
        visited,
    )
}

#[allow(clippy::too_many_arguments)]
fn reconcile_external_reexported_structs(
    root: &Path,
    entry_path: &Path,
    object_plans: &[ObjectStructPlan],
    reexported_structs: &BTreeMap<String, StructTarget>,
    existing_resolvers: &BTreeSet<(String, String)>,
    writes: &mut Vec<PlannedWrite>,
    watched_paths: &mut BTreeSet<PathBuf>,
) -> Result<(), BuildError> {
    let plan_by_name: BTreeMap<&str, &ObjectStructPlan> = object_plans
        .iter()
        .map(|plan| (plan.mapped_name.as_str(), plan))
        .collect();
    let mut by_file: BTreeMap<PathBuf, Vec<(&ObjectStructPlan, &[String])>> = BTreeMap::new();
    for (name, target) in reexported_structs {
        if target.file_path != entry_path {
            by_file
                .entry(target.file_path.clone())
                .or_default()
                .push((plan_by_name[name.as_str()], target.inline_path.as_slice()));
        }
    }
    for (file_path, targets) in by_file {
        watched_paths.insert(file_path.clone());
        let existing_write_idx = writes.iter().position(|w| w.path == file_path);
        let original = if let Some(idx) = existing_write_idx {
            writes[idx].original.clone()
        } else {
            read_existing(root, &file_path)?
        };
        let current = if let Some(idx) = existing_write_idx {
            writes[idx].updated.clone().unwrap_or_default()
        } else {
            original.clone().ok_or_else(|| BuildError::Io {
                path: file_path.clone(),
                source: std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "Resolver module source does not exist",
                ),
            })?
        };
        let ast = syn::parse_file(&current).map_err(|source| BuildError::ResolverSource {
            path: file_path.clone(),
            source,
        })?;
        let source_offset = if current.starts_with('\u{feff}') {
            3
        } else {
            0
        } + ast.shebang.as_ref().map_or(0, String::len);
        let mut edits = Vec::new();
        for (plan, inline_path) in targets {
            reconcile_inline_struct(
                &ast.items,
                inline_path,
                plan,
                existing_resolvers,
                &current,
                source_offset,
                &mut edits,
            )
            .map_err(|source| BuildError::ResolverSource {
                path: file_path.clone(),
                source,
            })?;
        }
        if edits.is_empty() {
            continue;
        }
        let updated = apply_edits(
            &current,
            source_offset,
            proc_macro2::Span::call_site(),
            edits,
        )
        .map_err(|source| BuildError::ResolverSource {
            path: file_path.clone(),
            source,
        })?;
        syn::parse_file(&updated).map_err(|source| BuildError::ResolverSource {
            path: file_path.clone(),
            source,
        })?;
        if let Some(idx) = existing_write_idx {
            writes[idx].updated = Some(updated);
        } else if original.as_deref() != Some(updated.as_str()) {
            writes.push(PlannedWrite {
                path: file_path,
                original,
                updated: Some(updated),
                permissions: None,
            });
        }
    }
    Ok(())
}

fn render_directive_stub(directive: &crate::directives::RuntimeDirective) -> String {
    let struct_ident = rust_ident(&directive.struct_name);
    let marker_ident = rust_ident(&directive.sdl_name);
    let mut out = format!("#[allow(non_camel_case_types)]\npub struct {struct_ident};\n");
    if directive.is_field {
        out.push_str(&format!(
            "\nimpl<C: Sync, F: necrassrs::FieldMarker + 'static, O: Send>\n\
             necrassrs::FieldDirective<crate::generated::directives::{marker_ident}, F, C, O>\n\
             for self::{struct_ident}\n\
             {{\n\
                 async fn around<'a>(\n\
                     &'a self,\n\
                     _context: &'a C,\n\
                     _args: &'a <crate::generated::directives::{marker_ident} as necrassrs::Directive>::Args,\n\
                     _next: necrassrs::Next<'a, O>,\n\
                ) -> Result<O, necrassrs::ResolverError> {{\n\
                    ::core::unimplemented!()\n\
                }}\n\
             }}\n"
        ));
    }
    if directive.is_input {
        out.push_str(&format!(
            "\nimpl<C: Sync, T: Send>\n\
             necrassrs::InputDirective<crate::generated::directives::{marker_ident}, T, C>\n\
             for self::{struct_ident}\n\
             {{\n\
                 async fn apply<'a>(\n\
                     &'a self,\n\
                     _context: &'a C,\n\
                     _args: &'a <crate::generated::directives::{marker_ident} as necrassrs::Directive>::Args,\n\
                     _value: &'a mut T,\n\
                ) -> Result<(), necrassrs::ResolverError> {{\n\
                    ::core::unimplemented!()\n\
                }}\n\
             }}\n"
        ));
    }
    out
}

fn directive_line_col_byte(source: &str, lc: proc_macro2::LineColumn) -> usize {
    let mut byte = 0usize;
    for (idx, line) in source.split_inclusive('\n').enumerate() {
        if idx + 1 == lc.line {
            let col_byte = line
                .char_indices()
                .nth(lc.column)
                .map(|(i, _)| i)
                .unwrap_or(line.len());
            return byte + col_byte;
        }
        byte += line.len();
    }
    source.len()
}

fn directive_item_range(source: &str, span: proc_macro2::Span) -> Range<usize> {
    let start = directive_line_col_byte(source, span.start());
    let mut end = directive_line_col_byte(source, span.end());
    while end < source.len() && source.as_bytes()[end] == b'\n' {
        end += 1;
    }
    start..end
}

fn extract_field_directive_marker_name(item_impl: &syn::ItemImpl) -> Option<String> {
    let (_, trait_path, _) = item_impl.trait_.as_ref()?;
    let last = trait_path.segments.last()?;
    if last.ident != "FieldDirective" && last.ident != "InputDirective" {
        return None;
    }
    let PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    let GenericArgument::Type(Type::Path(first_ty)) = args.args.first()? else {
        return None;
    };
    let marker = first_ty.path.segments.last()?.ident.unraw().to_string();
    Some(marker)
}

fn is_untouched_directive_impl_clean(item_impl: &syn::ItemImpl) -> bool {
    if !item_impl.attrs.is_empty() || item_impl.items.len() != 1 {
        return false;
    }
    let syn::ImplItem::Fn(method) = &item_impl.items[0] else {
        return false;
    };
    if !method.attrs.is_empty()
        || (method.sig.ident != "around" && method.sig.ident != "apply")
        || method.block.stmts.len() != 1
    {
        return false;
    }
    let mac = match &method.block.stmts[0] {
        syn::Stmt::Expr(syn::Expr::Macro(m), None) => &m.mac,
        syn::Stmt::Macro(m) => &m.mac,
        _ => return false,
    };
    mac.path.leading_colon.is_some()
        && mac
            .path
            .segments
            .iter()
            .map(|segment| segment.ident.unraw().to_string())
            .eq(["core", "unimplemented"].map(str::to_owned))
        && mac.tokens.is_empty()
}

fn is_untouched_directive_struct(item_struct: &syn::ItemStruct) -> bool {
    matches!(item_struct.fields, syn::Fields::Unit)
}

fn collect_stale_directive_edits(
    parsed: &syn::File,
    existing_source: &str,
    directives_path: &Path,
    expected_sdl: &BTreeSet<&str>,
    expected_structs: &BTreeSet<&str>,
) -> Result<(Vec<Edit>, BTreeSet<String>), BuildError> {
    let mut present_structs = BTreeSet::new();
    let mut stale_struct_names = BTreeSet::new();
    let mut edits = Vec::new();

    for item in &parsed.items {
        let Item::Impl(item_impl) = item else {
            continue;
        };
        let Some(marker) = extract_field_directive_marker_name(item_impl) else {
            continue;
        };
        if expected_sdl.contains(marker.as_str()) {
            continue;
        }
        if !is_untouched_directive_impl_clean(item_impl) {
            return Err(BuildError::ResolverSource {
                path: directives_path.to_path_buf(),
                source: syn::Error::new(
                    item_impl.span(),
                    format!(
                        "Directive '@{marker}' was removed from SDL, but its FieldDirective implementation has been edited. Remove or migrate it manually."
                    ),
                ),
            });
        }
        edits.push(Edit {
            range: directive_item_range(existing_source, item_impl.span()),
            replacement: String::new(),
        });
        stale_struct_names.insert(crate::directives::directive_struct_name(&marker));
    }

    for item in &parsed.items {
        let Item::Struct(item_struct) = item else {
            continue;
        };
        let name = item_struct.ident.unraw().to_string();
        let is_stale =
            stale_struct_names.contains(&name) && !expected_structs.contains(name.as_str());
        if is_stale && is_untouched_directive_struct(item_struct) {
            edits.push(Edit {
                range: directive_item_range(existing_source, item_struct.span()),
                replacement: String::new(),
            });
        } else if !is_stale {
            present_structs.insert(name);
        }
    }

    Ok((edits, present_structs))
}

fn append_missing_directive_stubs(
    updated: &mut String,
    runtime_directives: &[crate::directives::RuntimeDirective],
    present_structs: &BTreeSet<String>,
) {
    let missing: Vec<_> = runtime_directives
        .iter()
        .filter(|d| !present_structs.contains(&d.struct_name))
        .collect();
    if missing.is_empty() {
        return;
    }
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    if !updated.trim().is_empty() {
        updated.push('\n');
    }
    updated.push_str(
        &missing
            .iter()
            .map(|d| render_directive_stub(d))
            .collect::<Vec<_>>()
            .join("\n"),
    );
}

fn reconcile_directives_source(
    root: &Path,
    entry_path: &Path,
    runtime_directives: &[crate::directives::RuntimeDirective],
    writes: &mut Vec<PlannedWrite>,
    watched_paths: &mut BTreeSet<PathBuf>,
) -> Result<(Option<PathBuf>, bool), BuildError> {
    let directory = if entry_path.ends_with("mod.rs") {
        entry_path.parent().unwrap_or(Path::new("")).to_owned()
    } else {
        entry_path.with_extension("")
    };
    let directives_path = directory.join("directives.rs");
    let existing = if source_exists(&directives_path)? {
        watched_paths.insert(directives_path.clone());
        read_existing(root, &directives_path)?
    } else {
        None
    };

    if runtime_directives.is_empty() && existing.is_none() {
        return Ok((None, false));
    }

    let dir_needed = if !source_exists(&directory)? {
        Some(directory.clone())
    } else {
        None
    };

    let Some(existing_source) = existing else {
        watched_paths.insert(directives_path.clone());
        let rendered = runtime_directives
            .iter()
            .map(render_directive_stub)
            .collect::<Vec<_>>()
            .join("\n");
        writes.push(PlannedWrite {
            path: directives_path,
            original: None,
            updated: Some(rendered),
            permissions: None,
        });
        return Ok((dir_needed, true));
    };

    let parsed =
        syn::parse_file(&existing_source).map_err(|source| BuildError::ResolverSource {
            path: directives_path.clone(),
            source,
        })?;

    let expected_sdl: BTreeSet<&str> = runtime_directives
        .iter()
        .map(|d| d.sdl_name.as_str())
        .collect();
    let expected_structs: BTreeSet<&str> = runtime_directives
        .iter()
        .map(|d| d.struct_name.as_str())
        .collect();
    let (edits, present_structs) = collect_stale_directive_edits(
        &parsed,
        &existing_source,
        &directives_path,
        &expected_sdl,
        &expected_structs,
    )?;

    let mut updated = if edits.is_empty() {
        existing_source.clone()
    } else {
        apply_edits(&existing_source, 0, proc_macro2::Span::call_site(), edits).map_err(
            |source| BuildError::ResolverSource {
                path: directives_path.clone(),
                source,
            },
        )?
    };
    append_missing_directive_stubs(&mut updated, runtime_directives, &present_structs);

    if runtime_directives.is_empty() && updated.trim().is_empty() {
        writes.push(PlannedWrite {
            path: directives_path,
            original: Some(existing_source),
            updated: None,
            permissions: None,
        });
        return Ok((None, false));
    }

    if updated != existing_source {
        writes.push(PlannedWrite {
            path: directives_path,
            original: Some(existing_source),
            updated: Some(updated),
            permissions: None,
        });
    }
    Ok((dir_needed, true))
}

fn reconcile_directives_entry_mod(entry_source: &str, present: bool) -> String {
    let Ok(parsed) = syn::parse_file(entry_source) else {
        return entry_source.to_owned();
    };
    let existing_mod = parsed.items.iter().find_map(|item| match item {
        Item::Mod(item_mod) if item_mod.ident == "directives" && item_mod.content.is_none() => {
            Some(item_mod)
        }
        _ => None,
    });
    match (present, existing_mod) {
        (true, None) => format!("pub mod directives;\n\n{entry_source}"),
        (false, Some(item_mod)) => {
            let range = directive_item_range(entry_source, item_mod.span());
            let mut updated = entry_source.to_owned();
            updated.replace_range(range, "");
            updated
        }
        _ => entry_source.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::ToTokens;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct ResolverFile {
        directory: std::path::PathBuf,
        path: std::path::PathBuf,
    }

    impl ResolverFile {
        fn new() -> Self {
            static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
            let directory = std::env::temp_dir().join(format!(
                "necrassrs-sync-unit-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&directory).unwrap();
            let path = directory.join("resolvers.rs");
            Self { directory, path }
        }

        fn synchronize(&self, sdl: &str) -> Result<(), BuildError> {
            let schema = Schema::parse_and_validate(sdl, "schema.graphql").unwrap();
            super::synchronize(&schema, &self.path)
        }

        fn read(&self) -> String {
            fs::read_to_string(&self.path).unwrap()
        }
    }

    impl Drop for ResolverFile {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.directory).unwrap();
        }
    }

    fn field_implementation_mut<'a>(
        ast: &'a mut syn::File,
        object: &str,
        field: &str,
    ) -> &'a mut syn::ItemImpl {
        ast.items
            .iter_mut()
            .find_map(|item| match item {
                Item::Impl(item)
                    if field_resolver_coordinate(item)
                        == Some((object.to_owned(), field.to_owned())) =>
                {
                    Some(item)
                }
                _ => None,
            })
            .unwrap()
    }

    fn field_output(source: &str, object: &str, field: &str) -> String {
        let ast = syn::parse_file(source).unwrap();
        field_output_in(&ast.items, object, field)
    }

    fn field_implementation_in<'a>(
        items: &'a [Item],
        object: &str,
        field: &str,
    ) -> Option<&'a syn::ItemImpl> {
        items.iter().find_map(|item| match item {
            Item::Impl(item)
                if field_resolver_coordinate(item)
                    == Some((object.to_owned(), field.to_owned())) =>
            {
                Some(item)
            }
            Item::Mod(module) => module
                .content
                .as_ref()
                .and_then(|(_, items)| field_implementation_in(items, object, field)),
            _ => None,
        })
    }

    fn field_output_in(items: &[Item], object: &str, field: &str) -> String {
        let implementation = field_implementation_in(items, object, field).unwrap();
        let output = implementation
            .items
            .iter()
            .find_map(|item| match item {
                syn::ImplItem::Type(item) if item.ident == "Output" => Some(&item.ty),
                _ => None,
            })
            .unwrap();
        quote!(#output).to_string()
    }

    fn mutate_resolve(source: &str, change: fn(&mut syn::ImplItemFn)) -> String {
        let mut ast = syn::parse_file(source).unwrap();
        let implementation = field_implementation_mut(&mut ast, "Query", "hello");
        let resolve = implementation
            .items
            .iter_mut()
            .find_map(|item| match item {
                syn::ImplItem::Fn(method) if method.sig.ident == "resolve" => Some(method),
                _ => None,
            })
            .unwrap();
        change(resolve);
        ast.to_token_stream().to_string()
    }

    fn duplicate_resolve(source: &str) -> String {
        let mut ast = syn::parse_file(source).unwrap();
        let implementation = field_implementation_mut(&mut ast, "Query", "hello");
        let resolve = implementation
            .items
            .iter()
            .find(|item| matches!(item, syn::ImplItem::Fn(method) if method.sig.ident == "resolve"))
            .unwrap()
            .clone();
        implementation.items.push(resolve);
        ast.to_token_stream().to_string()
    }

    fn write_external_resolver(file: &ResolverFile, relative_path: &str) -> std::path::PathBuf {
        let child = file.directory.join(relative_path);
        fs::create_dir_all(child.parent().unwrap()).unwrap();
        fs::write(
            &file.path,
            r#"
pub struct Query;

mod fields;

impl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}
"#,
        )
        .unwrap();
        fs::write(
            &child,
            r#"
impl<C: Sync> ::necrassrs::Resolver<crate::generated::fields::Query::hello, C>
    for super::Query
{
    type Output = ::std::string::String;

    async fn resolve(
        &self,
        _context: &C,
        _args: crate::generated::types::Query::hello::Args,
    ) -> ::core::result::Result<Self::Output, ::necrassrs::ResolverError> {
        /* retain this body */
        ::core::unimplemented!()
    }
}
"#,
        )
        .unwrap();
        child
    }

    fn write_nested_external_resolver(
        file: &ResolverFile,
        module_path: &str,
    ) -> std::path::PathBuf {
        let child = write_external_resolver(file, "resolvers/group/fields.rs");
        fs::write(&file.path, file.read().replace("mod fields;", "mod group;")).unwrap();
        fs::write(file.directory.join(module_path), "mod fields;\n").unwrap();
        fs::write(
            &child,
            fs::read_to_string(&child)
                .unwrap()
                .replace("for super::Query", "for super::super::Query"),
        )
        .unwrap();
        child
    }

    fn write_external_resolver_below_inline_module(file: &ResolverFile) -> std::path::PathBuf {
        let child = write_external_resolver(file, "resolvers/group/fields.rs");
        fs::write(
            &file.path,
            file.read()
                .replace("mod fields;", "mod group {\n    mod fields;\n}"),
        )
        .unwrap();
        fs::write(
            &child,
            fs::read_to_string(&child)
                .unwrap()
                .replace("for super::Query", "for super::super::Query"),
        )
        .unwrap();
        child
    }

    fn write_inline_resolver_below_external_module(file: &ResolverFile) -> std::path::PathBuf {
        let child = write_external_resolver(file, "resolvers/group.rs");
        fs::write(&file.path, file.read().replace("mod fields;", "mod group;")).unwrap();
        let source = fs::read_to_string(&child)
            .unwrap()
            .replace("for super::Query", "for super::super::Query");
        fs::write(&child, format!("mod fields {{\n{source}\n}}\n")).unwrap();
        child
    }

    fn assert_unsupported_module_syntax_is_rejected(declaration: &str, expected: &str) {
        let file = ResolverFile::new();
        let child = write_external_resolver(&file, "resolvers/fields.rs");
        let entry_source = file.read().replace("mod fields;", declaration);
        fs::write(&file.path, &entry_source).unwrap();
        let child_source = fs::read_to_string(&child).unwrap();

        let error = file
            .synchronize("type Query { hello: Int! }")
            .expect_err("unsupported module syntax unexpectedly succeeded");

        assert!(error.to_string().contains(expected), "{error}");
        assert_eq!(file.read(), entry_source);
        assert_eq!(fs::read_to_string(child).unwrap(), child_source);
    }

    fn assert_external_resolver_is_updated(file: &ResolverFile, child: &Path, receiver: &str) {
        file.synchronize("type Query { hello: Int! }").unwrap();

        let child_source = fs::read_to_string(child).unwrap();
        assert_eq!(field_output(&child_source, "Query", "hello"), "i32");
        assert!(child_source.contains("/* retain this body */"));
        assert!(child_source.contains(receiver));
        assert!(!file.read().contains("fields::Query::hello"));

        let entry_source = file.read();
        file.synchronize("type Query { hello: Int! }").unwrap();
        assert_eq!(fs::read_to_string(child).unwrap(), child_source);
        assert_eq!(file.read(), entry_source);
    }

    #[test]
    fn readable_rendering_preserves_existing_raw_receivers_and_user_source() {
        let file = ResolverFile::new();
        let sdl = "type Query { operator: Operator! } type Operator { name: String! }";
        file.synchronize(sdl).unwrap();
        let source = file
            .read()
            .replace(
                "pub struct Operator;",
                "pub struct Operator { pub state: u8 }",
            )
            .replace(
                "for self::Operator",
                "for self:: /* representation */ r#Operator",
            )
            .replace(
                "    async fn resolve(",
                "    #[allow(unused_variables)]\n    async fn resolve(",
            )
            .replace(
                "::core::unimplemented!()",
                "{ /* business logic */ ::core::unimplemented!() }",
            );
        fs::write(&file.path, &source).unwrap();
        file.synchronize(sdl).unwrap();
        assert_eq!(source, file.read());
    }

    #[test]
    fn collision_rendering_uses_absolute_paths_for_local_names_and_imports() {
        for declaration in [
            "pub struct String;",
            "use ::std::vec::Vec as String;",
            "use ::std::string::String;",
            "use super::*;",
        ] {
            let file = ResolverFile::new();
            fs::write(&file.path, format!(
                "{declaration}\npub struct Query;\nimpl<C: Sync> crate::generated::resolvers::QueryResolver<C> for Query {{}}\n"
            )).unwrap();
            file.synchronize("type Query { label: String! count: Int! }")
                .unwrap();
            assert_eq!(
                field_output(&file.read(), "Query", "label"),
                ":: std :: string :: String",
                "{declaration}"
            );
            if !declaration.contains('*') {
                assert_eq!(field_output(&file.read(), "Query", "count"), "i32");
            }
        }
    }

    #[test]
    fn collision_rendering_respects_impl_generic_names() {
        let file = ResolverFile::new();
        fs::write(&file.path, "pub struct Query;\nimpl<String: Sync> crate::generated::resolvers::QueryResolver<String> for Query {}\n").unwrap();
        file.synchronize("type Query { label: String! }").unwrap();
        assert_eq!(
            field_output(&file.read(), "Query", "label"),
            ":: std :: string :: String"
        );
        assert!(file.read().contains("_context: &String"));
    }

    #[test]
    fn collision_rendering_repairs_paths_when_sdl_adds_shadowing_types() {
        let file = ResolverFile::new();
        file.synchronize("type Query { values: [Int!] }").unwrap();
        let source = file.read().replace(
            "type Output = Option<Vec<i32>>;",
            "type Output = Option</* keep */ Vec<i32>>;",
        );
        fs::write(&file.path, &source).unwrap();
        let sdl = "type Query { values: [Int!] option: Option! vec: Vec! result: Result! sync: Sync! framework: necrassrs! } \
                   type Option { id: ID! } type Vec { id: ID! } type Result { id: ID! } type Sync { id: ID! } type necrassrs { id: ID! }";
        file.synchronize(sdl).unwrap();
        let updated = file.read();
        assert!(updated.contains("::core::option::Option</* keep */ ::std::vec::Vec<i32>>"));
        assert!(
            updated.contains("-> ::core::result::Result<Self::Output, ::necrassrs::ResolverError>")
        );
        assert!(
            updated.contains(
                "impl<C: ::core::marker::Sync> crate::generated::resolvers::QueryResolver"
            )
        );
        file.synchronize(sdl).unwrap();
        assert_eq!(updated, file.read());
    }

    #[test]
    fn collision_rendering_uses_the_destination_module_scope() {
        let file = ResolverFile::new();
        let child = write_external_resolver(&file, "resolvers/fields.rs");
        let source = fs::read_to_string(&child).unwrap();
        fs::write(&child, format!("pub struct Option;\n{source}")).unwrap();
        file.synchronize("type Query { hello: [String!] }").unwrap();
        assert_eq!(
            field_output(&fs::read_to_string(&child).unwrap(), "Query", "hello"),
            ":: core :: option :: Option < Vec < String > >"
        );
        assert!(
            fs::read_to_string(&child)
                .unwrap()
                .contains("/* retain this body */")
        );
    }

    #[test]
    fn readable_names_and_types_keep_keyword_escapes() {
        let file = ResolverFile::new();
        file.synchronize(
            "enum Status { OPEN } type Operator { id: ID! type: String! gen: String! match(flag: Boolean): String! } \
             type Query { operators: [Operator!]! statuses: [Status!] label: String! }",
        )
        .unwrap();
        let source = file.read();
        assert!(source.contains("pub struct Operator {"));
        assert!(source.contains("pub id: necrassrs::Id,"));
        assert!(source.contains("pub r#type: String,"));
        assert!(source.contains("pub r#gen: String,"));
        assert!(source.contains("fields::Operator::r#match"));
        assert!(!source.contains("fields::Operator::id"));
        assert!(!source.contains("fields::Operator::r#type"));
        assert!(!source.contains("fields::Operator::r#gen"));
        assert!(source.contains("type Output = Vec<self::Operator>;"));
        assert!(source.contains("type Output = Option<Vec<crate::generated::types::Status>>;"));
        assert!(source.contains("type Output = String;"));
        assert!(source.contains("-> Result<Self::Output, necrassrs::ResolverError>"));
        file.synchronize(
            "enum Status { OPEN } type Operator { id: ID! type: String! gen: String! match(flag: Boolean): String! } \
             type Query { operators: [Operator!]! statuses: [Status!] label: String! }",
        )
        .unwrap();
        assert_eq!(source, file.read());
    }

    #[test]
    fn rejects_removing_application_written_resolver_before_writing() {
        let file = ResolverFile::new();
        let child = write_external_resolver(&file, "resolvers/fields.rs");
        let child_source = fs::read_to_string(&child).unwrap().replace(
            "/* retain this body */\n        ::core::unimplemented!()",
            "Ok(String::from(\"hello\"))",
        );
        fs::write(&child, &child_source).unwrap();
        let entry_source = file.read();

        let error = file
            .synchronize("type Query { added: String! }")
            .expect_err("application-written resolver was removed");

        assert!(
            matches!(&error, BuildError::ResolverSource { path, .. } if path == &child),
            "{error}"
        );
        assert!(error.to_string().contains("Query.hello"), "{error}");
        assert_eq!(file.read(), entry_source);
        assert_eq!(fs::read_to_string(child).unwrap(), child_source);
    }

    #[test]
    fn rejects_removing_a_comment_modified_stub_before_writing() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! old: String! }")
            .unwrap();
        let mut source = file.read();
        let ast = syn::parse_file(&source).unwrap();
        let implementation = field_implementation_in(&ast.items, "Query", "old").unwrap();
        let range = implementation.span().byte_range();
        let offset = source[range.clone()]
            .find("::core::unimplemented!()")
            .unwrap();
        source.insert_str(
            range.start + offset,
            "/* keep this explanation */\n        ",
        );
        fs::write(&file.path, &source).unwrap();

        let error = file
            .synchronize("type Query { hello: String! }")
            .expect_err("comment-modified stub was removed");

        assert!(error.to_string().contains("Query.old"), "{error}");
        assert_eq!(file.read(), source);
    }

    #[test]
    fn rejects_removing_a_modified_root_marker_before_writing() {
        let marker =
            "impl<C: Sync> crate::generated::resolvers::MutationResolver<C> for self::Mutation {}";
        for replacement in [
            "impl<C: Sync> crate::generated::resolvers::MutationResolver<C> for Mutation {}",
            "impl<C: Sync + Send> crate::generated::resolvers::MutationResolver<C> for self::Mutation {}",
            "impl<C: Sync> crate::generated::resolvers::MutationResolver<C> for self::Mutation { /* keep */ }",
        ] {
            let file = ResolverFile::new();
            file.synchronize(
                "schema { query: Query mutation: Mutation } type Query { hello: String! } type Mutation { update: String! }",
            )
            .unwrap();
            let source = file.read().replace(marker, replacement);
            assert_ne!(source, file.read());
            fs::write(&file.path, &source).unwrap();

            let error = file
                .synchronize("type Query { hello: String! }")
                .expect_err("modified root marker was removed");

            assert!(
                error.to_string().contains(
                    "Cannot remove an application-written root resolver marker automatically"
                ),
                "{error}"
            );
            assert_eq!(file.read(), source);
        }
    }

    #[test]
    fn rejects_removing_an_argument_used_by_a_retained_body() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello(name: String!): String! }")
            .unwrap();
        let source = mutate_resolve(&file.read(), |resolve| {
            resolve.block = syn::parse_quote!({ Ok(_args.name) });
        });
        fs::write(&file.path, &source).unwrap();

        let error = file
            .synchronize("type Query { hello: String! }")
            .expect_err("used resolver argument was removed");

        let message = error.to_string();
        assert!(message.contains("Query.hello"), "{error}");
        assert!(message.contains("name"), "{error}");
        assert_eq!(file.read(), source);
    }

    #[test]
    fn creates_resolvers_and_preserves_unchanged_source() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! }").unwrap();
        let source = file.read();
        let ast = syn::parse_file(&source).unwrap();
        assert!(matches!(&ast.items[0], Item::Struct(item) if item.ident == "Query"));
        assert!(source.contains("fields::Query::hello"));
        assert!(source.contains("async fn resolve"));
        assert!(source.contains("unimplemented"));

        file.synchronize("type Query { hello: String! }").unwrap();
        assert_eq!(file.read(), source);
    }

    #[test]
    fn updates_resolver_moved_to_reachable_external_module_in_place() {
        let file = ResolverFile::new();
        let child = write_external_resolver(&file, "resolvers/fields.rs");
        assert_external_resolver_is_updated(&file, &child, "for super::Query");
    }

    #[test]
    fn updates_resolver_moved_to_reachable_mod_rs_module_in_place() {
        let file = ResolverFile::new();
        let child = write_external_resolver(&file, "resolvers/fields/mod.rs");
        assert_external_resolver_is_updated(&file, &child, "for super::Query");
    }

    #[test]
    fn updates_resolver_moved_to_reachable_nested_external_module_in_place() {
        let file = ResolverFile::new();
        let child = write_nested_external_resolver(&file, "resolvers/group.rs");
        assert_external_resolver_is_updated(&file, &child, "for super::super::Query");
    }

    #[test]
    fn updates_resolver_moved_below_reachable_nested_mod_rs_module_in_place() {
        let file = ResolverFile::new();
        let child = write_nested_external_resolver(&file, "resolvers/group/mod.rs");
        assert_external_resolver_is_updated(&file, &child, "for super::super::Query");
    }

    #[test]
    fn updates_resolver_moved_below_reachable_inline_module_in_place() {
        let file = ResolverFile::new();
        let child = write_external_resolver_below_inline_module(&file);
        assert_external_resolver_is_updated(&file, &child, "for super::super::Query");
    }

    #[test]
    fn updates_resolver_moved_into_inline_module_in_reachable_external_file() {
        let file = ResolverFile::new();
        let child = write_inline_resolver_below_external_module(&file);
        assert_external_resolver_is_updated(&file, &child, "for super::super::Query");
    }

    #[test]
    fn rejects_path_overridden_module_before_writing() {
        let file = ResolverFile::new();
        let conventional = write_external_resolver(&file, "resolvers/fields.rs");
        let entry_source = file
            .read()
            .replace("mod fields;", "#[path = \"custom_fields.rs\"]\nmod fields;");
        fs::write(&file.path, &entry_source).unwrap();
        let conventional_source = fs::read_to_string(&conventional).unwrap();
        let custom = file.directory.join("custom_fields.rs");
        fs::write(&custom, &conventional_source).unwrap();

        let error = file
            .synchronize("type Query { hello: Int! }")
            .expect_err("#[path] module unexpectedly succeeded");

        assert!(error.to_string().contains("#[path]"), "{error}");
        assert_eq!(file.read(), entry_source);
        assert_eq!(
            fs::read_to_string(conventional).unwrap(),
            conventional_source
        );
        assert_eq!(fs::read_to_string(custom).unwrap(), conventional_source);
    }

    #[test]
    fn rejects_cfg_gated_module_before_writing() {
        assert_unsupported_module_syntax_is_rejected("#[cfg(any())]\nmod fields;", "#[cfg]");
    }

    #[test]
    fn ignores_cfg_test_inline_modules_during_discovery() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! }").unwrap();
        let source = format!(
            "{}\n#[cfg(test)]\nmod tests {{\n    resolver_modules!();\n}}\n",
            file.read()
        );
        fs::write(&file.path, &source).unwrap();

        file.synchronize("type Query { hello: String! }").unwrap();

        assert_eq!(file.read(), source);
    }

    #[test]
    fn rejects_cfg_attr_overridden_module_before_writing() {
        assert_unsupported_module_syntax_is_rejected(
            "#[cfg_attr(all(), path = \"custom_fields.rs\")]\nmod fields;",
            "#[cfg_attr]",
        );
    }

    #[test]
    fn rejects_included_resolvers_before_writing() {
        assert_unsupported_module_syntax_is_rejected(
            "include!(\"resolvers/fields.rs\");",
            "include!",
        );
    }

    #[test]
    fn rejects_macro_created_modules_before_writing() {
        assert_unsupported_module_syntax_is_rejected("resolver_modules!();", "resolver_modules!");
    }

    #[test]
    fn reports_both_conventional_paths_for_a_missing_module() {
        let file = ResolverFile::new();
        fs::write(
            &file.path,
            r#"
pub struct Query;

mod fields;

impl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}
"#,
        )
        .unwrap();
        let entry_source = file.read();

        let error = file
            .synchronize("type Query { hello: String! }")
            .expect_err("missing resolver module unexpectedly succeeded");
        let message = error.to_string();

        assert!(
            matches!(&error, BuildError::ResolverSource { path, .. } if path == &file.path),
            "{error}"
        );
        assert!(
            message.contains(
                &file
                    .directory
                    .join("resolvers/fields.rs")
                    .display()
                    .to_string()
            ),
            "{error}"
        );
        assert!(
            message.contains(
                &file
                    .directory
                    .join("resolvers/fields/mod.rs")
                    .display()
                    .to_string()
            ),
            "{error}"
        );
        assert_eq!(file.read(), entry_source);
    }

    #[test]
    fn reports_all_duplicate_resolver_locations_before_writing() {
        let file = ResolverFile::new();
        let first = write_external_resolver(&file, "resolvers/fields.rs");
        let entry_source = file
            .read()
            .replace("mod fields;", "mod fields;\nmod other;");
        fs::write(&file.path, &entry_source).unwrap();
        let first_source = fs::read_to_string(&first).unwrap();
        let second = file.directory.join("resolvers/other.rs");
        fs::write(&second, &first_source).unwrap();

        let error = file
            .synchronize("type Query { hello: Int! }")
            .expect_err("duplicate resolver implementations unexpectedly succeeded");
        let message = error.to_string();

        assert!(message.contains(&first.display().to_string()), "{error}");
        assert!(message.contains(&second.display().to_string()), "{error}");
        assert_eq!(file.read(), entry_source);
        assert_eq!(fs::read_to_string(first).unwrap(), first_source);
        assert_eq!(fs::read_to_string(second).unwrap(), first_source);
    }

    #[test]
    fn rediscovers_a_scaffolded_resolver_after_it_is_moved() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! }").unwrap();
        let source = file.read();
        let ast = syn::parse_file(&source).unwrap();
        let implementation = field_implementation_in(&ast.items, "Query", "hello").unwrap();
        let range = implementation.span().byte_range();
        let child_source = source[range.clone()].replace("for self::Query", "for super::Query");
        let mut entry_source = source;
        entry_source.replace_range(range, "mod fields;");
        fs::write(&file.path, &entry_source).unwrap();
        let child = file.directory.join("resolvers/fields.rs");
        fs::create_dir_all(child.parent().unwrap()).unwrap();
        fs::write(&child, child_source).unwrap();

        file.synchronize("type Query { hello: Int! }").unwrap();

        assert_eq!(
            field_output(&fs::read_to_string(&child).unwrap(), "Query", "hello"),
            "i32"
        );
        assert!(
            field_implementation_in(
                &syn::parse_file(&file.read()).unwrap().items,
                "Query",
                "hello"
            )
            .is_none()
        );
        let updated_entry = file.read();
        let updated_child = fs::read_to_string(&child).unwrap();
        file.synchronize("type Query { hello: Int! }").unwrap();
        assert_eq!(file.read(), updated_entry);
        assert_eq!(fs::read_to_string(child).unwrap(), updated_child);
    }

    #[test]
    fn ignores_unreachable_rust_files() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! }").unwrap();
        let unreachable = file.directory.join("unreachable.rs");
        fs::write(&unreachable, "not valid Rust source").unwrap();

        file.synchronize("type Query { hello: Int! }").unwrap();

        assert_eq!(
            fs::read_to_string(unreachable).unwrap(),
            "not valid Rust source"
        );
        assert_eq!(field_output(&file.read(), "Query", "hello"), "i32");
    }

    #[test]
    fn does_not_claim_alias_or_glob_resolver_traits() {
        let cases = [
            (
                "use ::necrassrs::Resolver as FieldResolver;",
                "FieldResolver",
            ),
            ("use ::necrassrs::*;", "Resolver"),
        ];
        for (import, trait_name) in cases {
            let file = ResolverFile::new();
            file.synchronize("type Query { hello: String! }").unwrap();
            let source = file.read();
            let aliased = source.replacen(
                "necrassrs::Resolver<crate::generated::fields",
                &format!("{trait_name}<crate::generated::fields"),
                1,
            );
            assert_ne!(aliased, source);
            fs::write(&file.path, format!("{import}\n{aliased}")).unwrap();

            file.synchronize("type Query { hello: String! }").unwrap();

            let updated = file.read();
            let exact_matches = syn::parse_file(&updated)
                .unwrap()
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Impl(implementation) => field_resolver_coordinate(implementation),
                    _ => None,
                })
                .filter(|coordinate| coordinate == &("Query".to_owned(), "hello".to_owned()))
                .count();
            assert_eq!(exact_matches, 1);
            assert_eq!(updated.matches("type Output").count(), 2);
            file.synchronize("type Query { hello: String! }").unwrap();
            assert_eq!(file.read(), updated);
        }
    }

    #[test]
    fn rejects_ambiguous_conventional_module_paths_before_writing() {
        let file = ResolverFile::new();
        let module_file = write_external_resolver(&file, "resolvers/fields.rs");
        let module_source = fs::read_to_string(&module_file).unwrap();
        let mod_file = file.directory.join("resolvers/fields/mod.rs");
        fs::create_dir_all(mod_file.parent().unwrap()).unwrap();
        fs::write(&mod_file, &module_source).unwrap();
        let entry_source = file.read();

        let error = file
            .synchronize("type Query { hello: Int! }")
            .expect_err("ambiguous module paths unexpectedly succeeded");
        let message = error.to_string();

        assert!(
            message.contains(&module_file.display().to_string()),
            "{error}"
        );
        assert!(message.contains(&mod_file.display().to_string()), "{error}");
        assert_eq!(file.read(), entry_source);
        assert_eq!(fs::read_to_string(module_file).unwrap(), module_source);
        assert_eq!(fs::read_to_string(mod_file).unwrap(), module_source);
    }

    #[test]
    fn updates_multiple_resolver_files_from_one_plan() {
        let file = ResolverFile::new();
        let first = write_external_resolver(&file, "resolvers/first.rs");
        let entry_source = file
            .read()
            .replace("mod fields;", "mod first;\nmod second;");
        fs::write(&file.path, &entry_source).unwrap();
        let first_source = fs::read_to_string(&first).unwrap();
        let second = file.directory.join("resolvers/second.rs");
        let second_source = first_source.replace("hello", "goodbye");
        fs::write(&second, &second_source).unwrap();

        file.synchronize("type Query { hello: Int! goodbye: Int! }")
            .unwrap();

        let first_updated = fs::read_to_string(&first).unwrap();
        let second_updated = fs::read_to_string(&second).unwrap();
        assert_eq!(field_output(&first_updated, "Query", "hello"), "i32");
        assert_eq!(field_output(&second_updated, "Query", "goodbye"), "i32");
        assert!(first_updated.contains("/* retain this body */"));
        assert!(second_updated.contains("/* retain this body */"));
        assert_eq!(file.read(), entry_source);
        file.synchronize("type Query { hello: Int! goodbye: Int! }")
            .unwrap();
        assert_eq!(fs::read_to_string(first).unwrap(), first_updated);
        assert_eq!(fs::read_to_string(second).unwrap(), second_updated);
    }

    #[test]
    fn rolls_back_applied_files_when_commit_fails() {
        let file = ResolverFile::new();
        let first = file.directory.join("first.rs");
        let created = file.directory.join("created.rs");
        let third = file.directory.join("third.rs");
        fs::write(&first, "first original").unwrap();
        fs::write(&third, "third original").unwrap();
        let writes = vec![
            PlannedWrite {
                path: first.clone(),
                original: Some("first original".to_owned()),
                updated: Some("first updated".to_owned()),
                permissions: None,
            },
            PlannedWrite {
                path: created.clone(),
                original: None,
                updated: Some("created".to_owned()),
                permissions: None,
            },
            PlannedWrite {
                path: third.clone(),
                original: Some("third original".to_owned()),
                updated: Some("third updated".to_owned()),
                permissions: None,
            },
        ];
        let mut attempts = 0;

        let error = commit_writes_with(
            &file.directory,
            writes,
            |path, source, _| {
                attempts += 1;
                if attempts == 3 {
                    Err(std::io::Error::other("injected commit failure"))
                } else {
                    fs::write(path, source)
                }
            },
            |path| fs::remove_file(path),
        )
        .expect_err("injected commit failure unexpectedly succeeded");

        assert!(error.to_string().contains("injected commit failure"));
        assert_eq!(fs::read_to_string(first).unwrap(), "first original");
        assert!(!created.exists());
        assert_eq!(fs::read_to_string(third).unwrap(), "third original");
    }

    #[test]
    fn rolls_back_deleted_file_when_later_commit_fails() {
        let file = ResolverFile::new();
        let deleted = file.directory.join("deleted.rs");
        let failing = file.directory.join("failing.rs");
        fs::write(&deleted, "deleted original").unwrap();
        fs::write(&failing, "failing original").unwrap();
        let writes = vec![
            PlannedWrite {
                path: deleted.clone(),
                original: Some("deleted original".to_owned()),
                updated: None,
                permissions: None,
            },
            PlannedWrite {
                path: failing.clone(),
                original: Some("failing original".to_owned()),
                updated: Some("failing updated".to_owned()),
                permissions: None,
            },
        ];
        let mut attempts = 0;

        let error = commit_writes_with(
            &file.directory,
            writes,
            |path, source, _| {
                attempts += 1;
                if attempts == 1 {
                    Err(std::io::Error::other("injected commit failure"))
                } else {
                    fs::write(path, source)
                }
            },
            |path| fs::remove_file(path),
        )
        .expect_err("injected commit failure unexpectedly succeeded");

        assert!(error.to_string().contains("injected commit failure"));
        assert_eq!(fs::read_to_string(deleted).unwrap(), "deleted original");
        assert_eq!(fs::read_to_string(failing).unwrap(), "failing original");
    }

    #[test]
    fn detects_source_changes_before_each_replacement() {
        let file = ResolverFile::new();
        let first = file.directory.join("first.rs");
        let second = file.directory.join("second.rs");
        fs::write(&first, "first original").unwrap();
        fs::write(&second, "second original").unwrap();
        let writes = vec![
            PlannedWrite {
                path: first.clone(),
                original: Some("first original".to_owned()),
                updated: Some("first updated".to_owned()),
                permissions: None,
            },
            PlannedWrite {
                path: second.clone(),
                original: Some("second original".to_owned()),
                updated: Some("second updated".to_owned()),
                permissions: None,
            },
        ];
        let mut attempts = 0;

        let error = commit_writes_with(
            &file.directory,
            writes,
            |path, source, _| {
                attempts += 1;
                fs::write(path, source)?;
                if attempts == 1 {
                    fs::write(&second, "second concurrent edit")?;
                }
                Ok(())
            },
            |path| fs::remove_file(path),
        )
        .expect_err("concurrent source change was overwritten");

        assert!(
            error.to_string().contains("changed during synchronization"),
            "{error}"
        );
        assert_eq!(fs::read_to_string(first).unwrap(), "first original");
        assert_eq!(
            fs::read_to_string(second).unwrap(),
            "second concurrent edit"
        );
    }

    #[test]
    fn does_not_rollback_over_a_concurrent_source_change() {
        let file = ResolverFile::new();
        let first = file.directory.join("first.rs");
        let second = file.directory.join("second.rs");
        fs::write(&first, "first original").unwrap();
        fs::write(&second, "second original").unwrap();
        let writes = vec![
            PlannedWrite {
                path: first.clone(),
                original: Some("first original".to_owned()),
                updated: Some("first updated".to_owned()),
                permissions: None,
            },
            PlannedWrite {
                path: second.clone(),
                original: Some("second original".to_owned()),
                updated: Some("second updated".to_owned()),
                permissions: None,
            },
        ];
        let mut attempts = 0;

        let error = commit_writes_with(
            &file.directory,
            writes,
            |path, source, _| {
                attempts += 1;
                if attempts == 2 {
                    fs::write(&first, "first concurrent edit")?;
                    Err(std::io::Error::other("injected commit failure"))
                } else {
                    fs::write(path, source)
                }
            },
            |path| fs::remove_file(path),
        )
        .expect_err("injected commit failure unexpectedly succeeded");

        let message = error.to_string();
        assert!(message.contains("injected commit failure"), "{error}");
        assert!(message.contains("changed during rollback"), "{error}");
        assert_eq!(fs::read_to_string(first).unwrap(), "first concurrent edit");
        assert_eq!(fs::read_to_string(second).unwrap(), "second original");
    }

    #[test]
    fn does_not_replace_destination_when_staging_fails() {
        let file = ResolverFile::new();
        let target = file.directory.join("target.rs");
        fs::write(&target, "original").unwrap();
        let mut staged_path = None;
        let mut replacement_attempted = false;

        let error = replace_file_with(
            &target,
            "updated",
            None,
            |staged: &Path, file: &mut fs::File, source: &str| {
                staged_path = Some(staged.to_owned());
                std::io::Write::write_all(file, &source.as_bytes()[..3])?;
                Err(std::io::Error::other("injected staging failure"))
            },
            |_: &Path, _: &Path| {
                replacement_attempted = true;
                Ok(())
            },
        )
        .expect_err("injected staging failure unexpectedly succeeded");

        assert!(error.to_string().contains("injected staging failure"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "original");
        assert!(!replacement_attempted);
        let staged_path = staged_path.expect("no staging path was provided");
        assert_eq!(staged_path.parent(), target.parent());
        assert_ne!(staged_path, target);
        assert!(!staged_path.exists());
    }

    #[test]
    fn reports_commit_and_rollback_failures() {
        let file = ResolverFile::new();
        let first = file.directory.join("first.rs");
        let second = file.directory.join("second.rs");
        let third = file.directory.join("third.rs");
        fs::write(&first, "first original").unwrap();
        fs::write(&second, "second original").unwrap();
        fs::write(&third, "third original").unwrap();
        let writes = vec![
            PlannedWrite {
                path: first.clone(),
                original: Some("first original".to_owned()),
                updated: Some("first updated".to_owned()),
                permissions: None,
            },
            PlannedWrite {
                path: second.clone(),
                original: Some("second original".to_owned()),
                updated: Some("second updated".to_owned()),
                permissions: None,
            },
            PlannedWrite {
                path: third.clone(),
                original: Some("third original".to_owned()),
                updated: Some("third updated".to_owned()),
                permissions: None,
            },
        ];
        let mut attempts = 0;

        let error = commit_writes_with(
            &file.directory,
            writes,
            |path, source, _| {
                attempts += 1;
                match attempts {
                    3 => Err(std::io::Error::other("injected commit failure")),
                    4 => Err(std::io::Error::other("injected rollback failure")),
                    _ => fs::write(path, source),
                }
            },
            |path| fs::remove_file(path),
        )
        .expect_err("injected failures unexpectedly succeeded");
        let message = error.to_string();

        assert!(message.contains("injected commit failure"), "{error}");
        assert!(message.contains("injected rollback failure"), "{error}");
        assert_eq!(fs::read_to_string(first).unwrap(), "first original");
        assert_eq!(fs::read_to_string(second).unwrap(), "second updated");
        assert_eq!(fs::read_to_string(third).unwrap(), "third original");
    }

    #[test]
    fn rejects_cycle_forming_module_paths_before_writing() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! }").unwrap();
        let source = format!("#[path = \"resolvers.rs\"]\nmod cycle;\n{}", file.read());
        fs::write(&file.path, &source).unwrap();

        let error = file
            .synchronize("type Query { hello: String! }")
            .expect_err("module cycle unexpectedly succeeded");

        assert!(error.to_string().contains("#[path]"), "{error}");
        assert_eq!(file.read(), source);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_external_modules_before_writing() {
        use std::os::unix::fs::symlink;

        let file = ResolverFile::new();
        let child = write_external_resolver(&file, "resolvers/fields.rs");
        let child_source = fs::read_to_string(&child).unwrap();
        fs::remove_file(&child).unwrap();
        let target = file.directory.join("target.rs");
        fs::write(&target, &child_source).unwrap();
        symlink(&target, &child).unwrap();
        let entry_source = file.read();

        assert!(matches!(
            file.synchronize("type Query { hello: Int! }"),
            Err(BuildError::Io { path, .. }) if path == child
        ));
        assert_eq!(file.read(), entry_source);
        assert_eq!(fs::read_to_string(target).unwrap(), child_source);
    }

    #[cfg(unix)]
    #[test]
    fn rejects_external_modules_behind_symlinked_ancestors() {
        use std::os::unix::fs::symlink;

        let file = ResolverFile::new();
        let child = write_external_resolver(&file, "resolvers/a/b/fields.rs");
        let child_source = fs::read_to_string(&child).unwrap();
        let entry_source = r#"
pub struct Query;

mod a {
    mod b {
        mod fields;
    }
}

impl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}
"#;
        fs::write(&file.path, entry_source).unwrap();

        // Control: through real directories the nested module is rewritten.
        file.synchronize("type Query { hello: Int! }").unwrap();
        assert_ne!(fs::read_to_string(&child).unwrap(), child_source);

        // Move the nested tree outside the resolver directory and link to it.
        fs::write(&child, &child_source).unwrap();
        fs::write(&file.path, entry_source).unwrap();
        let outside = file.directory.join("outside");
        fs::rename(file.directory.join("resolvers/a"), &outside).unwrap();
        symlink(&outside, file.directory.join("resolvers/a")).unwrap();
        let target = outside.join("b/fields.rs");

        assert!(matches!(
            file.synchronize("type Query { hello: Int! }"),
            Err(BuildError::Io { path, .. }) if path == child
        ));
        assert_eq!(file.read(), entry_source);
        assert_eq!(fs::read_to_string(target).unwrap(), child_source);
    }

    #[test]
    fn updates_resolver_moved_to_reachable_inline_module_in_place() {
        let file = ResolverFile::new();
        fs::write(
            &file.path,
            r#"
pub struct Query;

mod fields {
    impl<C: Sync> ::necrassrs::Resolver<crate::generated::fields::Query::hello, C>
        for super::Query
    {
        type Output = ::std::string::String;

        async fn resolve(
            &self,
            _context: &C,
            _args: crate::generated::types::Query::hello::Args,
        ) -> ::core::result::Result<Self::Output, ::necrassrs::ResolverError> {
            /* retain this body */
            ::core::unimplemented!()
        }
    }
}

impl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}
"#,
        )
        .unwrap();

        file.synchronize("type Query { hello: Int! }").unwrap();

        let source = file.read();
        let ast = syn::parse_file(&source).unwrap();
        let inline_items = ast
            .items
            .iter()
            .find_map(|item| match item {
                Item::Mod(module) if module.ident == "fields" => {
                    module.content.as_ref().map(|(_, items)| items)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(field_output_in(inline_items, "Query", "hello"), "i32");
        assert!(source.contains("/* retain this body */"));
        assert!(source.contains("for super::Query"));
        assert!(!ast.items.iter().any(|item| {
            matches!(item, Item::Impl(implementation)
                if field_resolver_coordinate(implementation)
                    == Some(("Query".to_owned(), "hello".to_owned())))
        }));

        file.synchronize("type Query { hello: Int! }").unwrap();
        assert_eq!(file.read(), source);
    }

    #[test]
    fn updates_resolver_moved_to_reachable_nested_inline_module_in_place() {
        let file = ResolverFile::new();
        fs::write(
            &file.path,
            r#"
pub struct Query;

mod group {
    mod fields {
        impl<C: Sync> ::necrassrs::Resolver<crate::generated::fields::Query::hello, C>
            for super::super::Query
        {
            type Output = ::std::string::String;

            async fn resolve(
                &self,
                _context: &C,
                _args: crate::generated::types::Query::hello::Args,
            ) -> ::core::result::Result<Self::Output, ::necrassrs::ResolverError> {
                /* retain this body */
                ::core::unimplemented!()
            }
        }
    }
}

impl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}
"#,
        )
        .unwrap();

        file.synchronize("type Query { hello: Int! }").unwrap();

        let source = file.read();
        let ast = syn::parse_file(&source).unwrap();
        let group_items = ast
            .items
            .iter()
            .find_map(|item| match item {
                Item::Mod(module) if module.ident == "group" => {
                    module.content.as_ref().map(|(_, items)| items)
                }
                _ => None,
            })
            .unwrap();
        let inline_items = group_items
            .iter()
            .find_map(|item| match item {
                Item::Mod(module) if module.ident == "fields" => {
                    module.content.as_ref().map(|(_, items)| items)
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(field_output_in(inline_items, "Query", "hello"), "i32");
        assert!(source.contains("/* retain this body */"));
        assert!(source.contains("for super::super::Query"));
        assert!(!ast.items.iter().any(|item| {
            matches!(item, Item::Impl(implementation)
                if field_resolver_coordinate(implementation)
                    == Some(("Query".to_owned(), "hello".to_owned())))
        }));

        file.synchronize("type Query { hello: Int! }").unwrap();
        assert_eq!(file.read(), source);
    }

    #[test]
    fn whitespace_only_source_bootstraps_resolvers() {
        let file = ResolverFile::new();
        fs::write(&file.path, "  \n\t\n").unwrap();

        file.synchronize("type Query { hello: String! }").unwrap();

        let source = file.read();
        assert!(source.contains("QueryResolver<C> for self::Query {}"));
        assert!(source.contains("fields::Query::hello"));
    }

    #[test]
    fn custom_query_root_and_context_drive_query_field_resolvers() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! }").unwrap();
        let source = file
            .read()
            .replacen(
                "pub struct Query;",
                "pub struct AppContext;\npub struct AppQuery;",
                1,
            )
            .replace(
                "impl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}",
                "impl crate::generated::resolvers::QueryResolver<AppContext> for self::AppQuery {}",
            )
            .replacen(
                "::core::unimplemented!()",
                "{ Ok(::std::string::String::from(\"retained\")) }",
                1,
            );
        syn::parse_file(&source).unwrap();
        fs::write(&file.path, source).unwrap();

        file.synchronize("type Query { hello: String! extra: String! }")
            .unwrap();

        let source = file.read();
        let ast = syn::parse_file(&source).unwrap();
        for field in ["hello", "extra"] {
            let implementation = ast
                .items
                .iter()
                .find_map(|item| match item {
                    Item::Impl(item)
                        if field_resolver_coordinate(item)
                            == Some(("Query".to_owned(), field.to_owned())) =>
                    {
                        Some(item)
                    }
                    _ => None,
                })
                .unwrap();
            let receiver = &implementation.self_ty;
            assert_eq!(quote!(#receiver).to_string(), "self :: AppQuery");
            let resolve = implementation
                .items
                .iter()
                .find_map(|item| match item {
                    syn::ImplItem::Fn(method) if method.sig.ident == "resolve" => Some(method),
                    _ => None,
                })
                .unwrap();
            if field == "hello" {
                assert!(
                    resolve
                        .block
                        .to_token_stream()
                        .to_string()
                        .contains("retained")
                );
            } else {
                assert!(
                    quote!(#resolve)
                        .to_string()
                        .contains("_context : & AppContext")
                );
            }
        }
        let marker = query_resolver_implementation(
            &ast,
            &syn::parse_quote!(Query),
            &syn::parse_quote!(QueryResolver),
        )
        .unwrap();
        let receiver = &marker.self_ty;
        let context = resolver_context(marker).unwrap();
        assert_eq!(quote!(#receiver).to_string(), "self :: AppQuery");
        assert_eq!(quote!(#context).to_string(), "AppContext");
    }

    #[test]
    fn adds_and_removes_field_resolvers_without_rewriting_retained_code() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! old: String! }")
            .unwrap();
        let source = file.read().replacen(
            "::core::unimplemented!()",
            "{ /* retain this comment */ Ok(String::from(\"hello\")) }",
            1,
        );
        fs::write(&file.path, &source).unwrap();

        file.synchronize("type Query { hello: String! added: String! }")
            .unwrap();
        let updated = file.read();
        assert!(updated.contains("/* retain this comment */"));
        assert!(updated.contains("fields::Query::added"));
        assert!(!updated.contains("fields::Query::old"));
        syn::parse_file(&updated).unwrap();
    }

    #[test]
    fn source_prefixes_do_not_shift_edits() {
        for prefix in ["\u{feff}", "#!/usr/bin/env rust-script\n"] {
            let file = ResolverFile::new();
            file.synchronize("type Query { hello: String! }").unwrap();
            let source = format!("{prefix}{}", file.read());
            fs::write(&file.path, &source).unwrap();
            file.synchronize("type Query { hello: String! added: String! }")
                .unwrap();
            let updated = file.read();
            assert!(updated.starts_with(prefix));
            assert!(updated.contains("fields::Query::hello"));
            assert!(updated.contains("fields::Query::added"));
        }
    }

    #[test]
    fn added_field_resolver_uses_the_existing_context_type() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! }").unwrap();
        let source = file.read().replace(
            "QueryResolver<C> for self::Query",
            "QueryResolver<AppContext> for self::Query",
        );
        fs::write(&file.path, source).unwrap();

        file.synchronize("type Query { hello: String! added: String! }")
            .unwrap();
        let ast = syn::parse_file(&file.read()).unwrap();
        let implementation = ast
            .items
            .iter()
            .find_map(|item| match item {
                Item::Impl(item)
                    if field_resolver_coordinate(item)
                        == Some(("Query".to_owned(), "added".to_owned())) =>
                {
                    Some(item)
                }
                _ => None,
            })
            .unwrap();
        let added = implementation
            .items
            .iter()
            .find_map(|item| match item {
                syn::ImplItem::Fn(method) if method.sig.ident == "resolve" => Some(method),
                _ => None,
            })
            .unwrap();
        let context = &added.sig.inputs[1];
        assert_eq!(quote!(#context).to_string(), "_context : & AppContext");
    }

    #[test]
    fn updates_field_output_shapes_without_rewriting_the_body() {
        let file = ResolverFile::new();
        file.synchronize("type Query { value: String! }").unwrap();
        let source = file.read().replacen(
            "::core::unimplemented!()",
            "{ /* retain this body */ ::core::unimplemented!() }",
            1,
        );
        fs::write(&file.path, source).unwrap();

        for (sdl, expected) in [
            ("type Query { value: String }", "Option < String >"),
            ("type Query { value: [String!]! }", "Vec < String >"),
            (
                "type Query { value: User! } type User { name: String! }",
                "self :: User",
            ),
            ("type Query { value: Int! }", "i32"),
        ] {
            file.synchronize(sdl).unwrap();
            let source = file.read();
            let ast = syn::parse_file(&source).unwrap();
            let implementation = ast
                .items
                .iter()
                .filter_map(|item| match item {
                    Item::Impl(item)
                        if field_resolver_coordinate(item)
                            == Some(("Query".to_owned(), "value".to_owned())) =>
                    {
                        Some(item)
                    }
                    _ => None,
                })
                .next()
                .unwrap();
            let output = implementation
                .items
                .iter()
                .find_map(|item| match item {
                    syn::ImplItem::Type(item) if item.ident == "Output" => Some(&item.ty),
                    _ => None,
                })
                .unwrap();

            assert_eq!(quote!(#output).to_string(), expected, "{sdl}");
            assert!(source.contains("/* retain this body */"), "{sdl}");
        }
    }

    #[test]
    fn updates_output_when_named_type_kind_changes() {
        let file = ResolverFile::new();
        let enum_schema = "enum Status { OPEN } type Query { value: Status! }";
        let object_schema = "type Status { code: String! } type Query { value: Status! }";

        file.synchronize(enum_schema).unwrap();
        file.synchronize(object_schema).unwrap();
        assert_eq!(
            field_output(&file.read(), "Query", "value"),
            "self :: Status"
        );

        file.synchronize(enum_schema).unwrap();
        assert_eq!(
            field_output(&file.read(), "Query", "value"),
            "crate :: generated :: types :: Status"
        );
    }

    #[test]
    fn rejects_malformed_resolve_methods_without_writing() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! }").unwrap();
        let source = file.read();
        let cases = [
            (
                mutate_resolve(&source, |resolve| {
                    resolve.sig.ident = syn::parse_quote!(renamed);
                }),
                "Expected one resolve method",
            ),
            (duplicate_resolve(&source), "Expected one resolve method"),
            (
                mutate_resolve(&source, |resolve| {
                    resolve.sig.inputs.pop();
                }),
                "Expected resolve with self, Context, and Args parameters",
            ),
        ];

        for (index, (input, expected)) in cases.into_iter().enumerate() {
            fs::write(&file.path, &input).unwrap();
            let error = file
                .synchronize("type Query { hello: String! added: String! }")
                .expect_err(&format!("case {index} unexpectedly succeeded"));
            assert!(
                error.to_string().contains(expected),
                "case {index}: {error}"
            );
            assert_eq!(file.read(), input);
        }
    }

    #[test]
    fn rejects_ambiguous_or_malformed_implementations_without_writing() {
        let file = ResolverFile::new();
        file.synchronize("type Query { hello: String! }").unwrap();
        let source = file.read();
        let cases = [
            (
                source.replace("crate::generated::resolvers", "resolvers"),
                "Expected one explicit",
            ),
            (
                format!("{source}\n{}", &source[source.find("impl<").unwrap()..]),
                "Multiple query",
            ),
            (
                source.replace("QueryResolver<C>", "QueryResolver"),
                "Expected one resolver Context",
            ),
            (
                source.replace(
                    "for self::Query {}",
                    "for self::Query { async fn hello(&self) {} }",
                ),
                "Expected an empty query root resolver marker",
            ),
            (
                format!("{source}\n{}", &source[source.rfind("impl<").unwrap()..]),
                "Duplicate field resolver",
            ),
            (
                format!(
                    "{source}\nmod fields {{\n{}\n}}",
                    &source[source.rfind("impl<").unwrap()..]
                ),
                "Duplicate field resolver",
            ),
            (
                source.replacen("type Output", "type Result", 1),
                "Expected one Output type",
            ),
            ("not Rust source".to_owned(), "expected"),
        ];
        for (index, (input, expected)) in cases.into_iter().enumerate() {
            fs::write(&file.path, &input).unwrap();
            let error = file
                .synchronize("type Query { hello: String! }")
                .expect_err(&format!("case {index} unexpectedly succeeded"));
            assert!(
                error.to_string().contains(expected),
                "case {index}: {error}"
            );
            assert_eq!(file.read(), input);
        }
    }

    #[test]
    fn creates_string_backed_custom_scalar_scaffold() {
        let file = ResolverFile::new();
        file.synchronize("scalar DateTime\ntype Query { now: DateTime! }")
            .unwrap();

        let entry = file.read();
        assert!(entry.contains("mod scalars;"));
        assert!(entry.contains("pub use self::scalars::DateTime;"));

        let scalars = fs::read_to_string(file.directory.join("resolvers/scalars.rs")).unwrap();
        syn::parse_file(&scalars).unwrap();
        for expected in [
            "pub struct DateTime(::std::string::String);",
            "fn parse_literal(",
            "ScalarLiteral::String",
            "fn parse_value(",
            "value.as_str()",
            "fn serialize(",
            "self.0.as_str()",
        ] {
            assert!(scalars.contains(expected), "missing `{expected}`");
        }
        assert!(!scalars.contains("unimplemented!"));
    }

    #[cfg(unix)]
    #[test]
    fn renamed_scalar_module_keeps_original_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let file = ResolverFile::new();
        file.synchronize("scalar Token\ntype Query { token: Token! }")
            .unwrap();
        let source = file.directory.join("resolvers/scalars.rs");
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();

        file.synchronize(
            "scalar Token scalar scalars type Query { token: Token! module: scalars! }",
        )
        .unwrap();

        let target = file.directory.join("resolvers/_scalars.rs");
        assert!(!source.exists());
        let mode = fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn rollback_restores_deleted_file_with_original_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let file = ResolverFile::new();
        let deleted = file.directory.join("deleted.rs");
        let created = file.directory.join("created.rs");
        fs::write(&deleted, "deleted original").unwrap();
        fs::set_permissions(&deleted, fs::Permissions::from_mode(0o600)).unwrap();
        let writes = vec![
            PlannedWrite {
                path: deleted.clone(),
                original: Some("deleted original".to_owned()),
                updated: None,
                permissions: None,
            },
            PlannedWrite {
                path: created.clone(),
                original: None,
                updated: Some("created".to_owned()),
                permissions: None,
            },
        ];
        let mut attempts = 0;

        commit_writes_with(
            &file.directory,
            writes,
            |path, source, permissions| {
                attempts += 1;
                if attempts == 1 {
                    Err(std::io::Error::other("injected commit failure"))
                } else {
                    replace_file(path, source, permissions)
                }
            },
            |path| fs::remove_file(path),
        )
        .expect_err("injected commit failure unexpectedly succeeded");

        assert_eq!(fs::read_to_string(&deleted).unwrap(), "deleted original");
        let mode = fs::metadata(&deleted).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn staging_file_is_restricted_before_contents_are_written() {
        use std::os::unix::fs::PermissionsExt;

        let file = ResolverFile::new();
        let target = file.directory.join("target.rs");
        let mut staged_mode = None;

        replace_file_with(
            &target,
            "private",
            Some(&fs::Permissions::from_mode(0o600)),
            |staged: &Path, file: &mut fs::File, source: &str| {
                staged_mode = Some(fs::metadata(staged)?.permissions().mode() & 0o777);
                std::io::Write::write_all(file, source.as_bytes())
            },
            |staged: &Path, target: &Path| fs::rename(staged, target),
        )
        .unwrap();

        assert_eq!(staged_mode, Some(0o600));
        assert_eq!(fs::read_to_string(&target).unwrap(), "private");
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_destination_and_parent() {
        use std::os::unix::fs::symlink;

        let file = ResolverFile::new();
        let target = file.directory.join("target.rs");
        fs::write(&target, "user code").unwrap();
        symlink(&target, &file.path).unwrap();
        assert!(matches!(
            file.synchronize("type Query { hello: String! }"),
            Err(BuildError::Io { .. })
        ));
        assert_eq!(fs::read_to_string(target).unwrap(), "user code");

        let parent = file.directory.join("linked");
        symlink(&file.directory, &parent).unwrap();
        let linked = parent.join("new.rs");
        let schema =
            Schema::parse_and_validate("type Query { hello: String! }", "schema.graphql").unwrap();
        assert!(matches!(
            super::synchronize(&schema, &linked),
            Err(BuildError::Io { .. })
        ));
        assert!(!file.directory.join("new.rs").exists());
    }

    #[test]
    fn fresh_bootstrap_generates_parent_struct_stored_fields_without_pass_through_resolvers() {
        let file = ResolverFile::new();
        let sdl = "type Operator { id: ID! codename: String! badge(size: Int): String! } type Query { operator(codename: String!): Operator }";
        file.synchronize(sdl).unwrap();
        let first = file.read();
        let ast = syn::parse_file(&first).unwrap();

        let operator = ast
            .items
            .iter()
            .find_map(|item| match item {
                Item::Struct(item) if item.ident.unraw() == "Operator" => Some(item),
                _ => None,
            })
            .expect("Operator struct must be generated");
        let syn::Fields::Named(fields) = &operator.fields else {
            panic!("Operator must be a named struct, got: {first}");
        };
        let names: Vec<_> = fields
            .named
            .iter()
            .map(|f| f.ident.as_ref().unwrap().unraw().to_string())
            .collect();
        assert_eq!(names, vec!["id", "codename"]);
        assert!(
            !first.contains("Copy"),
            "stored-field struct must not derive Copy: {first}"
        );
        assert!(first.contains("fields::Query::operator"), "{first}");
        assert!(first.contains("fields::Operator::badge"), "{first}");
        assert!(!first.contains("fields::Operator::id"), "{first}");
        assert!(!first.contains("fields::Operator::codename"), "{first}");

        // Repeated synchronization is idempotent.
        file.synchronize(sdl).unwrap();
        assert_eq!(file.read(), first);
    }

    #[test]
    fn synchronization_preserves_stored_wrapper_inner_updates_and_app_fields() {
        let file = ResolverFile::new();
        file.synchronize(
            "type Operator { id: ID! codename: String! } type Query { operator: Operator }",
        )
        .unwrap();
        let edited = file.read().replace(
            "pub id: necrassrs::Id,",
            "/// keep doc\n    #[allow(dead_code)]\n    pub internal_fk: i64,\n    pub id: necrassrs::Stored<necrassrs::Id>,",
        );
        fs::write(&file.path, &edited).unwrap();

        // Change id to nullable, add score, drop codename (preserved under Option C).
        let next_sdl = "type Operator { id: ID score: Float! } type Query { operator: Operator }";
        file.synchronize(next_sdl).unwrap();
        let updated = file.read();
        assert!(updated.contains("/// keep doc"), "{updated}");
        assert!(updated.contains("#[allow(dead_code)]"), "{updated}");
        assert!(updated.contains("pub internal_fk: i64"), "{updated}");
        assert!(
            updated.contains("necrassrs::Stored<Option<necrassrs::Id>>"),
            "{updated}"
        );
        assert!(updated.contains("pub score: f64"), "{updated}");
        assert!(
            updated.contains("pub codename: String"),
            "Option C preserves removed field: {updated}"
        );

        file.synchronize(next_sdl).unwrap();
        assert_eq!(file.read(), updated);
    }

    #[test]
    fn synchronization_upgrades_unit_struct_and_rejects_tuple_or_generic_structs() {
        let file = ResolverFile::new();
        file.synchronize("type Operator { details(verbose: Boolean): String! } type Query { operator: Operator }").unwrap();
        assert!(file.read().contains("pub struct Operator;"));

        file.synchronize("type Operator { id: ID! details(verbose: Boolean): String! } type Query { operator: Operator }").unwrap();
        let upgraded = file.read();
        assert!(upgraded.contains("pub id: necrassrs::Id"), "{upgraded}");

        let tuple_file = ResolverFile::new();
        let tuple_src = "pub struct Query;\npub struct Operator(i64);\nimpl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}\n";
        fs::write(&tuple_file.path, tuple_src).unwrap();
        assert!(
            tuple_file
                .synchronize("type Operator { id: ID! } type Query { operator: Operator }")
                .is_err()
        );
        assert_eq!(tuple_file.read(), tuple_src);

        let generic_file = ResolverFile::new();
        let generic_src = "pub struct Query;\npub struct Operator<T> { pub id: necrassrs::Id, pub extra: T }\nimpl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}\n";
        fs::write(&generic_file.path, generic_src).unwrap();
        assert!(
            generic_file
                .synchronize("type Operator { id: ID! } type Query { operator: Operator }")
                .is_err()
        );
        assert_eq!(generic_file.read(), generic_src);
    }

    #[test]
    fn synchronization_rejects_private_stored_field_and_preserves_pub_crate_visibility() {
        let file = ResolverFile::new();
        let sdl = "type Operator { id: ID! } type Query { operator: Operator }";
        file.synchronize(sdl).unwrap();

        let pub_crate = file.read().replace("pub id:", "pub(crate) id:");
        fs::write(&file.path, &pub_crate).unwrap();
        file.synchronize(sdl).unwrap();
        assert_eq!(file.read(), pub_crate);

        let private = file.read().replace("pub(crate) id:", "id:");
        fs::write(&file.path, &private).unwrap();
        let err = file.synchronize(sdl).unwrap_err().to_string();
        assert!(
            err.contains("Operator.id") && err.contains("pub(crate)"),
            "{err}"
        );
        assert_eq!(file.read(), private);
    }

    #[test]
    fn synchronization_rejects_collision_with_resolver_backed_sdl_field_before_writing() {
        let file = ResolverFile::new();
        let sdl = "type Department { name: String! } type Operator { id: ID! department: Department! } type Query { operator: Operator }";
        file.synchronize(sdl).unwrap();
        let with_collision = file.read().replace(
            "pub id: necrassrs::Id,",
            "pub id: necrassrs::Id,\n    pub department: i64,",
        );
        fs::write(&file.path, &with_collision).unwrap();
        let err = file.synchronize(sdl).unwrap_err().to_string();
        assert!(
            err.contains("department") && err.contains("Operator"),
            "{err}"
        );
        assert_eq!(file.read(), with_collision);
    }

    #[test]
    fn stored_to_resolver_and_resolver_to_stored_transitions_report_all_stale_resolvers() {
        // 1. Stored -> resolver-backed removes struct field and generates stub.
        let file = ResolverFile::new();
        file.synchronize(
            "type Operator { id: ID! codename: String! } type Query { operator: Operator }",
        )
        .unwrap();
        file.synchronize("type Operator { id: ID! codename(upper: Boolean): String! } type Query { operator: Operator }").unwrap();
        let after_to_resolver = file.read();
        assert!(
            !after_to_resolver.contains("pub codename:"),
            "{after_to_resolver}"
        );
        assert!(
            after_to_resolver.contains("fields::Operator::codename"),
            "{after_to_resolver}"
        );

        // 2. Resolver-backed (untouched stub) -> stored removes stub and adds struct field.
        file.synchronize(
            "type Operator { id: ID! codename: String! } type Query { operator: Operator }",
        )
        .unwrap();
        let after_back_to_stored = file.read();
        assert!(
            after_back_to_stored.contains("pub codename: String"),
            "{after_back_to_stored}"
        );
        assert!(
            !after_back_to_stored.contains("fields::Operator::codename"),
            "{after_back_to_stored}"
        );

        // 3. Multiple application-owned resolvers -> stored fails before writing, naming EACH resolver and struct field.
        let edited_file = ResolverFile::new();
        let two_resolvers = "type Operator { id(raw: Boolean): ID! codename(upper: Boolean): String! } type Query { operator: Operator }";
        edited_file.synchronize(two_resolvers).unwrap();
        let edited_src = edited_file
            .read()
            .replace("::core::unimplemented!()", "todo!()");
        fs::write(&edited_file.path, &edited_src).unwrap();
        let err = edited_file
            .synchronize(
                "type Operator { id: ID! codename: String! } type Query { operator: Operator }",
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("Operator.id"), "{err}");
        assert!(err.contains("Operator.codename"), "{err}");
        assert!(err.contains("struct Operator"), "{err}");
        assert_eq!(edited_file.read(), edited_src);
    }

    #[test]
    fn synchronization_tracks_parent_struct_via_pub_use_and_rejects_invalid_reexports() {
        let file = ResolverFile::new();
        let sub_dir = file.directory.join("resolvers");
        fs::create_dir_all(&sub_dir).unwrap();
        let op_file = sub_dir.join("operator.rs");
        let helper_file = sub_dir.join("helper.rs");
        fs::write(
            &op_file,
            "pub struct Operator {\n    pub id: necrassrs::Id,\n}\n",
        )
        .unwrap();
        fs::write(&helper_file, "struct Operator { private_only: i32 }\n").unwrap();
        fs::write(
            &file.path,
            "mod operator;\nmod helper;\npub use self::operator::Operator;\npub struct Query;\nimpl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}\n",
        )
        .unwrap();

        file.synchronize(
            "type Operator { id: ID! codename: String! } type Query { operator: Operator }",
        )
        .unwrap();
        let updated_op = fs::read_to_string(&op_file).unwrap();
        assert!(updated_op.contains("pub codename: String"), "{updated_op}");
        assert_eq!(
            fs::read_to_string(&helper_file).unwrap(),
            "struct Operator { private_only: i32 }\n"
        );

        // pub(super) inside submodule is NOT visible to crate::generated::dispatch.
        let bad_vis = updated_op.replace("pub id:", "pub(super) id:");
        fs::write(&op_file, &bad_vis).unwrap();
        assert!(
            file.synchronize(
                "type Operator { id: ID! codename: String! } type Query { operator: Operator }"
            )
            .is_err()
        );
        assert_eq!(fs::read_to_string(&op_file).unwrap(), bad_vis);

        // Aliased re-export is rejected before writing.
        let alias_file = ResolverFile::new();
        let alias_dir = alias_file.directory.join("resolvers");
        fs::create_dir_all(&alias_dir).unwrap();
        fs::write(
            alias_dir.join("op.rs"),
            "pub struct InternalOp { pub id: necrassrs::Id }\n",
        )
        .unwrap();
        let alias_src = "mod op;\npub use self::op::InternalOp as Operator;\npub struct Query;\nimpl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}\n";
        fs::write(&alias_file.path, alias_src).unwrap();
        assert!(
            alias_file
                .synchronize("type Operator { id: ID! } type Query { operator: Operator }")
                .is_err()
        );
        assert_eq!(alias_file.read(), alias_src);
    }

    #[test]
    fn synchronization_generates_concrete_abstract_output_and_unreachable_non_root_objects() {
        let file = ResolverFile::new();
        let sdl = "interface Previewable { title: String! } type Draft implements Previewable { title: String! } type Unwired { label: String! } type Query { preview: Previewable }";
        file.synchronize(sdl).unwrap();
        let src = file.read();
        assert!(
            src.contains("Option<crate::generated::types::Previewable>"),
            "{src}"
        );
        assert!(!src.contains("Previewable<"), "{src}");
        assert!(src.contains("pub struct Draft"), "{src}");
        assert!(src.contains("pub title: String"), "{src}");
        assert!(src.contains("pub struct Unwired"), "{src}");
        assert!(src.contains("pub label: String"), "{src}");
    }

    #[test]
    fn stored_to_resolver_removing_last_field_without_trailing_comma_and_adding_stored_field() {
        let file = ResolverFile::new();
        fs::write(
            &file.path,
            "pub struct Query;\npub struct Operator { pub codename: String }\nimpl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}\n",
        )
        .unwrap();
        file.synchronize("type Operator { codename(upper: Boolean): String! rank: Int! } type Query { ping: String! }")
            .unwrap();
        let updated = file.read();
        assert!(!updated.contains("pub codename:"), "{updated}");
        assert!(updated.contains("pub rank: i32,"), "{updated}");
        assert!(updated.contains("fields::Operator::codename"), "{updated}");
    }

    #[test]
    fn synchronization_preserves_aliased_stored_wrapper_import() {
        let file = ResolverFile::new();
        fs::write(
            &file.path,
            "use necrassrs::Stored as S;\npub struct Query;\npub struct Operator {\n    pub id: S<necrassrs::Id>,\n}\nimpl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}\n",
        )
        .unwrap();
        file.synchronize("type Operator { id: ID } type Query { ping: String! }")
            .unwrap();
        let updated = file.read();
        assert!(
            updated.contains("pub id: S<Option<necrassrs::Id>>,"),
            "{updated}"
        );
    }

    #[test]
    fn upgrading_legacy_copy_unit_struct_removes_generated_copy_derive() {
        let file = ResolverFile::new();
        fs::write(
            &file.path,
            "pub struct Query;\n#[allow(non_camel_case_types)]\n#[derive(Clone, Copy)]\npub struct Operator;\nimpl<C: Sync> crate::generated::resolvers::QueryResolver<C> for self::Query {}\n",
        )
        .unwrap();
        file.synchronize("type Operator { name: String! } type Query { ping: String! }")
            .unwrap();
        let updated = file.read();
        assert!(updated.contains("pub name: String,"), "{updated}");
        assert!(
            !updated.contains("Copy"),
            "legacy Copy derive must be removed: {updated}"
        );
    }

    #[test]
    fn synchronization_skips_opted_in_relay_connection_structs_and_maps_output() {
        let file = ResolverFile::new();
        let schema = Schema::parse_and_validate(
            r#"
                type PageInfo {
                    hasPreviousPage: Boolean!
                    hasNextPage: Boolean!
                    startCursor: String
                    endCursor: String
                }
                type User { id: ID! name: String! }
                type UserEdge { cursor: String! node: User! }
                type UserConnection { edges: [UserEdge!]! pageInfo: PageInfo! }
                type DbConnection { host: String! }
                type Query {
                    users(first: Int, after: String): UserConnection!
                    db: DbConnection!
                }
            "#,
            "schema.graphql",
        )
        .unwrap();
        let mut relay = crate::relay::RelayConfig::default();
        relay.connections.insert("UserConnection".to_owned());
        super::synchronize_with_relay(
            &schema,
            &file.path,
            &crate::directives::DirectiveConfig::default(),
            &relay,
        )
        .unwrap();
        let updated = file.read();
        assert!(updated.contains("pub struct User {"), "{updated}");
        assert!(updated.contains("pub struct DbConnection {"), "{updated}");
        assert!(!updated.contains("pub struct UserConnection"), "{updated}");
        assert!(!updated.contains("pub struct UserEdge"), "{updated}");
        assert!(!updated.contains("pub struct PageInfo"), "{updated}");
        assert!(
            updated.contains("type Output = necrassrs::relay::Connection<self::User>;"),
            "{updated}"
        );
    }
}
