//! What `ConfigStore` keeps on disk: a contreforts-oxdb store under `<datadir>/store`, written in
//! transactions and held by one process, into which the Turtle files of an earlier version are
//! imported once.

use std::path::{Path, PathBuf};

use contreforts_config::{CompanyConfig, ConfigGraph, ConfigStore, ForgejoConnectorConfig};
use contreforts_declaration::ConnectorDeclarations;
use contreforts_oxdb::model::{GraphName, NamedNode, Quad, Term};

const CONFIG_GRAPH: &str = "https://contreforts.ds-labs.org/data/graph/config";
const CORE: &str = "https://contreforts.ds-labs.org/ontologies/core#";
const ONTOLOGY: &str = "https://contreforts.ds-labs.org/data/graph/ontology/my-ontology";

fn node(iri: &str) -> NamedNode {
    NamedNode::new(iri).unwrap()
}

fn quad(graph: &str, object: &str) -> Quad {
    Quad::new(
        node("https://contreforts.test/subject"),
        node("https://contreforts.test/predicate"),
        Term::Literal(object.into()),
        GraphName::NamedNode(node(graph)),
    )
}

fn insert(store: &ConfigStore, object: &str) {
    let q = quad(CONFIG_GRAPH, object);
    store
        .insert_quad(
            &node("https://contreforts.test/subject"),
            &q.predicate,
            &q.object,
            &node(CONFIG_GRAPH),
        )
        .unwrap();
}

fn holds(store: &ConfigStore, graph: &str, object: &str) -> bool {
    store.inner().contains(&quad(graph, object)).unwrap()
}

fn turtle(object: &str) -> String {
    format!(
        "<https://contreforts.test/subject> <https://contreforts.test/predicate> \"{object}\" .\n"
    )
}

fn write(path: PathBuf, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

/// The error of opening `dir`, which must name it.
fn refused(dir: &Path) -> String {
    let error = ConfigStore::open(dir).err().expect("must be refused");
    let error = error.to_string();
    assert!(error.contains(dir.to_str().unwrap()), "{error}");
    error
}

#[test]
fn data_survives_close_and_reopen() {
    let dir = tempfile::tempdir().unwrap();
    insert(&ConfigStore::open(dir.path()).unwrap(), "kept");
    assert!(dir.path().join("store").is_dir());
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(holds(&store, CONFIG_GRAPH, "kept"));
}

/// Two processes used to overwrite each other's file.
#[test]
fn a_datadir_is_held_by_one_store_at_a_time() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path()).unwrap();
    refused(dir.path());
    insert(&store, "still writable");
}

#[test]
fn the_turtle_files_of_an_earlier_version_are_imported_once_and_left_as_they_are() {
    let dir = tempfile::tempdir().unwrap();
    let config = format!(
        "{}<https://contreforts.test/ont> a <{CORE}ImportedOntology> ; <{CORE}graphIri> \"{ONTOLOGY}\" .\n",
        turtle("old")
    );
    write(dir.path().join("config_graph.ttl"), &config);
    write(
        dir.path().join("ontologies/my-ontology.ttl"),
        &turtle("concept"),
    );
    // Named by no record, so never loaded before either.
    write(dir.path().join("ontologies/stray.ttl"), &turtle("stray"));
    {
        let store = ConfigStore::open(dir.path()).unwrap();
        assert!(holds(&store, CONFIG_GRAPH, "old"));
        assert!(holds(&store, ONTOLOGY, "concept"));
        assert!(!holds(
            &store,
            &ONTOLOGY.replace("my-ontology", "stray"),
            "stray"
        ));
        let old = quad(CONFIG_GRAPH, "old");
        let subject = node("https://contreforts.test/subject");
        let graph = node(CONFIG_GRAPH);
        store
            .remove_quad(&subject, &old.predicate, &old.object, &graph)
            .unwrap();
    }
    // What was deleted since does not come back.
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(!holds(&store, CONFIG_GRAPH, "old"));
    let file = std::fs::read_to_string(dir.path().join("config_graph.ttl")).unwrap();
    assert_eq!(file, config);
}

