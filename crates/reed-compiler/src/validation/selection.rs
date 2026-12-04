use crate::ast;
use crate::ast::NamedType;
use crate::collections::HashMap;
use crate::collections::HashSet;
use crate::collections::IndexMap;
use crate::coordinate::TypeAttributeCoordinate;
use crate::executable;
use crate::executable::BuildError;
use crate::executable::ConflictingFieldArgument;
use crate::executable::ConflictingFieldName;
use crate::executable::ConflictingFieldType;
use crate::executable::SelectionSet;
use crate::schema;
use crate::validation::DiagnosticList;
use crate::validation::OperationValidationContext;
use crate::ExecutableDocument;
use crate::Name;
use crate::Node;
use reed_parser::LimitTracker;
use std::cell::OnceCell;
use std::collections::VecDeque;
use std::hash::Hash;
use std::rc::Rc;

type Arena<'doc> = typed_arena::Arena<Vec<FieldSelection<'doc>>>;

/// Represents a field selected against a parent type.
///
/// Identity is the field's position in the document, not its contents: hashing or comparing
/// the contents of a field visits its arguments and nested selections, and validation expands
/// a shared fragment's fields once for every parent that spreads it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FieldSelection<'a> {
    /// The type of the selection set this field selection is part of.
    pub parent_type: &'a NamedType,
    pub field: &'a Node<executable::Field>,
}

impl PartialEq for FieldSelection<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.field, other.field) && std::ptr::eq(self.parent_type, other.parent_type)
    }
}

impl Eq for FieldSelection<'_> {}

impl Hash for FieldSelection<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::ptr::hash(self.field, state);
        std::ptr::hash(self.parent_type, state);
    }
}

impl<'a> FieldSelection<'a> {
    fn new(parent_type: &'a NamedType, field: &'a Node<executable::Field>) -> Self {
        Self { parent_type, field }
    }

    pub(crate) fn coordinate(&self) -> TypeAttributeCoordinate {
        TypeAttributeCoordinate {
            ty: self.parent_type.clone(),
            attribute: self.field.name.clone(),
        }
    }
}

/// One top-level selection of the selection sets given to an expansion.
///
/// Expansion visits the selection sets in order and follows inline fragments and named
/// fragments breadth-first. A field with the type it is selected on, an inline fragment's
/// selection set, and a fragment name each determine everything expansion visits for them, so
/// selection sets with equal lists of atoms expand to the same fields. A fragment spread under
/// many parents is expanded once for all parents whose other top-level selections are equal.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ExpansionAtom<'doc> {
    Field(FieldSelection<'doc>),
    InlineFragment(*const executable::SelectionSet),
    FragmentSpread(&'doc Name),
}

fn is_composite(ty: &schema::ExtendedType) -> bool {
    use schema::ExtendedType::*;
    matches!(ty, Object(_) | Interface(_) | Union(_))
}

/// A temporary index for frequent argument lookups by name, using a hash map if there are many
/// arguments.
enum ArgumentLookup<'a> {
    Map(HashMap<&'a Name, &'a Node<ast::Argument>>),
    List(&'a [Node<ast::Argument>]),
}
impl<'a> ArgumentLookup<'a> {
    fn new(list: &'a [Node<ast::Argument>]) -> Self {
        if list.len() > 20 {
            Self::Map(list.iter().map(|arg| (&arg.name, arg)).collect())
        } else {
            Self::List(list)
        }
    }

    fn by_name(&self, name: &Name) -> Option<&'a Node<ast::Argument>> {
        match self {
            Self::Map(map) => map.get(name).copied(),
            Self::List(list) => list.iter().find(|arg| arg.name == *name),
        }
    }
}

