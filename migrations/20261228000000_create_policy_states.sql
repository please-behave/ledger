create table policy_states (
    id bigint generated always as identity primary key,
    source text not null check (char_length(source) between 1 and 256),
    path text not null check (char_length(path) between 1 and 256),
    ref text not null check (char_length(ref) between 1 and 255),
    version text check (
        char_length(version) <= 64
        and version collate "C" ~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))?$'
    ),
    commit_sha text not null check (commit_sha collate "C" ~ '^([0-9a-fA-F]{40}|[0-9a-fA-F]{64})$'),
    document jsonb not null,
    digest text not null,
    sender text not null check (sender <> ''),
    registered_at timestamptz not null default now(),
    became_current boolean not null
);

create table policy_state_classes (
    state_id bigint not null references policy_states (id),
    class_id text not null check (char_length(class_id) between 1 and 128),
    type text not null check (type in ('all', 'attribute', 'repositories')),
    attribute_name text check (char_length(attribute_name) between 1 and 256),
    check ((type = 'attribute') = (attribute_name is not null)),
    primary key (state_id, class_id)
);

create table policy_state_class_values (
    state_id bigint not null,
    class_id text not null,
    value text not null check (value <> ''),
    primary key (state_id, class_id, value),
    foreign key (state_id, class_id) references policy_state_classes (state_id, class_id)
);

create table policy_state_assignments (
    state_id bigint not null references policy_states (id),
    position integer not null check (position >= 0),
    rule_set_source text not null check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text not null check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text not null check (char_length(rule_set_id) between 1 and 128),
    primary key (state_id, position)
);

create table policy_state_assignment_classes (
    state_id bigint not null,
    position integer not null,
    class_id text not null,
    primary key (state_id, position, class_id),
    foreign key (state_id, position) references policy_state_assignments (state_id, position),
    foreign key (state_id, class_id) references policy_state_classes (state_id, class_id)
);

create table policy_state_assignment_stages (
    state_id bigint not null,
    position integer not null,
    stage_date date not null,
    minimum_version text not null check (
        char_length(minimum_version) <= 64
        and minimum_version collate "C" ~ '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(\.(0|[1-9][0-9]*))?$'
    ),
    minimum_version_key numeric[] generated always as (
        array[split_part(minimum_version, '.', 1)::numeric,
              split_part(minimum_version, '.', 2)::numeric,
              coalesce(nullif(split_part(minimum_version, '.', 3), '')::numeric, 0)]
    ) stored not null,
    primary key (state_id, position, stage_date),
    foreign key (state_id, position) references policy_state_assignments (state_id, position)
);

create table policy_state_waivers (
    state_id bigint not null references policy_states (id),
    repository text not null check (char_length(repository) between 1 and 256),
    rule_set_source text not null check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text not null check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text not null check (char_length(rule_set_id) between 1 and 128),
    reason text not null check (char_length(reason) between 1 and 1024),
    expires date not null,
    primary key (state_id, repository, rule_set_source, rule_set_path, rule_set_id)
);
