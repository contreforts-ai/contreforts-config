//! What is logged when a secret is saved. In a file of its own: the subscriber is the program's.

use std::collections::BTreeMap;
use std::io::Write;
use std::sync::{Arc, Mutex};

use contreforts_config::{
    ConfigGraph, ConfigStore, Scope, all_connector_kinds, register_connector_kind,
};
use contreforts_declaration::ConnectorValidator;

const SHAPES: &str = r#"
@prefix xsd:         <http://www.w3.org/2001/XMLSchema#> .
@prefix sh:          <http://www.w3.org/ns/shacl#> .
@prefix contreforts: <https://contreforts.ds-labs.org/ontologies/declaration#> .
@prefix widget:      <https://example.org/ontologies/widget#> .

widget:WidgetConnectorShape a sh:NodeShape ;
    sh:targetClass widget:WidgetConnector ;
    sh:property [ sh:path widget:url ; sh:datatype xsd:string ; sh:maxCount 1 ] ;
    sh:property [ sh:path widget:apiKey ; sh:datatype xsd:string ; sh:maxCount 1 ;
                  contreforts:secret true ] .
"#;
const SECRET: &str = "q7Zk2VxPw9LrT4bNc8Hy1Mf6Js3Gd5Ae";

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn no_secret_is_logged_at_any_level() {
    let log = Log::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .init();
    register_connector_kind("widget", "WidgetConnector", true).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("key");
    std::fs::write(&key, [7; 32]).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let store = ConfigStore::open_with_secrets(dir.path().join("data"), &key, SHAPES).unwrap();
    let validator = ConnectorValidator::new(SHAPES, &all_connector_kinds()).unwrap();
    let graph = ConfigGraph::with_validator(&store, validator.declarations(), &validator);
    // The second change has only the stored secret.
    for (field, value) in [("apiKey", SECRET), ("url", "https://w.example")] {
        let patch: BTreeMap<_, _> = [(field.to_string(), Some(value.to_string()))].into();
        graph
            .set_declared_connector(Scope::Installation, "widget", None, &patch, &[], &[])
            .unwrap();
    }
    tracing::trace!("the end");
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("the end"));
    let leak = log.lines().find(|line| line.contains(SECRET));
    assert_eq!(leak, None);
}
