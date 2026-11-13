//! A host can register a connector kind this crate does not know and store its instances
//! through the declared reads and writes, once its declaration is in the validator.

use contreforts_config::{
    CompanyConfig, ConfigGraph, ConfigStore, all_connector_kinds, register_connector_kind,
};
use contreforts_declaration::{ConnectorDeclarations, ConnectorValidator};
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

#[test]
fn a_registered_kind_round_trips_through_the_declared_api() {
    register_connector_kind("widget", "WidgetConnector", false).unwrap();
    register_connector_kind("gadget", "GadgetConnector", true).unwrap();
    // Idempotent for the same shape.
    register_connector_kind("widget", "WidgetConnector", false).unwrap();
    let kinds = all_connector_kinds();
    assert!(kinds.contains(&("widget", "WidgetConnector")));

    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path().join("config_store")).unwrap();
    ConfigGraph::new(&store, ConnectorDeclarations::none())
        .add_company(&CompanyConfig {
            slug: "acme".into(),
            name: "Acme".into(),
        })
        .unwrap();
    let validator = ConnectorValidator::new(SHAPES, &kinds).expect("validator");
    assert!(!validator.unvalidated_kinds().contains(&"widget"));
    let cg = ConfigGraph::with_validator(&store, validator.declarations(), &validator);

    for label in ["one", "two"] {
        cg.set_declared_connector(
            "acme",
            "widget",
            Some(label),
            &patch(&[
                ("label", label),
                ("url", "https://w.example"),
                ("apiKey", "k"),
            ]),
            &[],
            &[],
        )
        .unwrap();
    }
    let mut labels = cg.list_declared_connector_labels("acme", "widget").unwrap();
    labels.sort();
    assert_eq!(labels, ["one", "two"]);
    let one = cg
        .get_declared_connector("acme", "widget", Some("one"))
        .unwrap()
        .expect("stored");
    assert_eq!(
        one.get("url").map(String::as_str),
        Some("https://w.example")
    );

    assert!(
        cg.list_declared_connector_labels("acme", "gadget")
            .unwrap()
            .is_empty()
    );
    cg.set_declared_connector("acme", "gadget", None, &patch(&[("key", "s")]), &[], &[])
        .unwrap();
    assert_eq!(
        cg.list_declared_connector_labels("acme", "gadget").unwrap(),
        ["default"]
    );

    cg.remove_connector("acme", "widget", Some("one")).unwrap();
    assert_eq!(
        cg.list_declared_connector_labels("acme", "widget").unwrap(),
        ["two"]
    );
}

#[test]
fn a_registration_that_clashes_is_refused() {
    assert!(register_connector_kind("forgejo", "ForgejoConnector", false).is_err());
    assert!(register_connector_kind("Bad Kind", "X", false).is_err());
    register_connector_kind("clash", "ClashConnector", false).unwrap();
    assert!(register_connector_kind("clash", "ClashConnector", true).is_err());
}