/// Check if two field selections from the overlapping types are the same, so the fields can be merged.
///
/// Adds the number of argument value comparison steps to `work`.
fn same_name_and_arguments(
    field_a: FieldSelection<'_>,
    field_b: FieldSelection<'_>,
    work: &mut usize,
) -> Result<(), BuildError> {
    // 2bi. fieldA and fieldB must have identical field names.
    if field_a.field.name != field_b.field.name {
        return Err(BuildError::ConflictingFieldName(Box::new(
            ConflictingFieldName {
                alias: field_a.field.response_key().clone(),
                original_location: field_a.field.location(),
                original_selection: field_a.coordinate(),
                conflicting_location: field_b.field.location(),
                conflicting_selection: field_b.coordinate(),
            },
        )));
    }

    // 2bii. fieldA and fieldB must have identical sets of arguments.
    let conflicting_field_argument =
        |original_arg: Option<&Node<ast::Argument>>,
         redefined_arg: Option<&Node<ast::Argument>>| {
            debug_assert!(
                    original_arg.is_some() || redefined_arg.is_some(),
                    "a conflicting field argument error can only exist when at least one field has the argument",
                );

            // We can take the name from either one of the arguments as they are necessarily the same.
            let arg = original_arg.or(redefined_arg).unwrap();

            BuildError::ConflictingFieldArgument(Box::new(ConflictingFieldArgument {
                // field_a and field_b have the same name so we can use either one.
                alias: field_b.field.name.clone(),
                original_location: field_a.field.location(),
                original_coordinate: field_a.coordinate().with_argument(arg.name.clone()),
                original_value: original_arg.map(|arg| (*arg.value).clone()),
                conflicting_location: field_b.field.location(),
                conflicting_coordinate: field_b.coordinate().with_argument(arg.name.clone()),
                conflicting_value: redefined_arg.map(|arg| (*arg.value).clone()),
            }))
        };

    // Check if fieldB provides the same argument names and values as fieldA (order-independent).
    let self_args = ArgumentLookup::new(&field_a.field.arguments);
    let other_args = ArgumentLookup::new(&field_b.field.arguments);
    for arg in &field_a.field.arguments {
        let Some(other_arg) = other_args.by_name(&arg.name) else {
            return Err(conflicting_field_argument(Some(arg), None));
        };

        if !same_value(&other_arg.value, &arg.value, work) {
            return Err(conflicting_field_argument(Some(arg), Some(other_arg)));
        }
    }
    // Check if fieldB provides any arguments that fieldA does not provide.
    for arg in &field_b.field.arguments {
        if self_args.by_name(&arg.name).is_none() {
            return Err(conflicting_field_argument(None, Some(arg)));
        };
    }

    Ok(())
}

/// Objects with more fields than this are compared through a hash map of the right object.
const OBJECT_LOOKUP_THRESHOLD: usize = 20;

/// Compare two input values, with two special cases for objects: assuming no duplicate keys,
/// and order-independence.
///
/// Adds one to `work` for each value visited and for each object field scanned while looking
/// up a key, so the total stays proportional to the size of the compared values.
fn same_value(left: &ast::Value, right: &ast::Value, work: &mut usize) -> bool {
    *work = work.saturating_add(1);
    match (left, right) {
        (ast::Value::Null, ast::Value::Null) => true,
        (ast::Value::Enum(left), ast::Value::Enum(right)) => left == right,
        (ast::Value::Variable(left), ast::Value::Variable(right)) => left == right,
        (ast::Value::String(left), ast::Value::String(right)) => left == right,
        (ast::Value::Float(left), ast::Value::Float(right)) => left == right,
        (ast::Value::Int(left), ast::Value::Int(right)) => left == right,
        (ast::Value::Boolean(left), ast::Value::Boolean(right)) => left == right,
        (ast::Value::List(left), ast::Value::List(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right.iter())
                    .all(|(left, right)| same_value(left, right, work))
        }
        (ast::Value::Object(left), ast::Value::Object(right)) if left.len() == right.len() => {
            // This check could miss out on keys that exist in `right`, but not in `left`, if `left` contains duplicate keys.
            // We assume that that doesn't happen. GraphQL does not support duplicate keys and
            // that is checked elsewhere in validation.
            if right.len() > OBJECT_LOOKUP_THRESHOLD {
                // Index wide objects so the comparison stays linear. The first occurrence of
                // a duplicate key wins, as in the linear search below.
                *work = work.saturating_add(right.len());
                let mut other = HashMap::default();
                for (key, value) in right {
                    other.entry(key).or_insert(value);
                }
                left.iter().all(|(key, value)| {
                    other
                        .get(key)
                        .is_some_and(|other_value| same_value(value, other_value, work))
                })
            } else {
                left.iter().all(|(key, value)| {
                    let Some(index) = right.iter().position(|(other_key, _)| key == other_key)
                    else {
                        *work = work.saturating_add(right.len());
                        return false;
                    };
                    *work = work.saturating_add(index + 1);
                    same_value(value, &right[index].1, work)
                })
            }
        }
        _ => false,
    }
}

