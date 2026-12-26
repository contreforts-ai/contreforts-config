//! Removing a company removes the connectors of the kinds the host registered too, secrets
//! included.
use contreforts_config::{
    CompanyConfig, ConfigGraph, ConfigStore, all_connector_kinds, register_connector_kind,
};
use contreforts_declaration::ConnectorValidator;
use std::collections::BTreeMap;

const SHAPES: &str = r#"
@prefix xsd:         <http://www.w3.org/2001/XMLSchema#> .
@prefix sh:          <http://www.w3.org/ns/shacl#> .
@prefix contreforts: <https://contreforts.ds-labs.org/ontologies/declaration#> .
@prefix widget:      <https://example.org/ontologies/widget#> .
@prefix gadget:      <https://example.org/ontologies/gadget#> .

widget:WidgetConnectorShape a sh:NodeShape ;
    sh:targetClass widget:WidgetConnector ;
    sh:property [ sh:path widget:label ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
    sh:property [ sh:path widget:url ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
    sh:property [ sh:path widget:apiKey ; sh:datatype xsd:string ; sh:maxCount 1 ;
                  contreforts:secret true ] .

gadget:GadgetConnectorShape a sh:NodeShape ;
    sh:targetClass gadget:GadgetConnector ;
    sh:property [ sh:path gadget:key ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ;
                  contreforts:secret true ] .
"#;

fn patch(pairs: &[(&str, &str)]) -> BTreeMap<String, Option<String>> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), Some(v.to_string())))
        .collect()
}

fn acme() -> CompanyConfig {
    CompanyConfig {
        slug: "acme".into(),
        name: "Acme".into(),
    }
}

#[test]
fn removing_a_company_removes_its_host_kinds() {
    register_connector_kind("widget", "WidgetConnector", false).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path().join("s")).unwrap();
    let validator = ConnectorValidator::new(SHAPES, &all_connector_kinds()).unwrap();
    let cg = ConfigGraph::with_validator(&store, validator.declarations(), &validator);
    cg.add_company(&acme()).unwrap();
    let values = patch(&[
        ("label", "one"),
        ("url", "https://w.example"),
        ("apiKey", "k"),
    ]);
    cg.set_declared_connector("acme", "widget", Some("one"), &values, &[], &[])
        .unwrap();
    cg.remove_company("acme").unwrap();
    cg.add_company(&acme()).unwrap();
    let left = cg
        .get_declared_connector("acme", "widget", Some("one"))
        .unwrap();
    assert_eq!(left, None, "left behind");
}
