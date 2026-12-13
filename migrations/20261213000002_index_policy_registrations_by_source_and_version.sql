-- no-transaction
create unique index concurrently policy_registrations_source_version_idx
    on policy_registrations (source, path, ref, version_key desc);