fn same_output_type_shape(
    schema: &schema::Schema,
    selection_a: FieldSelection<'_>,
    selection_b: FieldSelection<'_>,
) -> Result<(), BuildError> {
    let field_a = &selection_a.field.definition;
    let field_b = &selection_b.field.definition;

    let mut type_a = &field_a.ty;
    let mut type_b = &field_b.ty;

    let mismatching_type_diagnostic = || {
        BuildError::ConflictingFieldType(Box::new(ConflictingFieldType {
            alias: selection_a.field.response_key().clone(),
            original_location: selection_a.field.location(),
            original_coordinate: selection_a.coordinate(),
            original_type: field_a.ty.clone(),
            conflicting_location: selection_b.field.location(),
            conflicting_coordinate: selection_b.coordinate(),
            conflicting_type: field_b.ty.clone(),
        }))
    };

    // Steps 3 and 4 of the spec text unwrap both types simultaneously down to the named type.
    // The apollo-rs representation of NonNull and Lists makes it tricky to follow the steps
    // exactly.
    //
    // Instead we unwrap lists and non-null lists first, which leaves just a named type or a
    // non-null named type...
    while !type_a.is_named() || !type_b.is_named() {
        // 4. If typeA or typeB is List.
        // 4a. If typeA or typeB is not List, return false.
        // 4b. Let typeA be the item type of typeA
        // 4c. Let typeB be the item type of typeB
        (type_a, type_b) = match (type_a, type_b) {
            (ast::Type::List(type_a), ast::Type::List(type_b))
            | (ast::Type::NonNullList(type_a), ast::Type::NonNullList(type_b)) => {
                (type_a.as_ref(), type_b.as_ref())
            }
            (ast::Type::List(_), _)
            | (_, ast::Type::List(_))
            | (ast::Type::NonNullList(_), _)
            | (_, ast::Type::NonNullList(_)) => return Err(mismatching_type_diagnostic()),
            // Now it's a named type.
            (type_a, type_b) => (type_a, type_b),
        };
    }

    // Now we are down to two named types, we can check that they have the same nullability...
    let (type_a, type_b) = match (type_a, type_b) {
        (ast::Type::NonNullNamed(a), ast::Type::NonNullNamed(b)) => (a, b),
        (ast::Type::Named(a), ast::Type::Named(b)) => (a, b),
        _ => return Err(mismatching_type_diagnostic()),
    };

    let (Some(def_a), Some(def_b)) = (schema.types.get(type_a), schema.types.get(type_b)) else {
        return Ok(()); // Cannot do much if we don't know the type
    };

    match (def_a, def_b) {
        // 5. If typeA or typeB is Scalar or Enum.
        (
            def_a @ (schema::ExtendedType::Scalar(_) | schema::ExtendedType::Enum(_)),
            def_b @ (schema::ExtendedType::Scalar(_) | schema::ExtendedType::Enum(_)),
        ) => {
            // 5a. If typeA and typeB are the same type return true, otherwise return false.
            if def_a == def_b {
                Ok(())
            } else {
                Err(mismatching_type_diagnostic())
            }
        }
        // 6. If typeA or typeB is not a composite type, return false.
        (def_a, def_b) if is_composite(def_a) && is_composite(def_b) => Ok(()),
        _ => Err(mismatching_type_diagnostic()),
    }
}

