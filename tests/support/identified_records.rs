use sqlx::PgPool;

/// Gives every record that a test writes with SQL and without an identity the repository its name
/// leads to, as ingest does before it stores a record.
pub async fn identify_records(pool: &PgPool) {
    sqlx::raw_sql(
        "create function identify_test_record() returns trigger language plpgsql as $$
         begin
             new.repository_id := identify_repository(coalesce(
                 to_jsonb(new) ->> 'repository',
                 concat_ws('/', to_jsonb(new) ->> 'host', to_jsonb(new) ->> 'owner',
                           to_jsonb(new) ->> 'name')));
             return new;
         end $$;
         do $$
         declare records text;
         begin
             foreach records in array array['attestations', 'commit_links', 'pushes',
                 'push_commits', 'release_facts', 'deployment_events',
                 'repository_monitoring_events', 'repository_head_observations',
                 'repository_property_history'] loop
                 execute format(
                     'create trigger identify_test_record before insert on %I for each row
                      when (new.repository_id is null) execute function identify_test_record()',
                     records);
             end loop;
         end $$;",
    )
    .execute(pool)
    .await
    .expect("identify the records of the test");
}
