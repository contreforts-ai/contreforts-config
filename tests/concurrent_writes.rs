//! oxnative does not detect conflicting transactions: a method that reads, then writes, must keep
//! other writers out in between.

use std::collections::BTreeMap;
use std::sync::Barrier;

use contreforts_config::{
    CompanyConfig, ConfigGraph, ConfigStore, ForgejoConnectorConfig, all_connector_kinds,
    register_connector_kind,
};
use contreforts_declaration::{ConnectorDeclarations, ConnectorValidator};

const CONFIG_GRAPH: &str = "https://contreforts.ds-labs.org/data/graph/config";
const ROUNDS: usize = 100;

const SHAPES: &str = r#"
    @prefix sh:     <http://www.w3.org/ns/shacl#> .
    @prefix xsd:    <http://www.w3.org/2001/XMLSchema#> .
    @prefix widget: <https://example.org/ontologies/widget#> .

    widget:WidgetConnectorShape a sh:NodeShape ;
        sh:targetClass widget:WidgetConnector ;
        sh:property [ sh:path widget:label ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path widget:url ;   sh:datatype xsd:string ; sh:maxCount 1 ] ;
        sh:property [ sh:path widget:user ;  sh:datatype xsd:string ; sh:maxCount 1 ] .
"#;

fn acme() -> CompanyConfig {
    CompanyConfig {
        slug: "acme".into(),
        name: "Acme".into(),
    }
}

fn open() -> (tempfile::TempDir, ConfigStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path()).unwrap();
    (dir, store)
}

/// Runs both at the same time.
fn race(first: impl FnOnce() + Send, second: impl FnOnce() + Send) {
    let start = Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            first();
        });
        start.wait();
        second();
    });
}

fn rows(store: &ConfigStore, pattern: &str) -> usize {
    let query = format!("SELECT * WHERE {{ GRAPH <{CONFIG_GRAPH}> {{ {pattern} }} }}");
    store.select(&query).unwrap().len()
}

#[test]
fn two_patches_of_one_connector_are_both_kept() {
    register_connector_kind("widget", "WidgetConnector", false).unwrap();
    let validator = ConnectorValidator::new(SHAPES, &all_connector_kinds()).unwrap();
    let (_dir, store) = open();
    let clone = store.clone();
    let graph = |store| ConfigGraph::with_validator(store, validator.declarations(), &validator);
    graph(&store).add_company(&acme()).unwrap();

    for round in 0..ROUNDS {
        let label = format!("w{round}");
        let patch = |store, field: &str| {
            let patch = BTreeMap::from([(field.to_string(), Some("set".to_string()))]);
            graph(store)
                .set_declared_connector("acme", "widget", Some(&label), &patch, &[], &[])
                .unwrap();
        };
        graph(&store)
            .set_declared_connector("acme", "widget", Some(&label), &BTreeMap::new(), &[], &[])
            .unwrap();
        race(|| patch(&store, "url"), || patch(&clone, "user"));
        let stored = graph(&store)
            .get_declared_connector("acme", "widget", Some(&label))
            .unwrap()
            .unwrap();
        assert_eq!(stored.len(), 3, "round {round}: {stored:?}");
    }
}

#[test]
fn two_saves_of_one_connector_leave_one_value_per_field() {
    let (_dir, store) = open();
    let graph = || ConfigGraph::new(&store, ConnectorDeclarations::none());
    graph().add_company(&acme()).unwrap();
    let save = |token: String| {
        let connector = ForgejoConnectorConfig {
            label: "main".into(),
            url: format!("https://{token}.example.org"),
            token,
        };
        graph().set_forgejo_connector("acme", &connector).unwrap();
    };
    for round in 0..ROUNDS {
        race(|| save(format!("a{round}")), || save(format!("b{round}")));
        assert_eq!(
            rows(&store, "?c ?p ?o FILTER(CONTAINS(STR(?c), '/forgejo/'))"),
            4,
            "round {round}: rdf:type, label, url and token"
        );
    }
}

#[test]
fn a_connector_saved_while_its_company_is_removed_does_not_stay_behind() {
    let (_dir, store) = open();
    let graph = || ConfigGraph::new(&store, ConnectorDeclarations::none());
    let connector = ForgejoConnectorConfig {
        label: "main".into(),
        url: "https://git.example.org".into(),
        token: "secret".into(),
    };
    for round in 0..ROUNDS {
        graph().add_company(&acme()).unwrap();
        race(
            // Refused if the company is gone by then.
            || drop(graph().set_forgejo_connector("acme", &connector)),
            || graph().remove_company("acme").unwrap(),
        );
        assert_eq!(rows(&store, "?s ?p ?o"), 0, "round {round}");
    }
}
