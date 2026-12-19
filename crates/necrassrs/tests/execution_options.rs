//! `ExecutionOptions` is non-exhaustive, so applications build it from the
//! defaults and the setters. This test compiles as a separate crate, like an
//! application, and checks that each setter changes only its own field.

use necrassrs::ExecutionOptions;

#[test]
fn each_setter_changes_only_its_field() {
    let defaults = ExecutionOptions::default();
    let options = defaults
        .introspection(!defaults.introspection)
        .trace_scalars(!defaults.trace_scalars)
        .validation_work_multiplier(1)
        .token_limit(2)
        .request_error_limit(3)
        .introspection_list_depth_limit(4)
        .argument_work_limit(5)
        .field_limit(6)
        .list_item_limit(7)
        .introspection_node_limit(8)
        .variable_depth_limit(9);

    assert_eq!(options.introspection, !defaults.introspection);
    assert_eq!(options.trace_scalars, !defaults.trace_scalars);
    assert_eq!(options.validation_work_multiplier, 1);
    assert_eq!(options.token_limit, 2);
    assert_eq!(options.request_error_limit, 3);
    assert_eq!(options.introspection_list_depth_limit, 4);
    assert_eq!(options.argument_work_limit, 5);
    assert_eq!(options.field_limit, 6);
    assert_eq!(options.list_item_limit, 7);
    assert_eq!(options.introspection_node_limit, 8);
    assert_eq!(options.variable_depth_limit, 9);

    // Setting a field back to its default restores the default options.
    let restored = options
        .introspection(defaults.introspection)
        .trace_scalars(defaults.trace_scalars)
        .validation_work_multiplier(defaults.validation_work_multiplier)
        .token_limit(defaults.token_limit)
        .request_error_limit(defaults.request_error_limit)
        .introspection_list_depth_limit(defaults.introspection_list_depth_limit)
        .argument_work_limit(defaults.argument_work_limit)
        .field_limit(defaults.field_limit)
        .list_item_limit(defaults.list_item_limit)
        .introspection_node_limit(defaults.introspection_node_limit)
        .variable_depth_limit(defaults.variable_depth_limit);
    assert_eq!(restored, defaults);
}
