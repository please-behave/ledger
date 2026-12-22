use serde_json::{Map, Value};

/// The read without what names each policy state besides its version, after checking that every
/// `policy` object and entry of `policies` with a version carries it: the registration, the commit and the registration time.
pub fn without_state(mut read: Value) -> Value {
    strip(&mut read);
    read
}

fn strip(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(strip),
        Value::Object(fields) => {
            for (name, field) in fields {
                match field {
                    Value::Object(policy) if name == "policy" => strip_policy(policy),
                    Value::Array(policies) if name == "policies" => policies
                        .iter_mut()
                        .filter_map(Value::as_object_mut)
                        .for_each(strip_policy),
                    _ => {}
                }
                strip(field);
            }
        }
        _ => {}
    }
}

fn strip_policy(policy: &mut Map<String, Value>) {
    if policy.contains_key("version") {
        for name in ["registration", "commit", "registered_at"] {
            let field = policy.remove(name);
            assert!(field.is_some_and(|field| field.is_string()), "{name}");
        }
    }
}
