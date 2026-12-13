-- no-transaction
create index concurrently policy_assignment_classes_class_idx
    on policy_assignment_classes (source, path, ref, version_key, class_id, position);
