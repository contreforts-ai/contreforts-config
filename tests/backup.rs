//! Copies of the configuration, which replace the five earlier versions of each Turtle file.

use contreforts_config::{CompanyConfig, ConfigGraph, ConfigStore};
use contreforts_declaration::ConnectorDeclarations;

fn with_acme(dir: &std::path::Path) -> ConfigStore {
    let store = ConfigStore::open(dir).unwrap();
    ConfigGraph::new(&store, ConnectorDeclarations::none())
        .add_company(&CompanyConfig {
            slug: "acme".into(),
            name: "Acme".into(),
        })
        .unwrap();
    store
}

fn companies(store: &ConfigStore) -> usize {
    let cg = ConfigGraph::new(store, ConnectorDeclarations::none());
    cg.list_companies().unwrap().len()
}

#[test]
fn a_backup_of_an_open_store_is_a_datadir() {
    let dir = tempfile::tempdir().unwrap();
    let store = with_acme(&dir.path().join("live"));
    let copy = dir.path().join("copy");
    store.backup(&copy).unwrap();
    assert_eq!(companies(&ConfigStore::open(&copy).unwrap()), 1);
    assert!(
        store.backup(&copy).is_err(),
        "a backup is never overwritten"
    );
    assert_eq!(companies(&store), 1);
}

/// To read, compare or keep in Git; and a datadir of it is a datadir again.
#[test]
fn an_export_is_turtle_that_can_be_imported() {
    let dir = tempfile::tempdir().unwrap();
    let store = with_acme(&dir.path().join("live"));
    let mut ttl = Vec::new();
    store.export_turtle(&mut ttl).unwrap();
    let copy = dir.path().join("copy");
    std::fs::create_dir(&copy).unwrap();
    std::fs::write(copy.join("config_graph.ttl"), ttl).unwrap();
    assert_eq!(companies(&ConfigStore::open(&copy).unwrap()), 1);
}
