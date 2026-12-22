-- no-transaction
create index concurrently policy_state_assignment_classes_class_idx
    on policy_state_assignment_classes (state_id, class_id, position);
