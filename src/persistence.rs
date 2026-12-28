//! Reads the Turtle files an earlier version of this crate kept: one per graph, each with up to
//! five earlier versions of itself (`.bak.1` the newest). They are imported once, by
//! [`crate::ConfigStore::open`], and never written.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use contreforts_core::namespaces::{CONFIG_GRAPH, CORE_NS, RDF};
use contreforts_oxdb::io::{RdfFormat, RdfParser};
use contreforts_oxdb::model::{GraphName, NamedNode, NamedOrBlankNode, Quad, Term};

use crate::{ConfigStoreError, IMPORTED_ONTOLOGY_GRAPH_PREFIX};

const BACKUP_GENERATIONS: usize = 5;

fn backup_path(path: &Path, generation: usize) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".bak.{generation}"));
    PathBuf::from(name)
}

/// The quads of the files in `dir`: the configuration, and every imported ontology it registers
/// (a file no record names was never loaded).
pub(crate) fn read_turtle_files(dir: &Path) -> Result<Vec<Quad>, ConfigStoreError> {
    let config_graph = NamedNode::new(CONFIG_GRAPH).expect("CONFIG_GRAPH is a valid IRI");
    let mut quads = read_graph(&dir.join("config_graph.ttl"), &config_graph)?;
    let rdf_type = format!("{RDF}type");
    let imported = format!("{CORE_NS}ImportedOntology");
    let records: HashSet<&NamedOrBlankNode> = quads
        .iter()
        .filter(|q| q.predicate.as_str() == rdf_type)
        .filter(|q| matches!(&q.object, Term::NamedNode(n) if n.as_str() == imported))
        .map(|q| &q.subject)
        .collect();
    let graph_iri = format!("{CORE_NS}graphIri");
    let ontologies: Vec<String> = quads
        .iter()
        .filter(|q| q.predicate.as_str() == graph_iri && records.contains(&q.subject))
        .filter_map(|q| match &q.object {
            Term::Literal(l) => Some(l.value().to_string()),
            Term::NamedNode(n) => Some(n.as_str().to_string()),
            _ => None,
        })
        .collect();
    for iri in ontologies {
        // The label is percent-encoded, so it holds no `/` and is a file name. Dots are left as
        // they are, but without a `/` they lead nowhere.
        let Some(label) = iri
            .strip_prefix(IMPORTED_ONTOLOGY_GRAPH_PREFIX)
            .filter(|label| !label.contains('/'))
        else {
            continue;
        };
        let path = dir.join("ontologies").join(format!("{label}.ttl"));
        let graph = NamedNode::new(&iri).map_err(|e| ConfigStoreError::CorruptGraphFile {
            path: path.clone(),
            attempted: 0,
            reason: format!("it is registered under an invalid graph IRI {iri:?}: {e}"),
        })?;
        quads.extend(read_graph(&path, &graph)?);
    }
    Ok(quads)
}

/// The quads of the file at `path`, or of its newest readable backup if it is damaged or missing
/// (it was moved to `.bak.1` just before being replaced). None at all if neither exists.
fn read_graph(path: &Path, graph: &NamedNode) -> Result<Vec<Quad>, ConfigStoreError> {
    let candidates = std::iter::once(path.to_path_buf())
        .chain((1..=BACKUP_GENERATIONS).map(|generation| backup_path(path, generation)))
        .filter(|candidate| candidate.exists());
    let mut first_error = None;
    for candidate in candidates {
        match parse(&candidate, graph) {
            Ok(quads) => {
                if candidate != path {
                    tracing::warn!(
                        path = %path.display(),
                        recovered_from = %candidate.display(),
                        "config store: the graph file is damaged or missing, imported from its backup",
                    );
                }
                return Ok(quads);
            }
            Err(error) => {
                tracing::error!(path = %candidate.display(), %error, "config store: unreadable graph file");
                first_error.get_or_insert(error);
            }
        }
    }
    match first_error {
        None => Ok(Vec::new()),
        Some(reason) => Err(ConfigStoreError::CorruptGraphFile {
            path: path.to_path_buf(),
            attempted: BACKUP_GENERATIONS,
            reason,
        }),
    }
}

fn parse(path: &Path, graph: &NamedNode) -> Result<Vec<Quad>, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    RdfParser::from_format(RdfFormat::Turtle)
        .with_default_graph(GraphName::NamedNode(graph.clone()))
        .for_slice(&bytes)
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())
}