#[test]
fn a_damaged_turtle_file_is_imported_from_its_newest_good_backup() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config_graph.ttl");
    write(file.clone(), "not turtle {{{");
    write(dir.path().join("config_graph.ttl.bak.1"), "neither {{{");
    write(dir.path().join("config_graph.ttl.bak.2"), &turtle("good"));
    write(dir.path().join("config_graph.ttl.bak.3"), &turtle("older"));
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(holds(&store, CONFIG_GRAPH, "good"));
    assert!(!holds(&store, CONFIG_GRAPH, "older"));
    assert_eq!(std::fs::read_to_string(file).unwrap(), "not turtle {{{");
}

/// The earlier version moved the file to `.bak.1` before putting the new one in place: stopped in
/// between, it left the backup alone.
#[test]
fn a_missing_turtle_file_with_a_backup_is_not_an_empty_configuration() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path().join("config_graph.ttl.bak.1"), &turtle("saved"));
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(holds(&store, CONFIG_GRAPH, "saved"));
}

#[test]
fn a_turtle_file_that_cannot_be_recovered_is_refused_until_it_is_repaired() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config_graph.ttl");
    write(file.clone(), "not turtle {{{");
    refused(dir.path());
    refused(dir.path());
    write(file, &turtle("repaired"));
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(holds(&store, CONFIG_GRAPH, "repaired"));
}

/// Opened as if it were new, it would look like an empty configuration.
#[test]
fn a_rocksdb_datadir_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path().join("CURRENT"), "MANIFEST-000004\n");
    assert!(refused(dir.path()).contains("RocksDB"));
    // One whose content was already moved to Turtle files is fine.
    write(dir.path().join("config_graph.ttl"), &turtle("moved"));
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(holds(&store, CONFIG_GRAPH, "moved"));
}

/// A truncated export fails to import; deleting it must not leave a datadir that opens empty.
#[test]
fn a_rocksdb_datadir_stays_refused_after_a_failed_import() {
    let dir = tempfile::tempdir().unwrap();
    let export = dir.path().join("config_graph.ttl");
    write(dir.path().join("CURRENT"), "MANIFEST-000004\n");
    write(
        export.clone(),
        "<https://contreforts.test/subject> <https://",
    );
    refused(dir.path());
    assert!(!dir.path().join("store").exists(), "nothing was created");
    std::fs::remove_file(&export).unwrap();
    assert!(refused(dir.path()).contains("RocksDB"));
    write(export, &turtle("moved"));
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(holds(&store, CONFIG_GRAPH, "moved"));
}

/// An import cut off before its commit leaves `store/` without the mark.
#[test]
fn a_store_without_an_import_does_not_hide_a_rocksdb_store() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path().join("CURRENT"), "MANIFEST-000004\n");
    drop(contreforts_oxdb::Store::open(dir.path().join("store")).unwrap());
    assert!(refused(dir.path()).contains("RocksDB"));
}

/// Written by an earlier version: opened as if it were new, it would look like an empty
/// configuration.
#[test]
fn an_oxnative_datadir_is_refused_and_left_as_it_is() {
    for directory in ["store", "secrets"] {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path().join(directory).join("OXNATIVE"), "oxnative 1\n");
        let error = refused(dir.path());
        assert!(error.contains("contreforts-oxdb-convert"), "{error}");
        let key = dir.path().join("key");
        write(key.clone(), &"k".repeat(32));
        std::fs::set_permissions(&key, std::os::unix::fs::PermissionsExt::from_mode(0o600))
            .unwrap();
        assert!(matches!(
            ConfigStore::open_with_secrets(dir.path(), &key, ""),
            Err(contreforts_config::ConfigStoreError::OxnativeDatadir { .. })
        ));
        let left = std::fs::read_dir(dir.path().join(directory)).unwrap();
        assert_eq!(left.count(), 1, "nothing was created");
    }
}

/// What a dump that failed or is still running leaves.
#[test]
fn an_empty_export_of_a_rocksdb_store_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path().join("CURRENT"), "MANIFEST-000004\n");
    write(dir.path().join("config_graph.ttl"), "");
    let error = refused(dir.path());
    assert!(error.contains("RocksDB"), "{error}");
    // How to export without leaving such a file, and what the command leaves out.
    assert!(error.contains("rename"), "{error}");
    assert!(error.contains("ontologies/"), "{error}");
}