/// A boolean that turns on after the first check.
struct OnceBool(std::cell::Cell<bool>);
impl OnceBool {
    fn new() -> Self {
        Self(false.into())
    }

    /// Returns `false` the first time it is called, then returns `true` forever.
    fn already_done(&self) -> bool {
        self.0.replace(true)
    }
}

/// Represents a merged field set that may or may not be valid.
struct MergedFieldSet<'alloc, 'doc> {
    selections: &'alloc [FieldSelection<'doc>],
    grouped_by_output_names: OnceCell<IndexMap<Name, &'alloc [FieldSelection<'doc>]>>,
    grouped_by_common_parents: OnceCell<Vec<&'alloc [FieldSelection<'doc>]>>,
    same_response_shape_guard: OnceBool,
    same_for_common_parents_guard: OnceBool,
    /// Guards the check of this set as the fields of one response name, grouped by common
    /// parents. Many merged field sets can contain the same response name group, for example
    /// when a fragment is spread under many parents, and the check depends only on its fields.
    common_parents_group_guard: OnceBool,
}

impl<'alloc, 'doc> MergedFieldSet<'alloc, 'doc> {
    fn new(selections: &'alloc [FieldSelection<'doc>]) -> Self {
        Self {
            selections,
            grouped_by_output_names: Default::default(),
            grouped_by_common_parents: Default::default(),
            same_response_shape_guard: OnceBool::new(),
            same_for_common_parents_guard: OnceBool::new(),
            common_parents_group_guard: OnceBool::new(),
        }
    }

    /// Given a set of fields, do all the fields that contribute to 1 output name have the same
    /// shape?
    ///
    /// This prevents leaf output fields from having an inconsistent type.
    fn same_response_shape_by_name(
        &self,
        validator: &mut FieldsInSetCanMerge<'alloc, '_, 'doc>,
        diagnostics: &mut DiagnosticList,
    ) {
        // No need to do this if this field set has been checked before.
        if self.same_response_shape_guard.already_done() {
            return;
        }

        for fields_for_name in self.group_by_output_name(validator.alloc).values() {
            if validator.work_exceeded {
                return;
            }
            let Some((field_a, rest)) = fields_for_name.split_first() else {
                continue;
            };
            for field_b in rest {
                // Covers steps 3-5 of the spec algorithm.
                if let Err(err) = same_output_type_shape(validator.schema, *field_a, *field_b) {
                    diagnostics.push(field_b.field.location(), err);
                    continue;
                }
            }

            let mut nested_selection_sets = fields_for_name
                .iter()
                .map(|selection| &selection.field.selection_set)
                .filter(|set| !set.selections.is_empty())
                .peekable();
            if nested_selection_sets.peek().is_some() {
                let merged_set = validator.expand_selections(nested_selection_sets, diagnostics);
                validator.same_response_shape_by_name(merged_set, diagnostics);
            }
        }
    }

    /// Given a set of fields, do all the fields selecting from potentially overlapping types
    /// select from the same thing?
    ///
    /// This prevents selecting two different fields from the same type into the same name. That
    /// would be a contradiction because there would be no way to know which field takes precedence.
    fn same_for_common_parents_by_name(
        &self,
        validator: &mut FieldsInSetCanMerge<'alloc, '_, 'doc>,
        diagnostics: &mut DiagnosticList,
    ) {
        // No need to do this if this field set has been checked before.
        if self.same_for_common_parents_guard.already_done() {
            return;
        }

        for fields_for_name in self.group_by_output_name(validator.alloc).values() {
            if validator.work_exceeded {
                return;
            }
            let selection_for_name = validator.lookup(fields_for_name);
            if selection_for_name.common_parents_group_guard.already_done() {
                continue;
            }
            let Some(groups) = selection_for_name.group_by_common_parents(validator, diagnostics)
            else {
                return;
            };
            for fields_for_parents in groups {
                // 2bi. fieldA and fieldB must have identical field names.
                // 2bii. fieldA and fieldB must have identical sets of arguments.
                // The same arguments check is reflexive so we don't need to check all
                // combinations.
                let Some((field_a, rest)) = fields_for_parents.split_first() else {
                    continue;
                };
                for field_b in rest {
                    #[cfg(test)]
                    super::record_common_parent_pair_check();
                    validator.check_same_name_and_arguments(*field_a, *field_b, diagnostics);
                }
                if validator.work_exceeded {
                    return;
                }

                let mut nested_selection_sets = fields_for_parents
                    .iter()
                    .map(|selection| &selection.field.selection_set)
                    .filter(|set| !set.selections.is_empty())
                    .peekable();
                if nested_selection_sets.peek().is_some() {
                    let merged_set =
                        validator.expand_selections(nested_selection_sets, diagnostics);
                    validator.same_for_common_parents_by_name(merged_set, diagnostics);
                }
            }
        }
    }

    fn group_by_output_name(
        &self,
        alloc: &'alloc Arena<'doc>,
    ) -> &IndexMap<schema::Name, &'alloc [FieldSelection<'doc>]> {
        self.grouped_by_output_names.get_or_init(|| {
            let mut map = IndexMap::<_, Vec<_>>::with_hasher(Default::default());
            for selection in self.selections {
                map.entry(selection.field.response_key().clone())
                    .or_default()
                    .push(*selection);
            }
            map.into_iter()
                .map(|(key, value)| (key, alloc.alloc(value).as_slice()))
                .collect()
        })
    }

    /// Returns potentially overlapping groups of fields. Fields overlap if they are selected from
    /// the same concrete type or if they are selected from an abstract type (future schema changes
    /// can make any abstract type overlap with any other type).
    ///
    /// Fields selected from an abstract type join every concrete group. Those copies are charged
    /// to the work limit before they are allocated; `None` means the limit was exceeded.
    fn group_by_common_parents(
        &self,
        validator: &mut FieldsInSetCanMerge<'alloc, '_, 'doc>,
        diagnostics: &mut DiagnosticList,
    ) -> Option<&Vec<&'alloc [FieldSelection<'doc>]>> {
        if let Some(groups) = self.grouped_by_common_parents.get() {
            return Some(groups);
        }
        let mut abstract_parents = vec![];
        let mut concrete_parents = IndexMap::<_, Vec<_>>::with_hasher(Default::default());
        for selection in self.selections {
            match validator.schema.types.get(selection.parent_type) {
                Some(schema::ExtendedType::Object(object)) => {
                    concrete_parents
                        .entry(object.name.clone())
                        .or_default()
                        .push(*selection);
                }
                Some(schema::ExtendedType::Interface(_) | schema::ExtendedType::Union(_)) => {
                    abstract_parents.push(*selection);
                }
                _ => {}
            }
        }

        let groups = if concrete_parents.is_empty() {
            vec![validator.alloc.alloc(abstract_parents).as_slice()]
        } else {
            let copies = concrete_parents
                .len()
                .saturating_mul(abstract_parents.len());
            if !validator.charge_work(copies, diagnostics) {
                return None;
            }
            concrete_parents
                .into_values()
                .map(|mut group| {
                    group.extend(abstract_parents.iter().copied());
                    validator.alloc.alloc(group).as_slice()
                })
                .collect()
        };
        Some(self.grouped_by_common_parents.get_or_init(|| groups))
    }
}

