//! Settings that belong to the installation, not to a company.
use contreforts_config::{
    CompanyConfig, ConfigGraph, ConfigStore, Scope, all_connector_kinds, register_connector_kind,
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
fn installation_settings_need_no_company_and_do_not_mix_with_one() {
    register_connector_kind("widget", "WidgetConnector", false).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config_store");
    let validator = ConnectorValidator::new(SHAPES, &all_connector_kinds()).unwrap();
    let values = patch(&[("label", "one"), ("url", "https://w.example")]);
    {
        let store = ConfigStore::open(&path).unwrap();
        let cg = ConfigGraph::with_validator(&store, validator.declarations(), &validator);
        cg.set_declared_connector(
            Scope::Installation,
            "widget",
            Some("one"),
            &values,
            &[],
            &[],
        )
        .unwrap();
        // Still validated.
        let bad = patch(&[("label", "two")]);
        assert!(
            cg.set_declared_connector(Scope::Installation, "widget", Some("two"), &bad, &[], &[])
                .is_err()
        );
        assert!(
            cg.get_declared_connector("acme", "widget", Some("one"))
                .is_err()
        );
        cg.add_company(&acme()).unwrap();
        assert!(
            cg.list_declared_connector_labels("acme", "widget")
                .unwrap()
                .is_empty()
        );
        cg.remove_company("acme").unwrap();
    }
    let store = ConfigStore::open(&path).unwrap();
    let cg = ConfigGraph::with_validator(&store, validator.declarations(), &validator);
    assert_eq!(
        cg.list_declared_connector_labels(Scope::Installation, "widget")
            .unwrap(),
        ["one"]
    );
    cg.validate_startup().unwrap();
    cg.remove_connector(Scope::Installation, "widget", Some("one"))
        .unwrap();
    assert!(
        cg.list_declared_connector_labels(Scope::Installation, "widget")
            .unwrap()
            .is_empty()
    );
}