#[test]
fn a_rocksdb_datadir_with_only_a_backup_of_the_export_is_imported() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path().join("CURRENT"), "MANIFEST-000004\n");
    write(dir.path().join("config_graph.ttl.bak.1"), &turtle("saved"));
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(holds(&store, CONFIG_GRAPH, "saved"));
}

/// The message says to remove one of the two instances: in the file, as nothing was imported.
#[test]
fn a_refused_relabel_imports_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("config_graph.ttl");
    let instance = |label: &str| {
        format!(
            "<https://contreforts.ds-labs.org/data/connector/erpnext/acme{label}> \
             a <{CORE}ErpNextConnector> .\n"
        )
    };
    write(file.clone(), &(instance("") + &instance("/default")));
    refused_as_taken(dir.path());
    refused_as_taken(dir.path());
    write(file, &(instance("") + &turtle("edited")));
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(holds(&store, CONFIG_GRAPH, "edited"));
}

fn refused_as_taken(dir: &Path) {
    assert!(matches!(
        ConfigStore::open(dir),
        Err(contreforts_config::ConfigStoreError::LegacyErpNextLabelTaken { .. })
    ));
}

/// Only an `ImportedOntology` record names a file, and never one outside `ontologies/`.
#[test]
fn only_the_files_of_imported_ontologies_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let prefix = contreforts_config::IMPORTED_ONTOLOGY_GRAPH_PREFIX;
    let config = format!(
        "<https://contreforts.test/kb> a <{CORE}KnowledgeBase> ; <{CORE}graphIri> \"{ONTOLOGY}\" .\n\
         <https://contreforts.test/ont> a <{CORE}ImportedOntology> ; <{CORE}graphIri> \"{prefix}../outside\" .\n"
    );
    write(dir.path().join("config_graph.ttl"), &config);
    write(
        dir.path().join("ontologies/my-ontology.ttl"),
        &turtle("concept"),
    );
    write(dir.path().join("outside.ttl"), &turtle("outside"));
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(!holds(&store, ONTOLOGY, "concept"));
    assert!(!holds(&store, &format!("{prefix}../outside"), "outside"));
}

/// The declarations are those of the running binary, never of an earlier one.
#[test]
fn the_product_graph_does_not_outlive_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let product = contreforts_config::PRODUCT_GRAPH;
    {
        let store = ConfigStore::open(dir.path()).unwrap();
        store.reload_product_graph(&turtle("declared")).unwrap();
        assert!(holds(&store, product, "declared"));
    }
    let store = ConfigStore::open(dir.path()).unwrap();
    assert!(!holds(&store, product, "declared"));
}

/// Saving a connector replaces its triples: a reader, or a crash, must not find it half written.
#[test]
fn a_connector_being_saved_is_never_seen_half_written() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path()).unwrap();
    let cg = ConfigGraph::new(&store, ConnectorDeclarations::none());
    let company = CompanyConfig {
        slug: "acme".into(),
        name: "Acme".into(),
    };
    cg.add_company(&company).unwrap();
    let save = |n: usize| {
        let connector = ForgejoConnectorConfig {
            label: "main".into(),
            url: format!("https://git{n}.example.org"),
            token: "t".into(),
        };
        cg.set_forgejo_connector("acme", &connector).unwrap();
        cg.add_company(&company).unwrap();
    };
    save(0);
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let cg = ConfigGraph::new(&store, ConnectorDeclarations::none());
            let mut missing = 0;
            while !done.load(std::sync::atomic::Ordering::Relaxed) {
                missing += usize::from(cg.get_forgejo_connector("acme", "main").unwrap().is_none());
                missing += usize::from(cg.get_company("acme").unwrap().is_none());
            }
            missing
        });
        (1..60).for_each(save);
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            reader.join().unwrap(),
            0,
            "reads that found it half written"
        );
    });
}

/// Exported so that a caller taking raw writes can refuse this graph: without the mark, the next
/// start imports the Turtle files again.
#[test]
fn the_graph_of_the_import_mark_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let store = ConfigStore::open(dir.path()).unwrap();
    let graph = node(contreforts_config::IMPORT_MARK_GRAPH);
    assert_eq!(
        graph.as_str(),
        "https://contreforts.ds-labs.org/data/graph/config-store"
    );
    assert_eq!(store.named_graph_len(&graph).unwrap(), 1);
}