// The field depth in the field merging validation matches the nesting level in the resulting
// data. It makes sense to use the same limit as serde_json.
const FIELD_DEPTH_LIMIT: usize = 128;

/// Implements the `FieldsInSetCanMerge()` validation.
/// https://spec.graphql.org/draft/#sec-Field-Selection-Merging
///
/// This uses the [validation algorithm described by XING][0] ([archived][1]), which
/// scales much better with larger selection sets that may have many overlapping fields,
/// and with widespread use of fragments.
///
/// [0]: https://tech.new-work.se/graphql-overlapping-fields-can-be-merged-fast-ea6e92e0a01
/// [1]: https://web.archive.org/web/20240208084612/https://tech.new-work.se/graphql-overlapping-fields-can-be-merged-fast-ea6e92e0a01
pub(crate) struct FieldsInSetCanMerge<'alloc, 's, 'doc> {
    alloc: &'alloc Arena<'doc>,
    schema: &'s schema::Schema,
    document: &'doc executable::ExecutableDocument,
    /// Stores merged field sets.
    ///
    /// The value is an Rc because it needs to have an independent lifetime from `self`,
    /// so the cache can be updated while a field set is borrowed.
    cache: HashMap<&'alloc [FieldSelection<'doc>], Rc<MergedFieldSet<'alloc, 'doc>>>,
    /// Merged field sets by the address and length of their arena allocation.
    ///
    /// Hashing a list compares its fields, so a cached expansion shared by many parents is
    /// looked up by address first. Each allocation is then hashed by its fields only once.
    cache_by_address:
        HashMap<(*const FieldSelection<'doc>, usize), Rc<MergedFieldSet<'alloc, 'doc>>>,
    /// Expansions by the selection sets that were expanded.
    ///
    /// Both field-merging passes expand the same nested selection sets.
    expansions_by_sets:
        HashMap<Vec<*const executable::SelectionSet>, &'alloc [FieldSelection<'doc>]>,
    /// Expansions by the top-level selections of the selection sets that were expanded.
    ///
    /// Parents that spread a shared fragment next to equal selections share its expansion
    /// instead of copying the fragment's fields for each parent.
    expansions_by_atoms: HashMap<Vec<ExpansionAtom<'doc>>, &'alloc [FieldSelection<'doc>]>,
    /// Field pairs with arguments whose names and arguments were already compared.
    ///
    /// A pair can occur in many merged field sets, for example when a fragment is spread under
    /// many parents. It is compared and any conflict is reported only once. Each entry is
    /// charged to the work limit, which bounds the size of this set.
    compared_pairs: HashSet<(FieldSelection<'doc>, FieldSelection<'doc>)>,
    /// Field-merging work still allowed before validation fails closed.
    ///
    /// Expanding selection sets that are not cached charges one step for each selection it
    /// visits, grouping charges the copies of fields selected from abstract types, and comparing
    /// arguments charges its comparison steps. Cached expansions and merged field sets are free,
    /// so the time and memory of field merging stay proportional to the charged work.
    remaining_work: usize,
    /// Whether the field-merging work exceeded the limit.
    work_exceeded: bool,
    // The recursion limit is used for two separate recursions, but they are not interleaved,
    // so the effective limit does apply to field nesting levels in both cases.
    recursion_limit: LimitTracker,
}

