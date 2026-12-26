-- Keys everything the ledger keeps by the identity of the repository (why:DEC-0081). It runs in one
-- transaction while no instance runs, so a failure leaves the schema of release 3 as it was.
set local lock_timeout = '10s';

-- Every name that a record or the inventory carries leads to a repository.
create temporary table received on commit drop as
select name, repository_id, min(at) as first_at
from (
    select repository as name, repository_id, received_at as at from attestations
    union all
    select repository, repository_id, null from commit_links
    union all
    select repository, repository_id, received_at from pushes
    union all
    select repository, repository_id, null from push_commits
    union all
    select repository, repository_id, received_at from release_facts
    union all
    select repository, repository_id, received_at from deployment_events
    union all
    select repository, repository_id, occurred_at from repository_monitoring_events
    union all
    select repository, repository_id, observed_at from repository_head_observations
    union all
    select host || '/' || owner || '/' || name, repository_id, observed_at
    from repository_property_history
) as records
group by name, repository_id;

with named as (
    insert into repositories (name)
    select name from received
    union
    select repository from repository_inventory
    except
    select name from repository_names
    returning id, name
)
insert into repository_names (name, repository_id) select name, id from named;

-- Registers the repositories that only the inventory knows. Those that share a number are one, which
-- is the registered one or else the one seen last.
create temporary table unregistered on commit drop as
select r.id, i.platform, i.host, i.platform_id, i.last_seen_at,
       coalesce(known.id, first_value(r.id) over (
           partition by i.platform, i.host, i.platform_id,
                        case when i.platform_id is null then r.id end
           order by i.gone_at desc nulls first, i.last_seen_at desc, r.id)) as identity
from repository_inventory as i
join repository_names as n on n.name = i.repository
join repositories as r on r.id = n.repository_id and r.platform is null
left join repositories as known
  on (known.platform, known.host, known.platform_id) = (i.platform, i.host, i.platform_id);

update repository_names as n set repository_id = u.identity
from unregistered as u where n.repository_id = u.id and u.identity <> u.id;

update received as d set repository_id = u.identity
from unregistered as u where d.repository_id = u.id and u.identity <> u.id;

do $$
declare
    records text;
