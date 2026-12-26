use sqlx::PgPool;

// Reads show only repositories whose stored access is fresh and lists the viewer. This lists
// viewer 1 for every repository of three parts the moment a fact names it, so a test that
// ingests facts without a platform sync sees its repository. A repository name of any other
// shape stays invisible.
pub async fn open_repositories(pool: &PgPool) {
    sqlx::raw_sql(
        "create function open_repository() returns trigger language plpgsql as $$
         declare parts text[] := string_to_array(new.repository, '/');
         begin
             if cardinality(parts) = 3 then
                 update repositories
                 set platform = 'github', host = parts[1], named_at = now()
                 where id = new.repository_id and platform is null;
                 insert into repository_inventory
                     (repository_id, platform, host, owner, name, sender, default_branch, archived,
                      fork, first_seen_at, last_seen_at)
                 values (new.repository_id, 'github', parts[1], parts[2], parts[3], 'test', 'main',
                         false, false, now(), now())
                 on conflict do nothing;
                 insert into repository_access (repository_id, coverage, read_at)
                 values (new.repository_id, 'all', now())
                 on conflict do nothing;
                 insert into repository_access_users
                     (repository_id, user_id, permission, administrator)
                 values (new.repository_id, 1, 'pull', false)
                 on conflict do nothing;
             end if;
             return new;
         end $$;
         create trigger open_attestation before insert on attestations
             for each row execute function open_repository();
         create trigger open_release before insert on release_facts
             for each row execute function open_repository();
         create trigger open_deployment before insert on deployment_events
             for each row execute function open_repository();",
    )
    .execute(pool)
    .await
    .expect("list viewer 1 for every repository");
}