impl<'alloc, 's, 'doc> FieldsInSetCanMerge<'alloc, 's, 'doc> {
    /// `work_limit` bounds the field-merging work across all operations.
    pub(crate) fn new(
        alloc: &'alloc Arena<'doc>,
        schema: &'s schema::Schema,
        document: &'doc executable::ExecutableDocument,
        work_limit: usize,
    ) -> Self {
        Self {
            alloc,
            schema,
            document,
            cache: Default::default(),
            cache_by_address: Default::default(),
            expansions_by_sets: Default::default(),
            expansions_by_atoms: Default::default(),
            compared_pairs: Default::default(),
            remaining_work: work_limit,
            work_exceeded: false,
            recursion_limit: LimitTracker::new(FIELD_DEPTH_LIMIT),
        }
    }

    /// Charges field-merging work and reports an exceeded limit once.
    ///
    /// Returns whether the work is within the limit.
    fn charge_work(&mut self, work: usize, diagnostics: &mut DiagnosticList) -> bool {
        if self.work_exceeded {
            return false;
        }
        let Some(remaining_work) = self.remaining_work.checked_sub(work) else {
            self.work_exceeded = true;
            diagnostics.push(None, super::Details::ValidationWorkLimitExceeded);
            return false;
        };
        self.remaining_work = remaining_work;
        true
    }

