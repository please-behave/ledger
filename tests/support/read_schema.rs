use serde_json::Value;

const SCHEMAS: &str = "https://ledger.example";

/// The validator of a read schema, with every contract schema it may reference.
pub fn read_validator(name: &str) -> jsonschema::Validator {
    let contracts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("why/contracts");
    let load = |path: &std::path::Path| -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("a schema")).expect("JSON")
    };
    let mut registry = jsonschema::Registry::new();
    for api in ["read", "ingest"] {
        for entry in std::fs::read_dir(contracts.join(api)).expect("the contracts") {
            let path = entry.expect("an entry").path();
            let file = path
                .file_name()
                .and_then(|file| file.to_str())
                .expect("a name");
            if file.ends_with(".schema.json") {
                registry = registry
                    .add(format!("{SCHEMAS}/{api}/{file}"), load(&path))
                    .expect("a resource");
            }
        }
    }
    let registry = registry.prepare().expect("the registry");
    jsonschema::draft202012::options()
        .should_validate_formats(true)
        .with_base_uri(format!("{SCHEMAS}/read/{name}.schema.json"))
        .with_registry(&registry)
        .build(&load(&contracts.join(format!("read/{name}.schema.json"))))
        .expect("the schema")
}
