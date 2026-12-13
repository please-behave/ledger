create table policy_classes (
    source text not null,
    path text not null,
    ref text not null,
    version_key numeric[] not null,
    class_id text not null check (char_length(class_id) between 1 and 128),
    type text not null check (type in ('all', 'attribute', 'repositories')),
    attribute_name text check (char_length(attribute_name) between 1 and 256),
    check ((type = 'attribute') = (attribute_name is not null)),
    primary key (source, path, ref, version_key, class_id),
    foreign key (source, path, ref, version_key)
        references policy_registrations (source, path, ref, version_key)
);

create table policy_class_values (
    source text not null,
    path text not null,
    ref text not null,
    version_key numeric[] not null,
    class_id text not null,
    value text not null check (value <> ''),
    primary key (source, path, ref, version_key, class_id, value),
    foreign key (source, path, ref, version_key, class_id)
        references policy_classes (source, path, ref, version_key, class_id)
);

create table policy_assignments (
    source text not null,
    path text not null,
    ref text not null,
    version_key numeric[] not null,
    position integer not null check (position >= 0),
    rule_set_source text not null check (char_length(rule_set_source) between 1 and 256),
    rule_set_path text not null check (char_length(rule_set_path) between 1 and 256),
    rule_set_id text not null check (char_length(rule_set_id) between 1 and 128),
    primary key (source, path, ref, version_key, position),
    foreign key (source, path, ref, version_key)
        references policy_registrations (source, path, ref, version_key)
);

create table policy_assignment_classes (
    source text not null,
    path text not null,
    ref text not null,
    version_key numeric[] not null,
    position integer not null,
    class_id text not null,
    primary key (source, path, ref, version_key, position, class_id),
    foreign key (source, path, ref, version_key, position)
        references policy_assignments (source, path, ref, version_key, position),
    foreign key (source, path, ref, version_key, class_id)
        references policy_classes (source, path, ref, version_key, class_id)
);

create table policy_assignment_stages (
    source text not null,
    path text not null,
    ref text not null,
    version_key numeric[] not null,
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
    primary key (source, path, ref, version_key, position, stage_date),
    foreign key (source, path, ref, version_key, position)
        references policy_assignments (source, path, ref, version_key, position)
);