begin
    foreach records in array array['attestations', 'commit_links', 'pushes', 'push_commits',
                                   'release_facts', 'deployment_events',
                                   'repository_monitoring_events', 'repository_head_observations',
                                   'repository_property_history'] loop
        execute format('drop trigger %I on %I', records || '_repository', records);
        execute format(
            'update %I as r set repository_id = u.identity
             from unregistered as u where r.repository_id = u.id and u.identity <> u.id', records);
        execute format(
            'update %I as r set repository_id = n.repository_id
             from repository_names as n where r.repository_id is null and n.name = %s', records,
            case when records = 'repository_property_history'
                 then 'r.host || ''/'' || r.owner || ''/'' || r.name' else 'r.repository' end);
        execute format('alter table %I alter column repository_id set not null', records);
    end loop;
end
$$;

drop function identify_record();
drop function identify_platform_fact();

delete from repositories
where id in (select id from unregistered where identity <> id);

update repositories as r
set platform = u.platform, host = u.host, platform_id = u.platform_id, named_at = u.last_seen_at
from unregistered as u
where r.id = u.id and u.identity = u.id;

update received as d set repository_id = n.repository_id
from repository_names as n
where d.repository_id is null and n.name = d.name;

-- The repositories that held a name, each from the first record or the registration under it. State
-- under a name belongs to the one that held it at its time.
create temporary table held on commit drop as
select name, repository_id,
       case when row_number() over holders = 1 then '-infinity' else since end as since,
       coalesce(lead(since) over holders, 'infinity') as until,
       count(*) over (partition by name) > 1 as reused
from (
    select h.name, h.repository_id,
           coalesce(least(min(h.first_at), min(r.named_at) filter (where r.name = h.name)),
                    'infinity') as since
    from (
        select name, repository_id, first_at from received
        union all
        select name, repository_id, null from repository_names
        union all
        select name, id, null from repositories
    ) as h
    join repositories as r on r.id = h.repository_id
    group by h.name, h.repository_id
) as holders
window holders as (partition by name order by since, repository_id);

-- What a name counted cannot be divided among the repositories that held it. The backfills count
-- them again.
create temporary table divided on commit drop as
select distinct repository_id from held where reused;

-- The newest releases are computed again below and must not keep a repeated version.
alter table repository_current_releases
    drop constraint repository_current_releases_repository_version_fkey;

-- A release version of a repository is recorded once. The report received first wins, as on receipt.
delete from release_facts as r
using release_facts as first
where first.repository_id = r.repository_id and first.version = r.version
  and (first.received_at, first.repository) < (r.received_at, r.repository);

alter table release_facts drop constraint release_facts_pkey;
alter table release_facts add primary key (repository_id, version);

-- An observation that repeats the head observed before states nothing new. Only a rename left them.
delete from repository_head_observations as o
using (
    select platform, host, owner, name, branch, observed_at, commit_sha,
           lag(commit_sha) over observations = commit_sha
               and lag((host, owner, name)) over observations <> (host, owner, name) as repeated
    from repository_head_observations
    window observations as (
        partition by repository_id, branch order by observed_at, commit_sha, host, owner, name)
) as p
where p.repeated
  and (o.platform, o.host, o.owner, o.name, o.branch, o.observed_at, o.commit_sha)
      = (p.platform, p.host, p.owner, p.name, p.branch, p.observed_at, p.commit_sha);

alter table repository_head_observations drop constraint repository_head_observations_pkey;
alter table repository_head_observations
    add primary key (repository_id, branch, observed_at, commit_sha);

alter table attestations add foreign key (repository_id) references repositories (id);
alter table commit_links add foreign key (repository_id) references repositories (id);
alter table pushes add foreign key (repository_id) references repositories (id);
alter table push_commits add foreign key (repository_id) references repositories (id);
alter table release_facts add foreign key (repository_id) references repositories (id);
alter table deployment_events add foreign key (repository_id) references repositories (id);
alter table repository_monitoring_events add foreign key (repository_id) references repositories (id);
alter table repository_head_observations add foreign key (repository_id) references repositories (id);
alter table repository_property_history add foreign key (repository_id) references repositories (id);

drop index attestations_latest_context_idx, attestations_latest_idx,
           attestations_repository_commit_idx, attestations_repository_context_recent_idx,
           commit_links_commit_idx, push_commits_commit_idx, deployment_events_current_idx,
           deployment_events_repository_recent_idx, repository_monitoring_events_repository_time_idx,
           repository_head_observations_commit_idx, repository_property_history_repository_time_idx;

create index attestations_latest_context_idx
    on attestations (repository_id, execution_points, context nulls first, received_at desc, id desc)
    where commit_sha is not null;
create index attestations_latest_idx
    on attestations (repository_id, execution_points, received_at desc, id desc);
create index attestations_repository_commit_idx on attestations (repository_id, commit_sha);
create index attestations_repository_context_recent_idx
    on attestations (repository_id, context nulls first, received_at desc, id desc)
    include (execution_points);
create index commit_links_commit_idx on commit_links (repository_id, commit_sha, id);
create index pushes_repository_idx on pushes (repository_id);
create index push_commits_commit_idx on push_commits (repository_id, commit_sha);
create index deployment_events_current_idx
    on deployment_events (sender, target_name, repository_id, received_at desc, id desc);
create index deployment_events_repository_recent_idx
    on deployment_events (repository_id, received_at desc, id desc);
create index repository_monitoring_events_repository_time_idx
    on repository_monitoring_events (repository_id, occurred_at desc, id desc);
create index repository_head_observations_commit_idx
    on repository_head_observations (repository_id, commit_sha);
create index repository_property_history_repository_time_idx
    on repository_property_history (repository_id, observed_at desc, id desc);

-- An administrator of an owner finds the unverified repositories that name the owner.
create index repositories_unverified_idx
    on repositories (split_part(name, '/', 1), split_part(name, '/', 2)) where platform is null;

-- The inventory row of the current name describes the repository, seen first when any of its names
-- was. An earlier repository of a reused name has lost its row to the one that took the name, and
-- counts as deleted since then.
create temporary table former_inventory on commit drop as
select distinct on (r.id)
       r.id as repository_id, i.platform, i.host, i.owner, i.name as former_name,
       h.since as held_since, r.name as repository, i.sender, i.default_branch, i.archived, i.fork,
       least(greatest(min(i.first_seen_at) over (partition by r.id), h.since), i.last_seen_at)
           as first_seen_at,
       i.last_seen_at, i.last_activity_at, i.gone_at, i.gone_sender, i.public, i.ownership_file
from repository_inventory as i
join repository_names as n on n.name = i.repository
join repositories as r on r.id = n.repository_id
join held as h on (h.name, h.repository_id) = (i.repository, r.id)
order by r.id, i.repository = r.name desc, i.gone_at desc nulls first, i.last_seen_at desc;

insert into former_inventory
select r.id, r.platform, r.host, i.owner, null, null, r.name, i.sender, i.default_branch, false,
       false, least(i.first_seen_at, r.named_at), r.named_at, null,
       greatest(case when h.until < 'infinity' then h.until else now() end,
                r.named_at + interval '1 microsecond'),
       i.sender, null, null
from repositories as r
join repository_inventory as i on i.repository = r.name
join held as h on (h.name, h.repository_id) = (r.name, r.id)
where r.platform is not null
  and r.id not in (select repository_id from former_inventory);

create temporary table former_access on commit drop as
select i.repository_id, a.coverage, a.read_at, a.platform, a.host, a.owner, a.name
from former_inventory as i
join repository_access as a
  on (a.platform, a.host, a.owner, a.name) = (i.platform, i.host, i.owner, i.former_name)
where a.read_at >= i.held_since;

create temporary table former_access_users on commit drop as
select a.repository_id, u.user_id, u.permission, u.administrator
from former_access as a
join repository_access_users as u using (platform, host, owner, name);

create temporary table former_properties on commit drop as
select i.repository_id, p.properties, p.since, p.coverage
from former_inventory as i
join repository_properties as p
  on (p.platform, p.host, p.owner, p.name) = (i.platform, i.host, i.owner, i.former_name)
where p.since >= i.held_since;

drop table repository_access_users, repository_access, repository_properties, repository_inventory,
           repository_current_heads, repository_current_evidenced_heads,
           repository_current_observation_gaps;

create table repository_inventory (
    repository_id bigint primary key references repositories (id),
    platform text not null check (platform <> ''),
    host text not null check (host <> '' and position('/' in host) = 0),
    owner text not null check (owner <> '' and position('/' in owner) = 0),
    name text not null check (name <> '' and position('/' in name) = 0),
    sender text not null check (sender <> ''),
    default_branch text not null check (default_branch <> ''),
    archived boolean not null,
    fork boolean not null,
    first_seen_at timestamptz not null,
    last_seen_at timestamptz not null,
    last_activity_at timestamptz,
    gone_at timestamptz,
    gone_sender text check (gone_sender <> ''),
    public boolean,
    ownership_file text,
    check (first_seen_at <= last_seen_at),
    check (gone_at > last_seen_at),
    check ((gone_at is null) = (gone_sender is null))
);
insert into repository_inventory
select repository_id, platform, host, split_part(repository, '/', 2), split_part(repository, '/', 3),
       sender, default_branch, archived, fork, first_seen_at, last_seen_at, last_activity_at,
       gone_at, gone_sender, public, ownership_file
from former_inventory;
create index repository_inventory_owner_idx on repository_inventory (platform, host, owner);

create table repository_access (
    repository_id bigint primary key references repository_inventory (repository_id),
    coverage text not null check (coverage in ('all', 'administrators')),
    read_at timestamptz not null
);
insert into repository_access select repository_id, coverage, read_at from former_access;

create table repository_access_users (
    repository_id bigint not null references repository_access (repository_id),
    user_id bigint not null check (user_id > 0),
    permission text not null check (permission in ('pull', 'triage', 'push', 'maintain', 'admin')),
    administrator boolean not null,
    primary key (repository_id, user_id)
);
insert into repository_access_users select * from former_access_users;
create index repository_access_users_user_idx on repository_access_users (user_id, repository_id);

create table repository_properties (
    repository_id bigint primary key references repositories (id),
    properties jsonb not null check (jsonb_typeof(properties) = 'object'),
    since timestamptz not null,
    coverage text not null check (coverage in ('known', 'unknown'))
);
insert into repository_properties select * from former_properties;

create table repository_current_heads (
    repository_id bigint primary key references repositories (id),
    branch text not null check (branch <> ''),
    commit_sha text not null
        check (commit_sha collate "C" ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    committed_at timestamptz not null,
    observed_at timestamptz not null
);
insert into repository_current_heads
select distinct on (repository_id) repository_id, branch, commit_sha, committed_at, observed_at
from repository_head_observations
order by repository_id, observed_at desc, branch desc, commit_sha desc;

create table repository_current_evidenced_heads (
    repository_id bigint primary key references repositories (id),
    branch text not null check (branch <> ''),
    commit_sha text not null
        check (commit_sha collate "C" ~ '^([0-9a-f]{40}|[0-9a-f]{64})$'),
    observed_at timestamptz not null
);
insert into repository_current_evidenced_heads
select distinct on (repository_id) repository_id, branch, commit_sha, observed_at
from repository_head_observations as observed
where exists (
    select 1 from attestations as a
    where a.repository_id = observed.repository_id
      and a.commit_sha = observed.commit_sha
      and a.execution_points @> array['check'])
order by repository_id, observed_at desc, branch desc, commit_sha desc;

create table repository_current_observation_gaps (
    repository_id bigint primary key references repositories (id),
    first_uncovered_at timestamptz,
    observed_heads_since_evidence bigint not null check (observed_heads_since_evidence >= 0),
    check ((observed_heads_since_evidence > 0) = (first_uncovered_at is not null))
);
insert into repository_current_observation_gaps
select o.repository_id, min(o.observed_at) filter (where o.uncovered),
       count(*) filter (where o.uncovered)
from (
    select observed.repository_id, observed.observed_at,
           evidenced.repository_id is null
           or (observed.observed_at, observed.branch, observed.commit_sha)
              > (evidenced.observed_at, evidenced.branch, evidenced.commit_sha) as uncovered
    from repository_head_observations as observed
    left join repository_current_evidenced_heads as evidenced using (repository_id)
) as o
group by o.repository_id;

-- The newest records of each kind follow from the records.
drop table repository_current_attestations, repository_current_releases,
           repository_current_deployments;

create table repository_current_attestations (
    repository_id bigint not null references repositories (id),
    execution_points text[] not null,
    context text check (char_length(context) between 1 and 128),
    attestation_id uuid not null references attestations (id),
    sender text not null,
    commit_sha text check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    overall text not null check (overall in ('PASS', 'FAIL', 'ERROR')),
    received_at timestamptz not null
);
insert into repository_current_attestations
select a.repository_id, a.execution_points, a.context, a.id, a.sender, a.commit_sha, a.overall,
       a.received_at
from (
    select distinct on (repository_id, execution_points, context) id
    from attestations
    where commit_sha is not null
    order by repository_id, execution_points, context nulls first, received_at desc, id desc
) as newest
join attestations as a using (id);
create unique index repository_current_attestations_key_idx
    on repository_current_attestations (repository_id, execution_points, coalesce(context, ''));

create table repository_current_releases (
    repository_id bigint primary key references repositories (id),
    version text not null check (char_length(version) between 1 and 256),
    commit_sha text not null check (commit_sha ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    received_at timestamptz not null,
    foreign key (repository_id, version) references release_facts (repository_id, version)
);
insert into repository_current_releases
select distinct on (repository_id) repository_id, version, commit_sha, received_at
from release_facts
order by repository_id, received_at desc, version desc;

create table repository_current_deployments (
    repository_id bigint not null references repositories (id),
    sender text not null,
    target_name text not null,
    deployment_event_id bigint not null references deployment_events (id),
    version text check (char_length(version) between 1 and 256),
    commit_sha text check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    received_at timestamptz not null,
    primary key (repository_id, sender, target_name),
    foreign key (sender, target_name) references deployment_targets (owner, name),
    check ((version is null) <> (commit_sha is null))
);
insert into repository_current_deployments
select distinct on (repository_id, sender, target_name)
       repository_id, sender, target_name, id, version, commit_sha, received_at
from deployment_events
order by repository_id, sender, target_name, received_at desc, id desc;

-- The completeness of the newest check of a repository was kept under the name the check came with.
create temporary table former_completeness on commit drop as
select newest.repository_id, c.rule_set_source, c.rule_set_path, c.rule_set_id, c.version,
       c.attestation_id, c.registered, c.complete, c.non_passing_members
from (
    select distinct on (repository_id) repository_id, attestation_id
    from repository_current_attestations
    where execution_points @> array['check']
    order by repository_id, received_at desc, attestation_id desc
) as newest
join repository_current_rule_set_completeness as c using (attestation_id);

drop table repository_current_rule_set_completeness;
create table repository_current_rule_set_completeness (
    repository_id bigint not null references repositories (id),
    rule_set_source text not null check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text not null check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text not null check (char_length(rule_set_id) between 1 and 128),
    version text not null check (
        char_length(version) <= 64
        and version ~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))?$'),
    attestation_id uuid not null references attestations (id),
    registered boolean not null,
    complete boolean not null,
    non_passing_members jsonb not null default '[]'
        check (jsonb_typeof(non_passing_members) = 'array'),
    primary key (repository_id, rule_set_source, rule_set_path, rule_set_id, version),
    check (registered or (not complete and non_passing_members = '[]'))
);
insert into repository_current_rule_set_completeness select * from former_completeness;
create index repository_current_rule_set_completeness_set_idx
    on repository_current_rule_set_completeness
        (rule_set_source, rule_set_path, rule_set_id, version);

-- The policy state of the current name. A backfill computes it again for every repository.
create temporary table current_names on commit drop as
select r.id as repository_id, r.name as repository
from repositories as r
join repository_inventory as i on i.repository_id = r.id
where r.id not in (select repository_id from divided);

create temporary table former_requirements on commit drop as
select n.repository_id, k.rule_set_source, k.rule_set_path, k.rule_set_id, k.evidenced
from repository_policy_requirements as k join current_names as n using (repository);

create temporary table former_stages on commit drop as
select n.repository_id, s.rule_set_source, s.rule_set_path, s.rule_set_id, s.policy_source,
       s.policy_path, s.policy_ref, s.assignment, s.stage_date, s.minimum_version, s.policy_state
from repository_policy_requirement_stages as s join current_names as n using (repository);

create temporary table former_waivers on commit drop as
select n.repository_id, w.rule_set_source, w.rule_set_path, w.rule_set_id, w.policy_source,
       w.policy_path, w.policy_ref, w.reason, w.expires, w.policy_state
from repository_policy_waivers as w join current_names as n using (repository);

create temporary table former_summaries on commit drop as
select n.repository_id, s.applies_from, s.outcome, s.reasons, s.unmet_since
from repository_policy_summaries as s join current_names as n using (repository);

drop table repository_policy_waivers, repository_policy_requirement_stages,
           repository_policy_requirements, repository_policy_summaries;

create table repository_policy_requirements (
    repository_id bigint not null references repositories (id),
    rule_set_source text not null check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text not null check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text not null check (char_length(rule_set_id) between 1 and 128),
    evidenced boolean not null,
    primary key (repository_id, rule_set_source, rule_set_path, rule_set_id)
);
insert into repository_policy_requirements select * from former_requirements;

create table repository_policy_requirement_stages (
    repository_id bigint not null,
    rule_set_source text not null,
    rule_set_path text not null,
    rule_set_id text not null,
    policy_source text not null check (char_length(policy_source) between 1 and 256),
    policy_path text not null check (char_length(policy_path) between 1 and 256),
    policy_ref text not null check (char_length(policy_ref) between 1 and 255),
    assignment integer not null check (assignment >= 0),
    stage_date date not null,
    minimum_version text not null check (
        char_length(minimum_version) <= 64
        and minimum_version collate "C"
            ~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))?$'),
    minimum_version_key numeric[] not null generated always as (array[
        split_part(minimum_version, '.', 1)::numeric,
        split_part(minimum_version, '.', 2)::numeric,
        coalesce(nullif(split_part(minimum_version, '.', 3), '')::numeric, 0)]) stored,
    policy_state bigint,
    primary key (repository_id, rule_set_source, rule_set_path, rule_set_id, policy_source,
                 policy_path, policy_ref, assignment, stage_date),
    foreign key (repository_id, rule_set_source, rule_set_path, rule_set_id)
        references repository_policy_requirements on delete cascade
);
insert into repository_policy_requirement_stages
    (repository_id, rule_set_source, rule_set_path, rule_set_id, policy_source, policy_path,
     policy_ref, assignment, stage_date, minimum_version, policy_state)
select * from former_stages;

create table repository_policy_waivers (
    repository_id bigint not null,
    rule_set_source text not null,
    rule_set_path text not null,
    rule_set_id text not null,
    policy_source text not null check (char_length(policy_source) between 1 and 256),
    policy_path text not null check (char_length(policy_path) between 1 and 256),
    policy_ref text not null check (char_length(policy_ref) between 1 and 255),
    reason text not null check (char_length(reason) between 1 and 1024),
    expires date not null,
    policy_state bigint,
    primary key (repository_id, rule_set_source, rule_set_path, rule_set_id),
    foreign key (repository_id, rule_set_source, rule_set_path, rule_set_id)
        references repository_policy_requirements on delete cascade
);
insert into repository_policy_waivers select * from former_waivers;

create table repository_policy_summaries (
    repository_id bigint not null references repositories (id),
    applies_from date not null,
    outcome text not null check (
        outcome in ('no_evidence', 'missing', 'outdated', 'failing', 'waived', 'met')),
    reasons jsonb not null check (jsonb_typeof(reasons) = 'array'),
    unmet_since timestamptz,
    primary key (repository_id, applies_from)
);
insert into repository_policy_summaries select * from former_summaries;

-- The history of a former name ends where that of the next name begins, the current one last. A
-- Rule Set that the next name does not continue is no longer required from then on.
create temporary table former_intervals on commit drop as
with owned as (
    select h.repository_id, h.name = r.name as is_current, i.*
    from repository_state_intervals as i
    join held as h on h.name = i.repository and i.valid_from >= h.since and i.valid_from < h.until
    join repositories as r on r.id = h.repository_id
), spans as (
    select repository_id, repository, is_current, min(valid_from) as began
    from owned
    group by repository_id, repository, is_current
), cuts as (
    select repository_id, repository,
           min(began) over (partition by repository_id order by is_current, began, repository
                            rows between 1 following and unbounded following) as ends
    from spans
), carried as (
    select o.*, c.ends
    from owned as o
    join cuts as c using (repository_id, repository)
    where c.ends is null or o.valid_from < c.ends
), open_rule_sets as (
    select distinct on (repository_id, repository, rule_set_source, rule_set_path, rule_set_id) *
    from carried
    where dimension = 'rule_set' and ends is not null
    order by repository_id, repository, rule_set_source, rule_set_path, rule_set_id,
             valid_from desc, id desc
)
select id, repository_id, dimension, rule_set_source, rule_set_path, rule_set_id, outcome, step,
       valid_from, forecast, written_at
from carried
union all
select null, o.repository_id, o.dimension, o.rule_set_source, o.rule_set_path, o.rule_set_id,
       'not_required', null, o.ends, false, now()
from open_rule_sets as o
where o.outcome <> 'not_required'
  and not exists (
      select 1 from carried as next
      where (next.repository_id, next.rule_set_source, next.rule_set_path, next.rule_set_id,
             next.valid_from)
            = (o.repository_id, o.rule_set_source, o.rule_set_path, o.rule_set_id, o.ends));

drop table repository_state_intervals;
create table repository_state_intervals (
    id bigint generated always as identity primary key,
    repository_id bigint not null references repositories (id),
    dimension text not null check (dimension in ('status', 'rule_set')),
    rule_set_source text check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text check (char_length(rule_set_id) between 1 and 128),
    outcome text not null check (char_length(outcome) between 1 and 64),
    step integer check (step >= 0),
    valid_from timestamptz not null,
    forecast boolean not null default false,
    written_at timestamptz not null default now(),
    check ((dimension = 'status')
           = (rule_set_source is null and rule_set_path is null and rule_set_id is null)),
    check (dimension = 'status'
           or (rule_set_source is not null and rule_set_path is not null
               and rule_set_id is not null))
);
insert into repository_state_intervals
    (repository_id, dimension, rule_set_source, rule_set_path, rule_set_id, outcome, step,
     valid_from, forecast, written_at)
select repository_id, dimension, rule_set_source, rule_set_path, rule_set_id, outcome, step,
       valid_from, forecast, written_at
from former_intervals
order by id nulls first;
create index repository_state_intervals_dimension_idx
    on repository_state_intervals (
        repository_id, dimension, coalesce(rule_set_source, ''), coalesce(rule_set_path, ''),
        coalesce(rule_set_id, ''), valid_from desc, id desc);
create index repository_state_intervals_repository_time_idx
    on repository_state_intervals (repository_id, valid_from);
create index repository_state_intervals_rule_set_idx
    on repository_state_intervals (
        repository_id, coalesce(rule_set_source, ''), coalesce(rule_set_path, ''),
        coalesce(rule_set_id, ''), valid_from desc, id desc)
    include (rule_set_source, rule_set_path, rule_set_id, outcome)
    where dimension = 'rule_set';
create index repository_state_intervals_status_idx
    on repository_state_intervals (repository_id, valid_from desc, id desc)
    include (outcome, step)
    where dimension = 'status';

-- The day on which a name was taken belongs to the repository that held it before.
create temporary table former_days on commit drop as
select distinct on (h.repository_id, d.day)
       h.repository_id, d.day, d.state, d.verdict, d.monitoring, d.met, d.failing, d.outdated,
       d.missing, d.no_evidence, d.waived, d.seen
from repository_days as d
join held as h
  on h.name = d.repository and d.day > h.since::date
 and (h.until = 'infinity' or d.day <= h.until::date)
join repositories as r on r.id = h.repository_id
order by h.repository_id, d.day, h.name = r.name desc, h.name;

drop table repository_days;
create table repository_days (
    repository_id bigint not null references repositories (id),
    day date not null,
    state smallint check (state between 0 and 4),
    verdict smallint check (verdict between 0 and 2),
    monitoring smallint check (monitoring between 0 and 1),
    met smallint not null check (met >= 0),
    failing smallint not null check (failing >= 0),
    outdated smallint not null check (outdated >= 0),
    missing smallint not null check (missing >= 0),
    no_evidence smallint not null check (no_evidence >= 0),
    waived smallint not null check (waived >= 0),
    seen smallint not null check (seen between 0 and 15),
    primary key (repository_id, day)
);
insert into repository_days select * from former_days order by repository_id, day;

-- The monitoring setting is the one of the newest event, which every setting has.
drop table repository_monitoring;
create table repository_monitoring (
    repository_id bigint primary key references repositories (id),
    mode text not null check (mode in ('lenient', 'ignored')),
    note text not null check (char_length(note) <= 1000 and note ~ '[^[:space:]]'),
    set_by text not null check (set_by <> ''),
    set_by_name text not null check (set_by_name <> ''),
    set_at timestamptz not null
);
insert into repository_monitoring
select repository_id, mode, note, actor_id, actor_name, occurred_at
from (
    select distinct on (repository_id) *
    from repository_monitoring_events
    order by repository_id, occurred_at desc, id desc
) as newest
where event = 'set';

-- The counts of the names of one repository add up. Counts whose backfill has not completed are left
-- to it.
create temporary table counted_names on commit drop as
select h.name as repository, h.repository_id, b.name as backfill
from held as h
join backfills as b
  on b.name in ('rule-result-aggregates', 'commit-summaries') and b.completed_at is not null
where h.repository_id not in (select repository_id from divided);

create temporary table former_result_days
    (repository_id, day, rule_source, rule_path, rule_local_id, rule_version, execution_point, runs,
     pass_count, fail_count, error_count, not_run_count, warn_count, duration_sum_ms,
     duration_count, duration_max_ms)
on commit drop as
select n.repository_id, d.day, d.rule_source, d.rule_path, d.rule_local_id, d.rule_version,
       d.execution_point, sum(d.runs), sum(d.pass_count), sum(d.fail_count), sum(d.error_count),
       sum(d.not_run_count), sum(d.warn_count), sum(d.duration_sum_ms), sum(d.duration_count),
       max(d.duration_max_ms)
from rule_result_days as d
join counted_names as n on n.repository = d.repository and n.backfill = 'rule-result-aggregates'
group by 1, 2, 3, 4, 5, 6, 7;

create temporary table former_result_totals
    (repository_id, rule_source, rule_path, rule_local_id, rule_version, execution_point,
     first_run_at, last_run_at, last_failure_at, runs, failures)
on commit drop as
select n.repository_id, t.rule_source, t.rule_path, t.rule_local_id, t.rule_version,
       t.execution_point, min(t.first_run_at), max(t.last_run_at), max(t.last_failure_at),
       sum(t.runs), sum(t.failures)
from rule_result_totals as t
join counted_names as n on n.repository = t.repository and n.backfill = 'rule-result-aggregates'
group by 1, 2, 3, 4, 5, 6;

create temporary table former_commits (repository_id, commit_sha, first_push_at, first_check_at)
on commit drop as
select n.repository_id, c.commit_sha, min(c.first_push_at), min(c.first_check_at)
from commit_summaries as c
join counted_names as n on n.repository = c.repository and n.backfill = 'commit-summaries'
group by 1, 2;

create temporary table former_commit_runs
    (repository_id, commit_sha, execution_point, runs, runs_not_passed)
on commit drop as
select n.repository_id, c.commit_sha, c.execution_point, sum(c.runs), sum(c.runs_not_passed)
from commit_summary_runs as c
join counted_names as n on n.repository = c.repository and n.backfill = 'commit-summaries'
group by 1, 2, 3;

create temporary table former_versions
    (repository_id, rule_set_source, rule_set_path, rule_set_id, version, first_seen_at,
     last_seen_at)
on commit drop as
select n.repository_id, v.rule_set_source, v.rule_set_path, v.rule_set_id, v.version,
       min(v.first_seen_at), max(v.last_seen_at)
from rule_set_versions_seen as v
join counted_names as n on n.repository = v.repository and n.backfill = 'commit-summaries'
group by 1, 2, 3, 4, 5;

drop table rule_result_days, rule_result_totals, commit_summaries, commit_summary_runs,
           rule_set_versions_seen;

create table rule_result_days (
    repository_id bigint not null references repositories (id),
    day date not null,
    rule_source text not null,
    rule_path text not null,
    rule_local_id text not null check (rule_local_id <> ''),
    rule_version text not null,
    execution_point text not null check (execution_point <> ''),
    runs bigint not null default 0 check (runs >= 0),
    pass_count bigint not null default 0 check (pass_count >= 0),
    fail_count bigint not null default 0 check (fail_count >= 0),
    error_count bigint not null default 0 check (error_count >= 0),
    not_run_count bigint not null default 0 check (not_run_count >= 0),
    warn_count bigint not null default 0 check (warn_count >= 0),
    duration_sum_ms bigint not null default 0 check (duration_sum_ms >= 0),
    duration_count bigint not null default 0 check (duration_count >= 0),
    duration_max_ms integer check (duration_max_ms >= 0),
    primary key (repository_id, day, rule_source, rule_path, rule_local_id, rule_version,
                 execution_point)
);
insert into rule_result_days select * from former_result_days order by 1, 2;
create index rule_result_days_day_idx on rule_result_days (day, repository_id);
create index rule_result_days_rule_idx
    on rule_result_days (rule_source, rule_path, rule_local_id, rule_version, execution_point);

create table rule_result_totals (
    repository_id bigint not null references repositories (id),
    rule_source text not null,
    rule_path text not null,
    rule_local_id text not null check (rule_local_id <> ''),
    rule_version text not null,
    execution_point text not null check (execution_point <> ''),
    first_run_at timestamptz not null,
    last_run_at timestamptz not null,
    last_failure_at timestamptz,
    runs bigint not null default 0 check (runs >= 0),
    failures bigint not null default 0 check (failures >= 0),
    primary key (repository_id, rule_source, rule_path, rule_local_id, rule_version,
                 execution_point)
);
insert into rule_result_totals select * from former_result_totals order by 1;
create index rule_result_totals_rule_idx
    on rule_result_totals (rule_source, rule_path, rule_local_id, rule_version, execution_point);

create table commit_summaries (
    repository_id bigint not null references repositories (id),
    commit_sha text not null
        check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    first_push_at timestamptz,
    first_check_at timestamptz,
    primary key (repository_id, commit_sha)
);
insert into commit_summaries select * from former_commits order by 1;
create index commit_summaries_first_push_idx
    on commit_summaries (repository_id, first_push_at) where first_push_at is not null;
create index commit_summaries_first_check_idx
    on commit_summaries (repository_id, first_check_at) where first_check_at is not null;

create table commit_summary_runs (
    repository_id bigint not null references repositories (id),
    commit_sha text not null
        check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    execution_point text not null check (execution_point <> ''),
    runs bigint not null default 0 check (runs >= 0),
    runs_not_passed bigint not null default 0,
    primary key (repository_id, commit_sha, execution_point),
    check (runs_not_passed between 0 and runs)
);
insert into commit_summary_runs select * from former_commit_runs order by 1;

create table rule_set_versions_seen (
    repository_id bigint not null references repositories (id),
    rule_set_source text not null check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text not null check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text not null check (char_length(rule_set_id) between 1 and 128),
    version text not null check (version <> ''),
    first_seen_at timestamptz not null,
    last_seen_at timestamptz not null,
    primary key (repository_id, rule_set_source, rule_set_path, rule_set_id, version)
);
insert into rule_set_versions_seen select * from former_versions order by 1;
create index rule_set_versions_seen_version_idx
    on rule_set_versions_seen (rule_set_source, rule_set_path, rule_set_id, version);

-- A backfill resumes after an identity. All run again but that of the days, which are complete once
-- they were.
delete from backfills
where name not like 'repository-days%' or completed_at is null;
alter table backfills alter column resume_after drop default;
alter table backfills alter column resume_after type bigint using 0;
alter table backfills alter column resume_after set default 0;
