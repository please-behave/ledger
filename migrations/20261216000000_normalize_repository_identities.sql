set local lock_timeout = '1s';

-- Repository identities are stored in lowercase (DEC-0011). Only the tables in which people write
-- identities can hold another case; the facts arrive lowercase from the gateway and the collector.

-- Of several spellings of one repository in a class, the first in code point order stays.
delete from policy_class_values as value
using policy_classes as class
where (class.source, class.path, class.ref, class.version_key, class.class_id)
      = (value.source, value.path, value.ref, value.version_key, value.class_id)
  and class.type = 'repositories'
  and exists (
      select 1 from policy_class_values as other
      where (other.source, other.path, other.ref, other.version_key, other.class_id)
            = (value.source, value.path, value.ref, value.version_key, value.class_id)
        and lower(other.value collate pg_catalog."pg_c_utf8")
            = lower(value.value collate pg_catalog."pg_c_utf8")
        and other.value collate pg_catalog."C" < value.value collate pg_catalog."C"
  );

update policy_class_values as value
set value = lower(value.value collate pg_catalog."pg_c_utf8")
from policy_classes as class
where (class.source, class.path, class.ref, class.version_key, class.class_id)
      = (value.source, value.path, value.ref, value.version_key, value.class_id)
  and class.type = 'repositories'
  and value.value <> lower(value.value collate pg_catalog."pg_c_utf8");

-- Of several waivers of one repository and Rule Set, the one that expires last stays, as the
-- evaluation applies it.
delete from policy_waivers as waiver
where exists (
    select 1 from policy_waivers as other
    where (other.source, other.path, other.ref, other.version_key, other.rule_set_source,
           other.rule_set_path, other.rule_set_id)
          = (waiver.source, waiver.path, waiver.ref, waiver.version_key, waiver.rule_set_source,
             waiver.rule_set_path, waiver.rule_set_id)
      and lower(other.repository collate pg_catalog."pg_c_utf8")
          = lower(waiver.repository collate pg_catalog."pg_c_utf8")
      and (other.expires, waiver.repository collate pg_catalog."C")
          > (waiver.expires, other.repository collate pg_catalog."C")
);

update policy_waivers
set repository = lower(repository collate pg_catalog."pg_c_utf8")
where repository <> lower(repository collate pg_catalog."pg_c_utf8");

update policy_binding_events
set host = lower(host collate pg_catalog."pg_c_utf8"),
    owner = lower(owner collate pg_catalog."pg_c_utf8")
where host <> lower(host collate pg_catalog."pg_c_utf8")
   or owner <> lower(owner collate pg_catalog."pg_c_utf8");

-- Of several monitoring settings of one repository, the newest stays.
delete from repository_monitoring as setting
where exists (
    select 1 from repository_monitoring as other
    where lower(other.repository collate pg_catalog."pg_c_utf8")
          = lower(setting.repository collate pg_catalog."pg_c_utf8")
      and (other.set_at, setting.repository collate pg_catalog."C")
          > (setting.set_at, other.repository collate pg_catalog."C")
);

update repository_monitoring
set repository = lower(repository collate pg_catalog."pg_c_utf8")
where repository <> lower(repository collate pg_catalog."pg_c_utf8");
