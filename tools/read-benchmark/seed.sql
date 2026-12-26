create temporary table fixture_repositories on commit drop as
select nextval(pg_get_serial_sequence('repositories', 'id')) as id,
       'github.com/' || owner || '/' || name as identity, listed.*
from (
    select r.owner, r.name, r.head, r.profile, r.properties,
           row_number() over (order by r.owner, r.name) as ordinal
    from fixture
    cross join lateral jsonb_to_recordset(data->'repositories') as r(
        owner text, name text, head text, profile text, properties jsonb
    )
    order by ordinal
) as listed;

insert into repositories (id, name, platform, host, platform_id, named_at)
overriding system value
select id, identity, 'github', 'github.com', ordinal, epoch - interval '1 year'
from fixture_repositories cross join fixture;

insert into repository_names (name, repository_id) select identity, id from fixture_repositories;

create temporary table fixture_runs on commit drop as
select r.*, known.id as repository_id, known.identity
from fixture
cross join lateral jsonb_to_recordset(data->'attestations') as r(
    owner text, repository text, id uuid, commit text, received_at timestamptz,
    overall text, version text, target text, rule_group integer
)
join fixture_repositories as known on (known.owner, known.name) = (r.owner, r.repository);

create temporary table fixture_hook_runs on commit drop as
select r.*, known.id as repository_id, known.identity
from fixture
cross join lateral jsonb_to_recordset(data->'hook_runs') as r(
    owner text, repository text, id uuid, run_id uuid, received_at timestamptz, rule_group integer
)
join fixture_repositories as known on (known.owner, known.name) = (r.owner, r.repository);

-- Check attestations carry a commit, Git-hook runs a run ID that push records link to commits.
create temporary table fixture_attestations on commit drop as
select id, received_at, repository_id, identity, commit, 'check' as point, overall, rule_group, null::uuid as run_id
from fixture_runs
union all
select id, received_at, repository_id, identity, null, 'pre-commit', 'PASS', rule_group, run_id
from fixture_hook_runs;

create temporary table fixture_policies on commit drop as
select r.*, 'github.com/' || r.owner || '/' || r.repository as source
from fixture
cross join lateral jsonb_to_recordset(data->'policies') as r(
    owner text, repository text, classes jsonb, assignments jsonb, waivers jsonb
);

insert into repository_inventory
    (repository_id, platform, host, owner, name, sender, default_branch, archived, fork,
     first_seen_at, last_seen_at, last_activity_at)
select id, 'github', 'github.com', owner, name, 'benchmark', 'main', false, false,
       epoch - interval '1 year', epoch, epoch - interval '1 day'
from fixture_repositories cross join fixture;

insert into repository_access (repository_id, coverage, read_at)
select id, 'all', now()
from fixture_repositories;

-- Viewer 1 is listed on every repository, with push access on every tenth one. The other rows walk
-- through a population of four times the larger of the viewers and the rows per repository, so
-- that no user repeats on a repository.
insert into repository_access_users
    (repository_id, user_id, permission, administrator)
select r.id,
       case when n = 0 then 1
            else 2 + ((r.ordinal + n - 1) % (4 * greatest(f.viewers, f.access_per_repository) - 1))
       end,
       case when n = 0 and r.ordinal % 10 = 0 then 'push' else 'pull' end, false
from fixture_repositories r
cross join fixture f
cross join lateral generate_series(0, f.access_per_repository - 1) n;

insert into repository_properties (repository_id, properties, since, coverage)
select id, properties, epoch - interval '1 day', 'known'
from fixture_repositories cross join fixture;

insert into repository_property_history
    (repository_id, platform, host, owner, name, properties, coverage, observed_at)
select id, 'github', 'github.com', owner, name, properties, 'known', epoch - interval '1 day'
from fixture_repositories cross join fixture
order by owner, name;

insert into collector_heartbeats (sender, platform, host, scope, completed_at)
select 'benchmark', 'github', 'github.com', 'benchmark/*', epoch from fixture;

insert into repository_head_observations
    (repository_id, platform, host, owner, name, sender, branch, commit_sha, committed_at,
     observed_at, received_at)
