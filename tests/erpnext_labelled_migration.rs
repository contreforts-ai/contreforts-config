//! ERPNext became a labelled connector kind: a company may hold several ERPNext instances, each an
//! instance URL plus the API key/secret pair ERPNext sends as `token key:secret`. Until then it was
//! a singleton, stored at the two-segment IRI `connector/erpnext/{slug}` with no `label` triple.
//!
//! `ConfigStore::open` moves such a stored instance to the label `default` (the label every
//! label-scoped kind falls back to when none is given): the subject becomes
//! `connector/erpnext/{slug}/default`, it gains a `label "default"` triple in the namespace of its
//! own `rdf:type`, and every quad that pointed at the old IRI (the company's `hasConnector` link)
//! points at the new one. A store that already holds an instance at `/default` next to a legacy
//! one is refused, naming both IRIs, rather than merged.
//!
//! Every IRI below is hand-typed, never derived from `namespaces::connector_iri`.

use contreforts_config::{
    CompanyConfig, ConfigGraph, ConfigStore, PennylaneConnectorConfig, all_connector_kinds,
};
use contreforts_declaration::{ConnectorDeclarations, ConnectorValidator};
use contreforts_oxdb::model::{GraphName, Literal, NamedNode, Quad, Term};

const CONFIG_GRAPH: &str = "https://contreforts.ds-labs.org/data/graph/config";
const COMPANY: &str = "https://contreforts.ds-labs.org/data/company/acme";
const LEGACY: &str = "https://contreforts.ds-labs.org/data/connector/erpnext/acme";
const DEFAULT: &str = "https://contreforts.ds-labs.org/data/connector/erpnext/acme/default";
const CORE: &str = "https://contreforts.ds-labs.org/ontologies/core#";
const ERPNEXT: &str = "https://contreforts.ds-labs.org/ontologies/erpnext#";
const RDF_TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";

const ERPNEXT_TTL: &str = r#"
    @prefix sh:      <http://www.w3.org/ns/shacl#> .
    @prefix xsd:     <http://www.w3.org/2001/XMLSchema#> .
    @prefix erpnext: <https://contreforts.ds-labs.org/ontologies/erpnext#> .

    erpnext:ErpNextConnectorShape a sh:NodeShape ;
        sh:targetClass erpnext:ErpNextConnector ;
        sh:property [ sh:path erpnext:label ;       sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path erpnext:companyName ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path erpnext:instanceUrl ; sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path erpnext:apiKey ;      sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] ;
        sh:property [ sh:path erpnext:apiSecret ;   sh:datatype xsd:string ; sh:minCount 1 ; sh:maxCount 1 ] .
"#;

fn node(iri: &str) -> NamedNode {
    NamedNode::new(iri).expect("fixture IRIs are valid")
}

fn insert(store: &ConfigStore, subject: &str, predicate: &str, object: Term) {
    store
        .insert_quad(
            &node(subject),
            &node(predicate),
            &object,
            &node(CONFIG_GRAPH),
        )
        .expect("fixture write succeeds");
}

/// A store holding company `acme` and a singleton ERPNext instance written the way the old
/// singleton `set_erpnext_connector` wrote it, its fields under `ns`, linked from the company and
/// targeting the knowledge base `support`.
fn legacy_store(dir: &std::path::Path, ns: &str) {
    let store = ConfigStore::open(dir).expect("store opens");
    ConfigGraph::new(&store, ConnectorDeclarations::none())
        .add_company(&CompanyConfig {
            slug: "acme".into(),
            name: "Acme".into(),
        })
        .expect("company registers");
    insert(
        &store,
        LEGACY,
        RDF_TYPE,
        Term::NamedNode(node(&format!("{ns}ErpNextConnector"))),
    );
    for (field, value) in [
        ("companyName", "Acme SAS"),
        ("instanceUrl", "https://erp.example.com"),
        ("apiKey", "key"),
        ("apiSecret", "secret"),
    ] {
        insert(
            &store,
            LEGACY,
            &format!("{ns}{field}"),
            Term::Literal(Literal::new_simple_literal(value)),
        );
    }
    insert(
        &store,
        LEGACY,
        &format!("{CORE}targetKnowledgeBase"),
        Term::Literal(Literal::new_simple_literal("support")),
    );
    insert(
        &store,
        COMPANY,
        &format!("{CORE}hasConnector"),
        Term::NamedNode(node(LEGACY)),
    );
}

/// Every quad of `CONFIG_GRAPH` that names `iri` as subject or object.
fn quads_naming(store: &ConfigStore, iri: &str) -> Vec<Quad> {
    let graph = node(CONFIG_GRAPH);
    store
        .inner()
        .quads_for_pattern(None, None, None, Some((&graph).into()))
        .collect::<Result<Vec<_>, _>>()
        .expect("read")
        .into_iter()
        .filter(|q| {
            matches!(&q.subject, contreforts_oxdb::model::NamedOrBlankNode::NamedNode(s) if s.as_str() == iri)
                || matches!(&q.object, Term::NamedNode(o) if o.as_str() == iri)
        })
        .collect()
}

