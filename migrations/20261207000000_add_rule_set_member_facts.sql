alter table rule_set_registrations
    add column member_facts json check (member_facts is null or json_typeof(member_facts) = 'array');