select repository_id, 'github', 'github.com', owner, repository, 'benchmark', 'main', commit,
       received_at - interval '2 seconds', received_at - interval '1 second', received_at
from fixture_runs
union all
select id, 'github', 'github.com', owner, name, 'benchmark', 'main', head,
       epoch - interval '2 days', epoch - interval '2 days', epoch - interval '2 days'
from fixture_repositories cross join fixture
where profile in ('overdue', 'never_integrated');

insert into rule_registrations
    (source, path, id, version, kind, name, description, digest, sender, commit_sha, registered_at)
select 'github.com/benchmark/rules', 'checks', 'check-' || n, '1.0', 'check',
       'Benchmark check ' || lpad(n::text, 3, '0'), 'Synthetic check for the read benchmark.',
       'v1:sha256:' || encode(sha256(('check-' || n)::bytea), 'hex'),
       'benchmark', repeat('a', 64), epoch - interval '1 year'
from fixture cross join generate_series(0, set_members * 120 - 1) n;

insert into rule_set_registrations
    (source, path, id, version, name, description, members, digest, sender, commit_sha, registered_at)
select 'github.com/benchmark/rules', 'sets', 'set-' || n, '1.0',
       'Benchmark set ' || lpad(n::text, 3, '0'), 'Synthetic Rule Set for the read benchmark.',
       (select json_agg(json_build_object(
           'source', source, 'path', path, 'id', id, 'version', version, 'enabled', true
       ) order by id)
        from rule_registrations
        where id in (select 'check-' || (n * set_members + i) from generate_series(0, set_members - 1) i)),
       'v1:sha256:' || encode(sha256(('set-' || n)::bytea), 'hex'),
       'benchmark', repeat('a', 64), epoch - interval '1 year'
from fixture cross join generate_series(0, 119) n;

insert into policy_states
    (source, path, ref, version, commit_sha, document, digest, sender, registered_at, became_current,
     repository_id)
select p.source, '.', 'refs/heads/main', '1.' || n, r.head,
       jsonb_build_object('kind', 'please-behave/policy', 'format', 2, 'version', '1.' || n,
                          'classes', p.classes, 'assignments', p.assignments,
                          'waivers', p.waivers),
       'v2:sha256:' || encode(sha256((p.source || '@1.' || n)::bytea), 'hex'),
       p.source, epoch - interval '1 day' * (10 - n), true, identify_repository(p.source)
from fixture_policies p
join fixture_repositories r on (r.owner, r.name) = (p.owner, p.repository)
cross join fixture cross join generate_series(1, 10) n;

insert into owner_administrators (platform, host, owner, coverage, read_at)
select 'github', 'github.com', owner, 'known', now()
from (select distinct owner from fixture_repositories) owners;

insert into owner_administrator_users (platform, host, owner, user_id)
select 'github', 'github.com', owner, 1
from (select distinct owner from fixture_repositories) owners;

insert into policy_binding_events
    (platform, host, owner, source, path, ref, event, actor_id, actor_name, occurred_at,
     repository_id)
select 'github', 'github.com', owner, source, '.', 'refs/heads/main',
       case when n = 2 then 'unbound' else 'bound' end, 1, 'Benchmark viewer',
       epoch - interval '1 day' * (3 - n), identify_repository(source)
from fixture_policies
cross join fixture cross join generate_series(1, 3) n
order by n, owner, source;

create temporary table fixture_results on commit drop as
select a.id as attestation_id, m.position::integer as position, r.*,
       case when m.position = 0 then a.overall else 'PASS' end as status
from fixture_attestations a
cross join fixture f
cross join lateral generate_series(0, 2 * f.set_members - 1) as m(position)
join rule_registrations r
  on r.id = 'check-' || ((case when m.position < f.set_members then 0 else a.rule_group end)
                         * f.set_members + m.position % f.set_members);

create temporary table fixture_documents on commit drop as
select attestation_id, jsonb_agg(jsonb_build_object(
    'id', id, 'kind', kind, 'status', status,
    'rule', jsonb_build_object(
        'source', source, 'path', path, 'id', id, 'version', version, 'digest', digest
    )
) order by position) as results
from fixture_results group by attestation_id;