fn has_quad(store: &ConfigStore, subject: &str, predicate: &str, object: Term) -> bool {
    store
        .inner()
        .contains(&Quad::new(
            node(subject),
            node(predicate),
            object,
            GraphName::NamedNode(node(CONFIG_GRAPH)),
        ))
        .expect("read")
}

#[test]
fn a_stored_singleton_erpnext_instance_moves_to_the_default_label_on_open() {
    let dir = tempfile::tempdir().expect("tempdir");
    legacy_store(dir.path(), ERPNEXT);

    // Twice: the first open migrates and persists, the second reads the persisted result and
    // must find nothing left to do.
    for round in ["first open", "second open"] {
        let store = ConfigStore::open(dir.path()).expect("store opens");

        assert!(
            quads_naming(&store, LEGACY).is_empty(),
            "{round}: the two-segment singleton IRI must be gone, found {:?}",
            quads_naming(&store, LEGACY)
        );
        assert!(
            has_quad(
                &store,
                DEFAULT,
                &format!("{ERPNEXT}label"),
                Term::Literal(Literal::new_simple_literal("default"))
            ),
            "{round}: the moved instance carries erpnext:label \"default\""
        );
        assert!(
            has_quad(
                &store,
                COMPANY,
                &format!("{CORE}hasConnector"),
                Term::NamedNode(node(DEFAULT))
            ),
            "{round}: the company links the moved instance"
        );

        let validator =
            ConnectorValidator::new(ERPNEXT_TTL, &all_connector_kinds()).expect("fixture parses");
        let cg = ConfigGraph::new(&store, validator.declarations());
        let moved = cg
            .get_erpnext_connector("acme", "default")
            .expect("read")
            .unwrap_or_else(|| panic!("{round}: the typed getter finds the 'default' instance"));
        assert_eq!(moved.label, "default");
        assert_eq!(moved.company_name, "Acme SAS");
        assert_eq!(moved.url, "https://erp.example.com");
        assert_eq!(moved.api_key, "key");
        assert_eq!(moved.api_secret, "secret");
        assert_eq!(
            cg.list_declared_connector_labels("acme", "erpnext")
                .expect("list"),
            ["default"]
        );
        assert_eq!(
            cg.get_connector_target_kb("acme", "erpnext", Some("default"))
                .expect("read")
                .as_deref(),
            Some("support"),
            "{round}: the knowledge-base target moves with the instance"
        );
    }
}

/// An instance stored with no declaration in force has its fields under `core:`; its label goes
/// there too, where the undeclared typed reader looks for it.
#[test]
fn a_core_namespace_singleton_erpnext_instance_gets_a_core_label() {
    let dir = tempfile::tempdir().expect("tempdir");
    legacy_store(dir.path(), CORE);

    let store = ConfigStore::open(dir.path()).expect("store opens");
    assert!(quads_naming(&store, LEGACY).is_empty());
    assert!(has_quad(
        &store,
        DEFAULT,
        &format!("{CORE}label"),
        Term::Literal(Literal::new_simple_literal("default"))
    ));
    let listed = ConfigGraph::new(&store, ConnectorDeclarations::none())
        .list_erpnext_connectors("acme")
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].label, "default");
    assert_eq!(listed[0].api_secret, "secret");
}

/// A legacy instance next to an existing `default` one is not merged: which of the two holds the
/// right credentials is for an operator to decide.
#[test]
fn a_legacy_instance_next_to_an_existing_default_one_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    legacy_store(dir.path(), ERPNEXT);
    {
        let store = ConfigStore::open(dir.path()).expect("store opens");
        // Put a legacy instance back next to the migrated one.
        insert(
            &store,
            LEGACY,
            RDF_TYPE,
            Term::NamedNode(node(&format!("{ERPNEXT}ErpNextConnector"))),
        );
        insert(
            &store,
            LEGACY,
            &format!("{ERPNEXT}instanceUrl"),
            Term::Literal(Literal::new_simple_literal("https://other.example.com")),
        );
    }

    let err = match ConfigStore::open(dir.path()) {
        Ok(_) => panic!("a legacy erpnext instance next to a 'default' one must be refused"),
        Err(err) => err.to_string(),
    };
    assert!(
        err.contains(LEGACY) && err.contains(DEFAULT),
        "the refusal names both IRIs: {err}"
    );
}

/// Pennylane stays a singleton: its two-segment instance is left where it is.
#[test]
fn a_pennylane_singleton_is_left_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    {
        let store = ConfigStore::open(dir.path()).expect("store opens");
        let cg = ConfigGraph::new(&store, ConnectorDeclarations::none());
        cg.add_company(&CompanyConfig {
            slug: "acme".into(),
            name: "Acme".into(),
        })
        .expect("company registers");
        cg.set_pennylane_connector(
            "acme",
            &PennylaneConnectorConfig {
                token: "t".into(),
                base_url: None,
            },
        )
        .expect("pennylane stores");
    }

    let store = ConfigStore::open(dir.path()).expect("store opens");
    assert!(
        !quads_naming(
            &store,
            "https://contreforts.ds-labs.org/data/connector/pennylane/acme"
        )
        .is_empty()
    );
    assert_eq!(
        ConfigGraph::new(&store, ConnectorDeclarations::none())
            .get_pennylane_connector("acme")
            .expect("read")
            .expect("still there")
            .token,
        "t"
    );
}