    /// Expand one or more selection sets to a list of all fields selected.
    ///
    /// Returns an empty list once the work limit is exceeded.
    fn expand_selections(
        &mut self,
        selection_sets: impl Iterator<Item = &'doc executable::SelectionSet>,
        diagnostics: &mut DiagnosticList,
    ) -> &'alloc [FieldSelection<'doc>] {
        if self.work_exceeded {
            return &[];
        }
        let selection_sets: Vec<&'doc executable::SelectionSet> = selection_sets.collect();
        let set_key: Vec<_> = selection_sets
            .iter()
            .map(|set| std::ptr::from_ref(*set))
            .collect();
        if let Some(fields) = self.expansions_by_sets.get(&set_key) {
            return fields;
        }

        let top_level = selection_sets.iter().fold(0usize, |work, set| {
            work.saturating_add(set.selections.len())
        });
        if !self.charge_work(top_level, diagnostics) {
            return &[];
        }
        let atoms: Vec<_> = selection_sets
            .iter()
            .copied()
            .flat_map(|set| {
                set.selections.iter().map(move |selection| match selection {
                    executable::Selection::Field(field) => {
                        ExpansionAtom::Field(FieldSelection::new(&set.ty, field))
                    }
                    executable::Selection::InlineFragment(inline) => {
                        ExpansionAtom::InlineFragment(&inline.selection_set)
                    }
                    executable::Selection::FragmentSpread(spread) => {
                        ExpansionAtom::FragmentSpread(&spread.fragment_name)
                    }
                })
            })
            .collect();
        let fields = match self.expansions_by_atoms.get(&atoms) {
            Some(fields) => *fields,
            None => {
                let Some(fields) = self.expand_uncached(&selection_sets, diagnostics) else {
                    return &[];
                };
                let fields = self.alloc.alloc(fields).as_slice();
                self.expansions_by_atoms.insert(atoms, fields);
                fields
            }
        };
        self.expansions_by_sets.insert(set_key, fields);
        fields
    }

    /// Expands selection sets whose top-level selections were already charged.
    ///
    /// Each inline fragment and named fragment is charged before its selections are visited,
    /// so a large expansion stops at the work limit instead of allocating first.
    fn expand_uncached(
        &mut self,
        selection_sets: &[&'doc executable::SelectionSet],
        diagnostics: &mut DiagnosticList,
    ) -> Option<Vec<FieldSelection<'doc>>> {
        let fragments = &self.document.fragments;
        let mut selections = vec![];
        let mut queue: VecDeque<&'doc executable::SelectionSet> =
            selection_sets.iter().copied().collect();
        let mut seen_fragments = HashSet::with_hasher(ahash::RandomState::new());
        let mut uncharged_sets = selection_sets.len();

        while let Some(next_set) = queue.pop_front() {
            if uncharged_sets > 0 {
                uncharged_sets -= 1;
            } else if !self.charge_work(next_set.selections.len(), diagnostics) {
                return None;
            }
            for selection in &next_set.selections {
                #[cfg(test)]
                super::record_executable_validation_visit();
                match selection {
                    executable::Selection::Field(field) => {
                        selections.push(FieldSelection::new(&next_set.ty, field))
                    }
                    executable::Selection::InlineFragment(spread) => {
                        queue.push_back(&spread.selection_set)
                    }
                    executable::Selection::FragmentSpread(spread)
                        if seen_fragments.insert(&spread.fragment_name) =>
                    {
                        if let Some(fragment) = fragments.get(&spread.fragment_name) {
                            queue.push_back(&fragment.selection_set);
                        }
                    }
                    executable::Selection::FragmentSpread(_) => {
                        // Already seen
                    }
                }
            }
        }

        Some(selections)
    }

    pub(crate) fn validate_operation(
        &mut self,
        operation: &'doc Node<executable::Operation>,
        diagnostics: &mut DiagnosticList,
    ) {
        if self.work_exceeded {
            return;
        }
        let fields = self.expand_selections(std::iter::once(&operation.selection_set), diagnostics);
        let set = self.lookup(fields);
        set.same_response_shape_by_name(self, diagnostics);
        set.same_for_common_parents_by_name(self, diagnostics);

        if self.recursion_limit.high > self.recursion_limit.limit {
            diagnostics.push(operation.location(), super::Details::RecursionLimitError);
        }
    }

    /// Report a conflict if two fields selected into one response name differ in name or
    /// arguments.
    ///
    /// A pair where either field has arguments is compared once, and its comparison is charged
    /// to the work limit. A pair without arguments takes constant time and is checked each time
    /// it occurs, as before.
    fn check_same_name_and_arguments(
        &mut self,
        field_a: FieldSelection<'doc>,
        field_b: FieldSelection<'doc>,
        diagnostics: &mut DiagnosticList,
    ) {
        if self.work_exceeded {
            return;
        }
        if field_a.field.arguments.is_empty() && field_b.field.arguments.is_empty() {
            if let Err(diagnostic) = same_name_and_arguments(field_a, field_b, &mut 0) {
                diagnostics.push(field_b.field.location(), diagnostic);
            }
            return;
        }
        if !self.compared_pairs.insert((field_a, field_b)) {
            return;
        }
        // The pair itself counts as one step, so that every remembered pair is charged.
        let mut work = 1;
        let result = same_name_and_arguments(field_a, field_b, &mut work);
        #[cfg(test)]
        super::record_argument_comparison_work(work);
        if !self.charge_work(work, diagnostics) {
            return;
        }
        if let Err(diagnostic) = result {
            diagnostics.push(field_b.field.location(), diagnostic);
        }
    }

    fn lookup(
        &mut self,
        selections: &'alloc [FieldSelection<'doc>],
    ) -> Rc<MergedFieldSet<'alloc, 'doc>> {
        let address = (selections.as_ptr(), selections.len());
        if let Some(set) = self.cache_by_address.get(&address) {
            return set.clone();
        }
        let set = self
            .cache
            .entry(selections)
            .or_insert_with(|| Rc::new(MergedFieldSet::new(selections)))
            .clone();
        self.cache_by_address.insert(address, set.clone());
        set
    }

    fn same_for_common_parents_by_name(
        &mut self,
        selections: &'alloc [FieldSelection<'doc>],
        diagnostics: &mut DiagnosticList,
    ) {
        if self.recursion_limit.check_and_increment() {
            return;
        }
        let field_set = self.lookup(selections);
        field_set.same_for_common_parents_by_name(self, diagnostics);
        self.recursion_limit.decrement();
    }

    fn same_response_shape_by_name(
        &mut self,
        selections: &'alloc [FieldSelection<'doc>],
        diagnostics: &mut DiagnosticList,
    ) {
        if self.recursion_limit.check_and_increment() {
            return;
        }
        let field_set = self.lookup(selections);
        field_set.same_response_shape_by_name(self, diagnostics);
        self.recursion_limit.decrement();
    }
}

pub(crate) fn validate_selection_set(
    diagnostics: &mut DiagnosticList,
    document: &ExecutableDocument,
    against_type: Option<(&crate::Schema, &NamedType)>,
    selection_set: &SelectionSet,
    context: &mut OperationValidationContext<'_>,
) {
    for selection in &selection_set.selections {
        #[cfg(test)]
        super::record_executable_validation_visit();
        match selection {
            executable::Selection::Field(field) => {
                super::field::validate_field(diagnostics, document, against_type, field, context)
            }
            executable::Selection::FragmentSpread(fragment) => {
                super::fragment::validate_fragment_spread(
                    diagnostics,
                    document,
                    against_type,
                    fragment,
                    context,
                )
            }
            executable::Selection::InlineFragment(inline) => {
                super::fragment::validate_inline_fragment(
                    diagnostics,
                    document,
                    against_type,
                    inline,
                    context,
                )
            }
        }
    }
}