insert into attestations
    (id, received_at, sender, repository_id, repository, commit_sha, execution_points, overall,
     schema_version, document, rule_sets, run_id)
select a.id, a.received_at, 'benchmark', a.repository_id, a.identity, a.commit, array[a.point], a.overall, 1,
       jsonb_build_object('sender', 'benchmark', 'auth_method', 'github_oidc',
           'attestation', jsonb_strip_nulls(jsonb_build_object(
               'schema_version', 1, 'repository', a.identity, 'commit', a.commit,
               'run_id', a.run_id, 'execution_points', array[a.point], 'overall', a.overall,
               'results', documents.results, 'rule_sets', bindings.value
           ))), bindings.value, a.run_id
from fixture_attestations a
join fixture_documents documents on documents.attestation_id = a.id
cross join lateral (
    select jsonb_agg(jsonb_build_object(
        'source', source, 'path', path, 'id', id, 'version', version,
        'execution_points', array[a.point]
    ) order by id) as value
    from rule_set_registrations where id in ('set-0', 'set-' || a.rule_group)
) bindings;

insert into attestation_results
    (attestation_id, position, rule_id, kind, status, rule_source,
     rule_path, rule_local_id, rule_version, rule_digest)
select attestation_id, position, id, kind, status, source, path, id, version, digest
from fixture_results;

insert into release_facts
    (repository_id, repository, version, commit_sha, sender, auth_method, received_at)
select repository_id, identity, version, commit, 'benchmark', 'github_oidc', received_at + interval '1 second'
from fixture_runs;

insert into deployment_targets (owner, name, description)
select 'benchmark', target, 'Synthetic deployment target'
from unnest(array['staging', 'production', 'canary']) target;

insert into deployment_events
    (sender, target_name, repository_id, repository, version, commit_sha, auth_method, received_at)
select 'benchmark', target, repository_id, identity,
       case when target <> 'canary' then version end,
       case when target = 'canary' then commit end,
       'github_oidc', received_at + interval '2 seconds'
from fixture_runs order by received_at;

create temporary table fixture_pushes on commit drop as
select known.id as repository_id, known.identity,
       (p.push->>'received_at')::timestamptz as received_at, p.push, p.ordinal
from fixture
cross join lateral jsonb_array_elements(data->'pushes') with ordinality as p(push, ordinal)
join fixture_repositories as known
  on (known.owner, known.name) = (p.push->>'owner', p.push->>'repository');

insert into pushes (repository_id, repository, sender, received_at, truncated)
select repository_id, identity, 'benchmark', received_at, false from fixture_pushes order by ordinal;

-- A push is the only one of its repository at its time, which maps it to its stored row.
create temporary table fixture_stored_pushes on commit drop as
select f.push, f.repository_id, f.identity, p.id
from fixture_pushes f
join pushes p on (p.repository_id, p.received_at) = (f.repository_id, f.received_at);

insert into push_ref_updates (push_id, position, ref_name, old_sha, new_sha)
select p.id, u.position - 1, u.ref_update->>'ref', u.ref_update->>'old', u.ref_update->>'new'
from fixture_stored_pushes p
cross join lateral jsonb_array_elements(p.push->'ref_updates') with ordinality as u(ref_update, position)
order by p.id, u.position;

insert into push_commits (push_id, repository_id, repository, position, commit_sha)
select p.id, p.repository_id, p.identity, c.position - 1, c.pushed->>'commit'
from fixture_stored_pushes p
cross join lateral jsonb_array_elements(p.push->'commits') with ordinality as c(pushed, position)
order by p.id, c.position;

insert into commit_links (run_id, repository_id, repository, sender, commit_sha, push_id)
select r.run_id::uuid, p.repository_id, p.identity, 'benchmark', c.pushed->>'commit', p.id
from fixture_stored_pushes p
cross join lateral jsonb_array_elements(p.push->'commits') with ordinality as c(pushed, position)
cross join lateral jsonb_array_elements_text(c.pushed->'run_ids') with ordinality as r(run_id, position)
order by p.id, c.position, r.position;
