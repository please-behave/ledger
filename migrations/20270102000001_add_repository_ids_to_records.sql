set local lock_timeout = '1s';

alter table attestations add column repository_id bigint;
create trigger attestations_repository before insert on attestations
    for each row when (new.repository_id is null) execute function identify_record();

alter table commit_links add column repository_id bigint;
create trigger commit_links_repository before insert on commit_links
    for each row when (new.repository_id is null) execute function identify_record();

alter table pushes add column repository_id bigint;
create trigger pushes_repository before insert on pushes
    for each row when (new.repository_id is null) execute function identify_record();

alter table push_commits add column repository_id bigint;
create trigger push_commits_repository before insert on push_commits
    for each row when (new.repository_id is null) execute function identify_record();

alter table release_facts add column repository_id bigint;
create trigger release_facts_repository before insert on release_facts
    for each row when (new.repository_id is null) execute function identify_record();

alter table deployment_events add column repository_id bigint;
create trigger deployment_events_repository before insert on deployment_events
    for each row when (new.repository_id is null) execute function identify_record();

alter table repository_monitoring_events add column repository_id bigint;
create trigger repository_monitoring_events_repository before insert on repository_monitoring_events
    for each row when (new.repository_id is null) execute function identify_record();

alter table repository_head_observations add column repository_id bigint;
create trigger repository_head_observations_repository before insert on repository_head_observations
    for each row when (new.repository_id is null) execute function identify_platform_fact();

alter table repository_property_history add column repository_id bigint;
create trigger repository_property_history_repository before insert on repository_property_history
    for each row when (new.repository_id is null) execute function identify_platform_fact();
