-- no-transaction
create index concurrently rule_set_versions_seen_version_idx
    on rule_set_versions_seen (rule_set_source, rule_set_path, rule_set_id, version);
